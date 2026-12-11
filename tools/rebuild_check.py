#!/usr/bin/env python3
"""Rebuild equivalence (docs/testing/real-dumps.md): does `triplespace rebuild` make the
views that live composition made? Runs the whole check and says yes or no:

  python3 tools/rebuild_check.py [--database URL] [--triplespace BIN] [--dir DIR]
  python3 tools/rebuild_check.py --compare BEFORE_DIR AFTER_DIR

1. Drains the work queue (`triplespace worker run --until-idle`): the fan-out, reference
   counts and reports that live writes leave to the worker (03 §6.1; 0083 A8). A dump taken
   with work still queued shows views the worker has not finished, not what live composition
   makes.
2. Checks the instance is settled: every queue empty, nothing parked, no partition behind
   the projections that write the views or stopped at a record (0083 A11). If not, it says
   what is left and stops (exit 2): the comparison would mean nothing.
3. Dumps every table of the `view` schema, one sorted file per table, into DIR/before.
4. Runs `triplespace rebuild`, then drains and checks again, and dumps into DIR/after.
5. Compares the two, table by table. The reference counts are compared as totals: a target's
   count is `view.entity_ref_count` plus its pending `view.entity_ref_delta` rows, and how
   the worker had split them is not part of what the views say. Rows that differ are paired
   by primary key, so the report names the columns that differ.

The last line is the verdict, `rebuild identical: yes` or `rebuild identical: no: …`, which
`tools/results_row.py` copies into the log's *Rebuild identical?* column when the check is the
command it runs. Exit 0 when identical, 1 when not, 2 when the check could not be made.

--compare compares two dump directories this script made, without touching a database.
"""
import argparse
import collections
import datetime
import json
import os
import subprocess
import sys
import time

# A target's reference count: the counted total plus the deltas the worker has not folded in.
REF_TOTALS = "entity_ref_count"
REF_DELTAS = "entity_ref_delta"
REF_SQL = (
    "SELECT tenant, target_id, sum(n) AS refs FROM ("
    " SELECT tenant, target_id, refs AS n FROM view.entity_ref_count"
    " UNION ALL SELECT tenant, target_id, d FROM view.entity_ref_delta) t"
    " GROUP BY tenant, target_id HAVING sum(n) <> 0"
)
# Projections whose positions are not the views': `addressing` fills `private.inbox` (16 §5),
# and the server runs it, not the worker, so it may stand behind the log of a settled instance.
OUTSIDE_VIEWS = "ARRAY['addressing']"
# Differing rows kept per table to pair by key and sample; the counts are always exact.
KEEP = 200_000
SAMPLES = 3


