#!/bin/bash
# What binding `inverse-property` costs a bulk load (06 §7.5; docs/testing/performance.md §13).
#
#   BIN=target/release tools/inverse_bench.sh [ITEMS]
#
# Adopts a generated dump of ITEMS items (default 20000) into a scratch database three times:
# with the role unbound; with it bound and no statement using a property with a rule; and with
# it bound and every item projecting one statement. Prints the adoption time, what the load
# queued, and how long the worker took to drain it. Needs a local Postgres that `psql -d
# postgres` reaches (PGHOST and friends), `bc`, and a built `triplespace` in $BIN.
#
# The role is bound by writing its `view.registry` row before the load, since `role set` takes
# a property the tenant already holds and the properties come with the dump.
set -euo pipefail
N=${1:-20000}
T=${BIN:-target/release}/triplespace
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
HOSTDIR=${PGHOST:-/var/run/postgresql}
url() { echo "postgresql://${PGUSER:-$(id -un)}@$(printf %s "$HOSTDIR" | sed 's|/|%2F|g')/$1"; }
secs() { local s e; s=$(date +%s.%N); "$@" >/dev/null 2>"$WORK/err" || { cat "$WORK/err"; exit 1; }; e=$(date +%s.%N); printf "%.1f" "$(echo "$e - $s" | bc)"; }
run() { # NAME DATA PRE
  local name=$1 data=$2 pre=$3 db=tsinversebench_$1_p$$ # this run's own
  local q="psql -At -h $HOSTDIR -d $db -c"
  psql -q -h "$HOSTDIR" -d postgres -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" -c "CREATE DATABASE $db" 2>/dev/null
  echo "bench-owner-password" > "$WORK/owner.pw"
  "$T" instance create --database "$(url $db)" --key-file "$WORK/key-$name" --farm-slug benchfarm \
    --tenancy isolated --tenant bench --base https://bench.example --adopt https://bench.example/ \
    --owner 7 --owner-name Alice --owner-password-file "$WORK/owner.pw" >/dev/null
  if [ "$pre" = role ]; then
    $q "INSERT INTO view.registry (tenant, kind, code, config, \"offset\", instance_act)
        VALUES ('bench','role','inverse-property',
                '{\"kind\":\"role\",\"name\":\"inverse-property\",\"properties\":[\"P4\"]}',0,false)" >/dev/null
  fi
  local a d queued
  a=$(secs "$T" adopt --database "$(url $db)" --tenant bench --dump "$WORK/$data.xml" \
        --source https://bench.example/ --version bench --frozen --batch 200)
  queued=$($q "SELECT count(*) FROM ops.projection_work WHERE projection = 'entity'")
  d=$(secs "$T" worker run --database "$(url $db)" --until-idle --idle-ms 10)
  echo "$name: adopt $a s; queued $queued; drain $d s; projected $($q "SELECT count(*) FROM view.projected_statement")"
  psql -q -h "$HOSTDIR" -d postgres -c "DROP DATABASE IF EXISTS $db WITH (FORCE)"
}
python3 "$HERE/inverse_bench.py" "$N" ruled "$WORK/ruled.xml"
python3 "$HERE/inverse_bench.py" "$N" unruled "$WORK/unruled.xml"
run unbound unruled none
run bound_no_rule_used unruled role
run bound_all_project ruled role