def psql(url, sql):
    r = subprocess.run(["psql", url, "-XAtq", "-v", "ON_ERROR_STOP=1", "-c", sql],
                       capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError(f"psql: {r.stderr.strip()}")
    return r.stdout


def tables(url):
    """The `view` schema's tables: name, columns in order, primary key columns."""
    out = psql(url, """
        SELECT c.relname,
               (SELECT json_agg(a.attname ORDER BY a.attnum) FROM pg_attribute a
                 WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped),
               coalesce((SELECT json_agg(a.attname ORDER BY array_position(i.indkey, a.attnum))
                           FROM pg_index i JOIN pg_attribute a
                             ON a.attrelid = i.indrelid AND a.attnum = ANY (i.indkey)
                          WHERE i.indrelid = c.oid AND i.indisprimary), '[]')
          FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'view' AND c.relkind IN ('r', 'p') AND NOT c.relispartition
         ORDER BY c.relname""")
    result = []
    for line in out.splitlines():
        name, cols, pk = line.split("|")
        result.append({"name": name, "columns": json.loads(cols), "key": json.loads(pk)})
    return result


def dump(url, directory):
    """Each table's rows in COPY's text format, sorted bytewise, one file per table, and
    `tables.json` with their columns and keys."""
    os.makedirs(directory, exist_ok=True)
    schema = []
    for t in tables(url):
        if t["name"] == REF_DELTAS:
            continue
        sql = f'SELECT * FROM view."{t["name"]}"'
        if t["name"] == REF_TOTALS:
            sql = REF_SQL
            t["name"] = f"{REF_TOTALS}+{REF_DELTAS}"
        path = os.path.join(directory, t["name"] + ".tsv")
        with open(path, "wb") as fh:
            copy = subprocess.Popen(["psql", url, "-XAtq", "-v", "ON_ERROR_STOP=1", "-c",
                                     f"COPY ({sql}) TO STDOUT"], stdout=subprocess.PIPE)
            sort = subprocess.Popen(["sort", "-S", "25%"], stdin=copy.stdout, stdout=fh,
                                    env={**os.environ, "LC_ALL": "C"})
            copy.stdout.close()
            if sort.wait() or copy.wait():
                raise RuntimeError(f"dumping view.{t['name']} failed")
        schema.append(t)
    with open(os.path.join(directory, "tables.json"), "w", encoding="utf-8") as fh:
        json.dump(schema, fh, indent=1)


def lines(path):
    if not os.path.exists(path):
        return
    with open(path, "rb") as fh:
        for line in fh:
            yield line.rstrip(b"\n")


def merge(a_path, b_path):
    """The lines only in A and only in B, of two bytewise-sorted files, with counts: a row
    that appears twice in one and once in the other counts once."""
    only_a, only_b, counts = [], [], [0, 0]
    a, b = lines(a_path), lines(b_path)
    x, y = next(a, None), next(b, None)
    while x is not None or y is not None:
        if y is None or (x is not None and x < y):
            counts[0] += 1
            if len(only_a) < KEEP:
                only_a.append(x)
            x = next(a, None)
        elif x is None or y < x:
            counts[1] += 1
            if len(only_b) < KEEP:
                only_b.append(y)
            y = next(b, None)
        else:
            x, y = next(a, None), next(b, None)
    return only_a, only_b, counts


def rows_(n):
    return f"{n:,} row" + ("" if n == 1 else "s")


def show(v):
    s = v.decode("utf-8", "replace")
    return "NULL" if s == "\\N" else s if len(s) <= 80 else s[:77] + "…"


def compare_table(t, before_dir, after_dir):
    """The table's differences: counts, the columns that differ in rows paired by key, and
    samples. None when equal."""
    name, columns, key = t["name"], t["columns"], t["key"]
    only_a, only_b, (n_a, n_b) = merge(os.path.join(before_dir, name + ".tsv"),
                                       os.path.join(after_dir, name + ".tsv"))
    if not n_a and not n_b:
        return None
    index = [columns.index(k) for k in key]
    split_a = [r.split(b"\t") for r in only_a]
    split_b = [r.split(b"\t") for r in only_b]
    by_key = {tuple(r[i] for i in index): r for r in split_b} if index else {}
    changed, paired, samples = collections.Counter(), set(), []
    for r in split_a if index else []:
        k = tuple(r[i] for i in index)
        other = by_key.get(k)
        if other is None or k in paired:
            continue
        paired.add(k)
        cols = [c for c, x, y in zip(columns, r, other) if x != y]
        changed.update(cols)
        if len(samples) < SAMPLES:
            samples.append("  " + "|".join(show(v) for v in k) + ": " + "; ".join(
                f"{c} {show(r[columns.index(c)])} → {show(other[columns.index(c)])}"
                for c in cols))
    gone = [r for r in split_a if tuple(r[i] for i in index) not in paired] if index else split_a
    new = [r for r in split_b if tuple(r[i] for i in index) not in paired] if index else split_b
    for label, rows in (("only before", gone), ("only after", new)):
        for r in rows[:SAMPLES]:
            samples.append(f"  {label}: " + "|".join(show(v) for v in r))
    return {"table": f"view.{name}", "before_only": n_a, "after_only": n_b,
            "changed": len(paired), "columns": dict(changed),
            "gone": n_a - len(paired), "new": n_b - len(paired), "samples": samples,
            "truncated": n_a > KEEP or n_b > KEEP}


def compare(before_dir, after_dir):
    """Prints each table's differences and the verdict; returns whether identical."""
    def schema(d):
        with open(os.path.join(d, "tables.json"), encoding="utf-8") as fh:
            return {t["name"]: t for t in json.load(fh)}
    a, b = schema(before_dir), schema(after_dir)
    differences, rows = [], 0
    for name in sorted(set(a) | set(b)):
        if name not in a or name not in b or a[name]["columns"] != b[name]["columns"]:
            differences.append({"table": f"view.{name}", "schema": True})
            print(f"view.{name}: the table's columns differ between the dumps")
            continue
        d = compare_table(a[name], before_dir, after_dir)
        if d is None:
            continue
        differences.append(d)
        parts = []
        if d["changed"]:
            cols = ", ".join(f"{c} ({n})" for c, n in sorted(d["columns"].items()))
            parts.append(f"{rows_(d['changed'])} changed, in {cols}")
        if d["gone"]:
            parts.append(f"{d['gone']:,} only before")
        if d["new"]:
            parts.append(f"{d['new']:,} only after")
        if d["truncated"]:
            parts.append(f"(paired by key among the first {KEEP:,} of each side only)")
        print(f"{d['table']}: " + "; ".join(parts))
        for s in d["samples"]:
            print(s)
        rows += d["before_only"] + d["after_only"]
    print(f"compared {len(set(a) | set(b))} tables "
          f"(view.{REF_TOTALS} with view.{REF_DELTAS} as totals)")
    if not differences:
        print("rebuild identical: yes")
        return True
    summary = []
    for d in differences:
        if d.get("schema"):
            summary.append(f"{d['table']} columns")
            continue
        bits = []
        if d["changed"]:
            bits.append(f"{d['changed']:,} changed ({', '.join(sorted(d['columns']))})")
        if d["gone"]:
            bits.append(f"{d['gone']:,} only before")
        if d["new"]:
            bits.append(f"{d['new']:,} only after")
        summary.append(f"{d['table']} " + ", ".join(bits))
    print("rebuild identical: no: " + "; ".join(summary))
    return False


class NotSettled(Exception):
    pass


def settle(args, when):
    """Drains the queue, then checks nothing is left to compose or apply."""
    print(f"== {when}: draining the work queue", flush=True)
    r = subprocess.run([args.triplespace, "worker", "run", "--until-idle",
                        "--workers", str(args.workers), "--database", args.database])
    if r.returncode:
        raise NotSettled(f"`worker run --until-idle` exited {r.returncode}")
    status = subprocess.run([args.triplespace, "worker", "status", "--database", args.database],
                            capture_output=True, text=True)
    left = [l for l in status.stdout.splitlines() if l and l != "every queue is empty"]
    behind = psql(args.database, """
        SELECT s.projection || ' at ' || p.name || coalesce(' of ' || nullif(p.tenant, ''), '')
               || ': ' || (p.next_offset - s.applied_offset) || ' records behind'
          FROM ops.projection_state s JOIN log.partition p USING (partition)
         WHERE s.applied_offset < p.next_offset AND s.projection <> ALL (%s)
         ORDER BY 1""" % OUTSIDE_VIEWS).splitlines()
    if status.returncode or left or behind:
        raise NotSettled("the instance is not settled " + when + ":\n  "
                         + "\n  ".join(left + behind + ([status.stderr.strip()]
                                                         if status.returncode else [])))


def run(args):
    directory = args.dir or "rebuild-check-" + datetime.datetime.now(
        datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    before, after = os.path.join(directory, "before"), os.path.join(directory, "after")
    try:
        if not args.no_drain:
            settle(args, "before the rebuild")
        print(f"== dumping the views into {before}", flush=True)
        dump(args.database, before)
        print("== rebuild", flush=True)
        started = time.monotonic()
        r = subprocess.run([args.triplespace, "rebuild", "--database", args.database])
        took = time.monotonic() - started
        if r.returncode:
            print(f"rebuild exited {r.returncode} after {took:.0f}s")
            print(f"rebuild identical: no: `rebuild` exited {r.returncode}")
            return 1
        print(f"rebuild took {took:.0f}s", flush=True)
        if not args.no_drain:
            settle(args, "after the rebuild")
        print(f"== dumping the views into {after}", flush=True)
        dump(args.database, after)
    except NotSettled as e:
        print(e)
        print("rebuild identical: not checked: the instance was not settled")
        return 2
    except RuntimeError as e:
        print(e)
        print("rebuild identical: not checked: " + str(e).splitlines()[0])
        return 2
    print("== comparing", flush=True)
    return 0 if compare(before, after) else 1


def main(argv):
    p = argparse.ArgumentParser(prog="rebuild_check.py", description=__doc__.split("\n")[0])
    p.add_argument("--database", default=os.environ.get("TRIPLESPACE_DATABASE_URL", ""))
    p.add_argument("--triplespace", default="triplespace", help="the CLI binary")
    p.add_argument("--workers", type=int, default=2, help="worker tasks while draining")
    p.add_argument("--dir", help="where the dumps go (default rebuild-check-<UTC time>)")
    p.add_argument("--no-drain", action="store_true",
                   help="dump as the instance stands, without draining or checking it")
    p.add_argument("--compare", nargs=2, metavar=("BEFORE", "AFTER"),
                   help="compare two dump directories this script made, and do nothing else")
    args = p.parse_args(argv)
    if args.compare:
        return 0 if compare(*args.compare) else 1
    if not args.database:
        p.error("give --database or set TRIPLESPACE_DATABASE_URL")
    return run(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
