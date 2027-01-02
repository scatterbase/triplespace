# Gotchas: the sandbox, the test environment and the checkout

What is not derivable from the ADRs, the chapters or the code and bites anyway. Add what you learn;
strike what stops being true. Implementation status is not kept here (24 §15: `tools/coverage.py
--todo`), and neither are decisions (the ADRs' logs and open questions, listed in
`docs/decisions/INDEX.md`).

## Known test-environment failures

- `triplespace-db --test db`'s role tests (`the_public_role_cannot_read_private`,
  `the_public_role_cannot_read_accounts_through_the_parent`) fail with "permission denied to set
  role ts_…" when the test user is not a superuser. Since Postgres 16 a role that creates another
  holds it with ADMIN but not SET (`createrole_self_grant` is empty by default), and the tests
  switch to all five roles: `ts_server`, `ts_accounts`, `ts_notify`, `ts_federation`, `ts_verify`.
  `tools/dev_env.sh` creates the five and gives the test user SET on each (since 2026-11-12); on
  another set-up, run once as a superuser, for each role, `GRANT ts_server TO <test user> WITH SET
  TRUE, INHERIT FALSE` (the roles must exist: run the tests once, or create them `NOLOGIN`). CI
  runs as the `postgres` superuser, which may set any role. `cargo test --workspace` stops at the
  first failing test binary; use `--no-fail-fast` to run the rest.
- **A `target/debug` that is never cleaned makes every new test binary slow to start on
  macOS.** Cargo deletes no old output, and by 2026-12-28 `target/debug` on James's Mac held
  4,459,745 files and 1.4 TiB, most of them in `target/debug/deps`. Gatekeeper (`syspolicyd`)
  assesses a binary the first time it starts, one binary at a time, and the assessment's cost
  grows with the folder the binary is in: the first start of a fresh copy of one 4.7 MB test
  binary took 0.09 to 0.45 s in a small folder and 255 s in `target/debug/deps`, and its second
  start 0.03 s. The process sits in `_dyld_start` at no CPU meanwhile (`sample`), and `ps`,
  `ls` and `du` slow down while many are held. It was about a minute per binary on 2026-12-25
  and four on 2026-12-28, when a full nextest run after a rebase was stopped at three hours
  without having left the `scatter-*` crates. The remedy is `cargo clean --profile dev`
  (AGENTS.md says when), which itself took 1 h 39 min at that size. After it the workspace
  built cold in 1 min 51 s and the full nextest run, 2058 tests in 187 binaries, took 2 min
  30 s, with about 150,000 files and 24 GiB in `target/debug` (most of the files are the
  object files macOS keeps for debug information). `ls -f target/debug/deps | wc -l` counts
  the folder without sorting it; `stat -f '%l'` stops at 65,535, and a plain `ls` or `du` there
  can hang for minutes.
- **A git command can make the next cargo command rebuild the server.** The build scripts of
  `triplespace-server` and `triplespace-web` (`xtask/src/build_version.rs`) rerun when
  `.git/HEAD`, `.git/index` or the current ref changes, and `git status` rewrites the index. So
  after any commit, and often after a `git status`, cargo recompiles those two crates and
  relinks every integration-test binary of the server, each of which is then a new binary to
  start. Run no git command between a build and the end of the test run that uses it.
- A run narrowed to some crates covers the crates a change touches and every crate that uses
  what it changed, and the report says which: two
  changes to the headers `triplespace-cache-control` writes (2026-12-22 and 2026-12-24) left four
  of `triplespace-ui`'s site tests and a unit test of `triplespace-api-action` asserting the
  old values until 2026-12-25, because the runs named the crates edited and the server.
- A nextest run filtered to tests that each open several pools can exhaust Postgres's
  connections: `erasure::` of `triplespace-server`'s `moderation` (21 tests, each rebuilding)
  failed two or three tests a run on 2026-12-27, different ones each time, with `sorry, too
  many clients already` (or `connect`, `Error occurred while creating a new object: db error`)
  against a local `max_connections` of 100. The same tests pass with `-j 4`, and in a full
  run, where they are spread among others. A failure of that shape is the limit, not the code.
- Those waits overlap in part, so starting the test binaries side by side shortens a run about
  threefold (measured 2026-12-25): 83 binaries took 30 minutes six at a time, against some 85
  one after another. Ten at a time was no faster (78 in 31 minutes, each waiting three minutes
  or more), and a `cargo clippy` running beside them lengthened the waits. `cargo test` runs one
  binary after another; `cargo nextest`, which CI uses, runs them side by side and is on the
  Mac since 2026-12-26 (`cargo install cargo-nextest --locked`; a full run of 2,000 tests took 34 minutes
  after the build on 2026-12-26, and after a build that changed many binaries it prints
  nothing for several minutes between `Finished` and its first test, while it lists each new
  binary and macOS checks it). Without it: `cargo test --no-run --message-format=json` builds the binaries and
  names each executable and its package's manifest, and each executable is then started from
  its package's directory, several at once, with `--test-threads=2`. A database test names its
  own database (next entry), so the binaries do not collide. Doc tests are not run this way,
  and several `cargo test --doc -p {crate}` at once are slower than one `cargo test --workspace
  --doc`: each selection resolves features for itself and compiles its dependencies again,
  and they wait on one another's lock (three crates in ten minutes, six at a time).
- Two runs of the database tests may share a Postgres server, since 2026-12-17: a test names
  its database with `triplespace_db::scratch::name`, which adds the run's process ID
  (`tsmoderation_test_marker_p41877`). Before that the name was the test's alone and each test
  began with `DROP DATABASE IF EXISTS … WITH (FORCE)`, so a second run, from another worktree
  or another agent's session on the same machine, dropped the first run's database under it
  and made its own, which the first run's pools then reconnected to. The first run failed
  wherever it next looked for what it wrote, differently each time: in `moderation`'s
  `marker::no_operation_answers_with_a_marker_its_reader_may_not_read`, a fixture entity
  reported `missing` "after the probes", or an `unwrap` on a login token in `Who::ensure`. It
  looked like a flaky test and was not one. A new test that makes a database must name it the
  same way, and a test that builds a database's URL itself must use the same name. A run that
  is killed leaves its databases; the next run of the same test drops those whose process is
  gone. The scripts in `tools/` that make a database (`client_compat.sh`, `acl_check.sh`,
  `shallow_check.sh`, `skin_corpus.sh`, `mw_roundtrip.sh`, `inverse_bench.sh`) and
  `ui/e2e/run.sh` name theirs the same way (`tscompat_p41877`) unless `DB` (`E2E_DB`) names
  one. Their ports are still fixed, so a second copy of one refuses to start while its port is
  taken, where it would otherwise have talked to the first copy's server: move it with `PORT`
  (`E2E_PORT`). A script that is killed outright (`kill -9`) leaves its database; nothing
  sweeps those.
- A test that creates a database registers it with
  `triplespace_db::scratch::drop_at_thread_end` right after `CREATE DATABASE`, and the database
  is dropped when the test's thread ends, whether it passed or panicked. A `cleanup()` call at
  the end of the test is skipped by a failing assert, which left about a hundred scratch
  databases behind before 2026-11-06. `scatter-log-postgres`, which cannot depend on
  `triplespace-db`, has its own copy in `tests/postgres.rs`. A test drops only the databases it
  created: dropping every scratch database of the process `WITH (FORCE)` terminated sibling
  tests' connections (`57P01`), found by real-dumps stage 1 and fixed in #60.

- A local Postgres (Postgres.app, Homebrew) runs in the machine's time zone, not UTC, and a
  session option in the test URL does not reach a test that rebuilds the URL for its scratch
  database. A test that reads a `timestamptz` renders it in UTC in the query
  (`to_char(t AT TIME ZONE 'UTC', …)`) or compares an epoch, never `t::text`.
- A scratch Postgres started with `pg_ctl` from a shell with no locale set (no `LC_ALL` or
  `LANG`, as in an agent's shell on macOS) exits at once: its log says `postmaster became
  multithreaded during startup` and `Set the LC_ALL environment variable to a valid locale`.
  Start it with `LC_ALL=en_US.UTF-8` (2026-11-20, Homebrew Postgres 18). A socket directory
  whose path is over 103 bytes (a session's scratchpad) is refused too: start it with
  `-k '' -c listen_addresses=localhost` and connect over TCP.
- `triplespace-server --test site`'s `the_web_tier_and_the_embedded_site_serve_the_same_pages`
  fails on a Mac with Homebrew Postgres 18 in the machine's time zone: the two answers for
  `/wiki/Item:Q6` have the same body and different `ETag`s. It fails the same way on `main`'s
  code (2026-12-08); the cause is not found.
- A test that `ORDER BY`s text and asserts the order depends on the server's collation: the
  sandbox's Postgres (`C`) puts `Portland` before `city`, CI's Postgres 18 service container
  (`en_US.UTF-8`) puts `city` first (2026-11-08, `create_entities`). Sort in Rust, or order
  by a key that is not text.

## The cloud sandbox

- Its disk fills with `target/debug/incremental` (~10 GB); build with `CARGO_INCREMENTAL=0` or
  clear it. A full disk shows up as linker "Bus error". A full `cargo test --workspace` with debug
  info leaves ~28 GB of test binaries; `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`
  keeps it near 15 GB.
- Ubuntu 24.04's Postgres is 16, and `apt.postgresql.org` may be out of reach: every database test
  then fails at `instance create` with `unrecognized privilege type "maintain"`, since migration
  0074 grants `MAINTAIN` (Postgres 17). conda-forge has Postgres 18, and its host is allowed here:
  `micromamba create -p /opt/pg18 --override-channels -c https://conda.anaconda.org/conda-forge
  postgresql=18` (micromamba is a package there too). Create it in the directory it will run from,
  which the `postgres` user must be able to read, since a copied environment does not start; then
  `initdb` and `pg_ctl` as `postgres`, on a port of its own (2026-12-27). Without it the database
  tests run only in CI, whose service container is Postgres 18; say so when reporting.
- Its Postgres stops when the container is recycled; a "Connection refused" in a test means rerun
  `eval "$(tools/dev_env.sh)"`.
- It cannot install the pinned Rust toolchain and falls back to stable (`dev_env.sh` says so);
  rustfmt and clippy may differ from CI's, and there is no wasm32 target, so `cargo xtask wasm`
  cannot run there. Say so when reporting.
- Its Playwright browsers (build 1243, `/opt/pw-browsers`) are the ones `@playwright/test` 1.63.0
  expects, and no other build can be downloaded. When `ui/package.json` pins a later release,
  name the browser it has: `E2E_CHROMIUM=/opt/pw-browsers/chromium_headless_shell-1243/chrome-headless-shell-linux64/chrome-headless-shell`
  (`ui/playwright.config.js` launches it instead). The whole suite passed that way under 1.65.0
  (2026-11-10); CI, which installs the matching build, is the verdict on a Playwright bump.
  `ui/node_modules` is not in the tree: `npm ci` (about 500 MB) first, then `npm run build`,
  then the three binaries, which embed `ui/dist`. One spec runs as
  `ui/e2e/run.sh --trace off e2e/<name>.spec.js`.
- **`ui/e2e/statements.spec.js` can fail where Wikipedia can be reached.** It saves
  `wikimedia:enwiki-p12` as a value and compares the group on the page with the server's next
  rendering of it. The server meanwhile reads that page's title from its site (0110 A11), so the
  first may say "en.wikipedia.org: page 12" and the second "en.wikipedia.org: Anarchism"
  (2027-01-02, once in three runs). Run the suite again; a difference in any other text is real.
- `pkill -f triplespace-server` from a sandbox shell kills the calling shell too (its command line
  contains the name); match on the binary path (`pkill -f "^/home/.*/triplespace-server"`), and
  start a test server and query it within one call, since background processes die when the call
  ends.
- The tree tarred into the sandbox must leave out `docs/samples/wikidata/big` (140 MB,
  gitignored) but keep the rest of `docs/samples` (about 9 MB): many tests read it, among them
  `triplespace-ui`'s `entity` tests and the parity corpus's `wikidata` set
  (`tests/common/fixture_api.rs`), which panic on a missing file without it.
- Moving `target/` into a fresh copy of the tree (to reuse a build) leaves binaries that
  bake `env!("CARGO_MANIFEST_DIR")` pointing at the old copy, and Cargo does not rebuild
  them: `triplespace-ui`'s tests then panic on missing fixtures, and `cargo xtask skin-parity`
  writes its report under the old path. `cargo clean -p` the crates that use it (`grep -rl
  'env!("CARGO_MANIFEST_DIR")' crates xtask`) and `xtask`, or build in place.
- Two checkouts (git worktrees) must not share a `CARGO_TARGET_DIR`. Cargo names a
  workspace crate's artifacts the same from either tree and judges freshness by file times,
  so a crate built from one tree is reused, stale, for the other whenever its sources there
  are older: a test then passes or fails against the other tree's code, and a build fails
  on items "missing" from a crate that has them. Give each worktree its own `target/`.
  A copy of one made with hard links (`cp -al`) is shared as well: cargo and rustc write
  `.fingerprint/` and the `.d` files in place, so a build in one worktree tells cargo in
  another that what it has not rebuilt is fresh, and a test passes on code that is no longer
  there (2027-01-01). Copy those files for real before the first build, and the rest may be
  linked.
- Two checkouts must not run the database tests against one Postgres at the same time. Each
  test binary drops and creates a scratch database of a fixed name (`tsmoderation_test_marker`,
  `tsstrict_test`, …) under `TRIPLESPACE_TEST_DATABASE_URL`, so a second run from another
  worktree or session drops the first one's database under it: tests then fail on fixtures
  that have gone "missing", a different test each time. `ps aux | grep target/debug/deps`
  shows the other run; wait for it, or give each checkout its own Postgres.
- A site page that makes an API call it did not make before fails `triplespace-ui`'s
  `parity` test with `503` and "not recorded: GET …" for every corpus case that reaches
  it: the corpus replays recorded exchanges. Record it again with `tools/skin_corpus.sh`
  (build `ui/dist`, then `-p triplespace-cli -p triplespace-server -p triplespace-web`,
  first); the diff is large, since every exchange is rewritten.
- `tools/client_compat.sh` runs `target/debug` binaries: build `-p triplespace-cli -p
  triplespace-server` first, or it runs stale ones.
- `pkill -f '<pattern>'` inside a longer shell command matches that command's own `bash -c`
  line and kills it (exit 144, no output). Stop a test server by process name instead
  (`kill $(pgrep -x triplespace-ser)`; the name is cut to 15 characters).
- A test adoption that fails leaves an empty `view`, and an empty `view` passes the rebuild
  equivalence diff vacuously. Check `adopt`'s stderr and the row counts before trusting
  `REBUILD-IDENTICAL`.

## The Librarybase samples

- `docs/samples/librarybase/dump/librarybase-wikitext.xml.gz` (MediaWiki 1.39, 2023) and
  `librarybase-sample.xml.gz` (the rebuilt wiki, 2026) are dumps of two builds of the wiki and
  share revision IDs (both hold revision 4) and user IDs under different names (user 3 is
  `Harej` in one, `Librarybase` in the other). They cannot be adopted into one tenant: the
  second `adopt` fails on `activity_revid`, or refuses the accounts (0035 §5). A test that
  needs both pages and entities uses two scratch databases, as `triplespace-server/tests/pages.rs`'s
  XML export tests do (2026-11-08).
- The two Librarybase dumps, `librarybase-sample.xml.gz` and `librarybase-wikitext.xml.gz`, share
  nine revision IDs, so one tenant cannot adopt both: the second stops at `activity_revid`. Adopt
  the first and `triplespace import` the second, as `tools/mw_roundtrip.sh` does (2026-12-27).
- MediaWiki's release vendor set (`mediawiki-vendor`, REL1_43) lacks the libraries Wikibase needs, and
  Composer's `repo.packagist.org` may be out of reach. The commit that branch was cut from has them;
  `tools/mw_target.sh` loads them from there (2026-12-27).

## Wikidata dumps

- `latest-all.json.*` is not in ID order: it is written in shards by page ID and opens Q31, Q8,
  Q23, with properties scattered through it. `head -n N` gives neither the first N items nor
  the properties they use; cut slices by ID with `tools/wikidata_zindex.py` (real-dumps.md §3.2).
- `latest-all` changes under a long download; fetch the dated file from
  `wikidatawiki/entities/<date>/` and check it against that directory's `sha1sums.txt`.
- dumps.wikimedia.org gives one connection about 5 MB/s and limits connections per IP. The
  your.org mirror (`dumps.wikimedia.your.org/wikidatawiki/entities/`) serves the same files;
  `aria2c` with 2 connections to each runs about 16 MB/s. ftp.acc.umu.se did not carry the
  entity dumps when looked for (2026-11-03).
- Take the `.bz2` over the `.gz`: `lbzip2` decompresses it on every core (~500 MB/s on 16),
  where gzip runs on one. A partly downloaded `.bz2` decompresses up to where it stops, which is
  enough to try a tool on the dump's real opening.
- `sync --dump …json.bz2` reads the `.bz2` through the `bzip2` crate, on one core: about
  35 MB/s of JSON, below what a bootstrap load takes (15 KB an entity at 2,000+/s). It also opens
  the dump twice (once to tell XML from JSON), so it cannot be fed `lbzip2`'s output through a
  FIFO or `/dev/stdin`. For a whole-dump load, recompress the zindex archive to gzip, which it
  reads at hundreds of MB/s: `zstd -dc zindex/entities.jsonl.zst | pigz -1 -p 14 >
  wd-full.json.gz` (211 GB, 43 min on 16 cores; the dump's order, one entity per line).
  Both limits are SCA-435.
- A statement ID's part after the `$` is not always a UUID: Wikibase accepts any 8-4-4-4-12
  letters and digits, and Wikidata has IDs written by hand under that rule
  (`Q126373047$5627445f-43cb-ed6d-3adb-tracklists01`, and Q126373054). Until 0017 A13 the
  parser required hexadecimal, so the whole-dump load of 2026-11-06/07 counted those two
  entities unreadable; they load now. Look for the same pattern if a dump reports a statement
  ID it cannot parse.
- On the benchmark VM the `jh` role cannot `CREATE EXTENSION pg_stat_statements` (superuser
  only), so a run script's own attempt fails and its later `pg_stat_statements_reset()` with it.
  Create it as `postgres` (`sudo -u postgres psql -d <db> -c 'CREATE EXTENSION
  pg_stat_statements'`) right after `createdb`.
- A monitoring loop that reads `/proc/stat` with `read -r _ u n s i w _` overwrites any `n`
  it has already set: a sweep of 2026-11-08 logged every load at "141 entities" for 2¾ hours
  (the CPU's nice time) while the loads ran normally. Give such variables names nothing else
  uses, and check a monitor's first lines against the database before leaving it running.

## The device bridge and James's checkout

- The bridge's shell runs in a Linux VM with the folder mounted, not on the Mac: no `cargo` there.
  Builds and tests run in the sandbox; the Mac gets patches.
- Deleting files in the mounted folder is refused unless James grants it, so git commands that
  write (`fetch`, `commit`, `pull`, `checkout`) leave `.lock` files behind or fail on the files
  they change. Avoid them on the mount; `git show HEAD:path > path` restores a file.
- `git apply` on the mount prints "unable to unlink … Operation not permitted" for every file but
  writes the files; check with `shasum -a 256 -c` against a sums file from the sandbox.
- The Mac's Python is 3.10: `docs/check.sh` adds the vendored `tomli` wheel itself; a checker
  run directly needs `PYTHONPATH=docs/tomli-2.4.1-py3-none-any.whl`.
- The `ui/e2e` suite needs `npx playwright install chromium` once, and a Postgres admin URL
  (`postgres://jh@localhost/postgres`): it creates its own database (`tse2e_p` and the process ID).
- `tools/acl_check.sh` and `tools/client_compat.sh` need a Python with `requests` and the
  clients, which the Mac's has not: `python3 -m venv .venv && .venv/bin/pip install -r
  tools/requirements-compat.txt`, then `PYTHON=.venv/bin/python`. Without it the battery alone
  runs on the copy of `requests` that pip carries: a directory on `PYTHONPATH` holding
  `requests/__init__.py`, which sets `sys.modules["requests"]` to `pip._vendor.requests`. Its
  `WEB=1` pass starts `node` from bash, where macOS has dropped `DYLD_FALLBACK_LIBRARY_PATH`:
  while Homebrew's Node needs that variable, put first on `PATH` a `node` that is a shell
  script which sets it and hands over to the real one (2026-12-28).
- **The Rust suite does not stand in for the permission battery.** The branch for 0126 to
  0129 changed three things the battery probes (which dumps a confidential restriction
  withdraws, who reads an import job's rejected lines, the update stream under a restricted
  namespace), passed every Rust test, and met the battery's nine findings first in CI, since
  the battery had not been run on the Mac. Each was the battery holding to what had been
  decided otherwise. Run `tools/acl_check.sh` when a change touches what a reader is shown or
  refused, and change its expectations in the same change (2026-12-28).

## Git history

- `tools/adr.py log NNNN An --before` and `--diff`, and `questions NNNN Qn --before`, read the
  repository's history (24 §6, §8): they
  need a clone with full history. In a shallow clone (`git clone --depth`, a session's default
  clone, Actions' default checkout) they name the wrong commit or find none, and the sandbox copy
  unpacked from a tar has no history at all. Run them on James's checkout, or in a full clone;
  `git clone --filter=blob:none` is fast and enough.
- Amending in a shallow clone can drop the commit's parent. After a `git fetch --depth=1`, the
  branch tip is a shallow boundary, and `git commit --amend` there writes a commit with no parent.
  Pushed, it closes the branch's pull request, and GitHub will not reopen one after that. Before
  pushing an amend, check that `git log --oneline -2` shows the parent; `git fetch --depth=50
  origin main` restores the boundary, and `git commit-tree <tree> -p <parent>` rebuilds the commit.

## The code

- **CI's Lint job runs rustdoc with warnings as errors**, one of the checks in `AGENTS.md`:
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`. A doc link from a
  public item's or module's documentation to a private one (``[`layer`]`` for a `pub(crate)`
  function) fails it, and Clippy, the feature powerset, the wasm build and the fuzz targets
  are then skipped. Name a private item in plain code, and run the command before pushing a
  change that adds `//!` or `///` text (2026-12-10).
- **A test that damages the log must set the triggers aside.** The database refuses every
  change of `log` but an append, an erasure and a compaction (03 §2.4), with SQLSTATE `LOGAO`,
  from the owner too. A test that plays a damaged disk runs `ALTER TABLE log.record DISABLE
  TRIGGER append_only_update` (or `append_only_delete`) first and enables it again after, as
  the owner. To empty one partition it disables `append_only_truncate` on that partition's own
  table, `log.record_{16 hex digits}`, which has a trigger of its own (0013 A140). A test that
  needs a partition of a given name or policy creates it so, with
  `scatter_log_postgres::log::create_partition`, since its row cannot be changed later
  (2026-12-27).
- **A large future awaited in the write path overflows a test thread's stack.** A debug
  build keeps an awaited future inline in every future that can reach it, and a test thread
  has 2 MiB. Calling the erasure's re-derivation from the code that removes a link or a
  binding aborted three unrelated server tests (`create_entities`, `inverse`, `pages`) with
  "has overflowed its stack" and SIGABRT, and no test named as failed: cargo prints only
  "test failed, to rerun pass `--test …`", so a filter for `FAILED` shows nothing. Box the
  large future at its call (`Box::pin(rederive(…)).await`), and after a full run look for
  cargo's "targets failed" line as well as for failed tests (2026-12-23). A function's debug
  frame also holds a place for every future it awaits, whichever one runs: `run_action`'s
  `match` over the Action API's modules cost 401 kB and `modules::query::run` 284 kB, and with
  the site calling the API in-process (`ServiceTransport`) on the test's own thread,
  `pages`'s `librarybase_pages_are_adopted_with_their_history` overflowed after a rebase
  onto `main` though each side passed alone. `run_action` now builds each module's future in
  a function of its own, which leaves only a pointer in its frame (2026-12-28), and so does
  `modules::write::run`, whose `match` cost 309 kB (2027-01-01). To see which
  frames fill a stack, run the test binary under `lldb -b -o run -k …` and print each frame's
  stack pointer; `RUST_MIN_STACK=16777216` shows whether the stack is all that is wrong.
- **A dump is named by the second its snapshot shows** (`YYYYMMDDTHHMMSSZ`), so a test that
  writes two dumps, or orders a dump against an edit, sleeps past the second between them
  (`a_suppression_withdraws_the_dumps_taken_before_it`). Postgres's `to_timestamp` reads such a
  name in the session's time zone: cast to `timestamp` and add `AT TIME ZONE 'UTC'`, or the
  comparison is off by the zone's offset on a machine not set to UTC (2026-12-08).
- **A local ID is a substring of a source's ID** (`Q1` in `lb:Q1`): never assert that a response
  does not `contain` a local ID. And a confidential restriction is set only by a member of its
  group (`ts-locked-out`): a test's owner is in `owner`, not in `sysop` (2026-12-08,
  `triplespace-server --test sources`).

- Published crates (22 §3.6) hold symlinks: `registry/*.toml` into `docs/registry/` and
  `LICENSE` to the root's. A checkout without symlink support (Windows without
  `git config core.symlinks true`, or a tar copy that dropped them) leaves text files holding
  the target path; the crate then fails to parse its registry, and its
  `embedded_file_is_the_repository_registry` test fails. Edit the file in `docs/registry/`, never
  through the link's path with a tool that replaces the link by a file (2026-11-22,
  `scatter-wikitext-expand`).
- A test that creates an instance without adopting a wiki cannot name its tenant `librarybase`:
  `instance create` refuses it, "`librarybase` is a registered issuer code". The tests that use
  that slug pass `adopt`; any other slug works (2026-11-21, `triplespace-server --test search`).
- An instance partition's `log.partition.tenant` is NULL, while the `view` tables write the
  instance as `''`: join a `view` table to `view.partition`, which gives `''`, with a plain
  `p.tenant = v.tenant` (03 §4.1). The same join on `log.partition` silently finds nothing.
- A load (a dump sync or a crawl) writes no `view.activity` rows for its mirror records, only
  its job's (03 §4.6). The REST change view answers for a loaded record from the record itself
  (18 §5.1), but nothing that lists activity (recent changes, history) shows one. A test that
  needs `sync` rows runs the follower (`scatter_ingest::run_follow`, as
  `triplespace-server/tests/site.rs` does; or `triplespace follow --once --api` against a
  stand-in wiki, as `ui/e2e/run.sh` does with `ui/e2e/wiki.mjs`).

- A server's rate limits are set once, before its first request (`App::set_rate_limits`
  returns `false` afterwards), and the test instance's first request is its owner's login. A
  test that sends thousands of requests builds a second `App` on the same database and sets an
  empty policy on it; sessions are the database's, so the cookies hold (2026-12-08, the marker
  test). A handler that panics takes an in-process test with it unless the request runs on a
  task of its own.
- The marker test (`triplespace-server --test moderation`, `marker::`; 09 §9.8) fails when a
  read is added that its insider gets no token from: run it with
  `MARKER_SHOW="GET /the/route|list=module"` and `--nocapture` to see what the insider is
  answered, then extend the fixtures in `tests/moderation/marker.rs` or list the read there
  as quiet or unfilled, with the reason. A test crate's root is `tests/<name>.rs`, so a module
  of it in `tests/<name>/` needs `#[path]`.
- The marker test looks for the confidential fixtures' IDs too (2026-12-10). A new confidential
  fixture is numbered from the floors by itself; add its ID to `Fixtures::ids` only if no open
  content names it, or every read of that open content is reported. A read that names an
  entity to every reader on purpose (the update stream's withdrawal) goes in the test's
  `NAMES` list with its reason. An ID is matched whole and after percent-escapes are read, so
  `Item%3AQ5` in a request counts as carrying `Q5`.
- A stored public form holds a secret only if the worker ran while the thing was still open.
  A fixture that writes an item and restricts it before `App::work_until_idle` leaves nothing
  for the update stream, a report or an inbox to get wrong, and a test of them passes
  vacuously: run the worker between the write and the restriction. The update stream also
  holds only what is written after the worker has filled it (`updates.enabled`, then
  `updates::reconcile`, then `work_until_idle`): a `from` older than that is `410`. And no
  reader is sent more by the stream or a report than an anonymous one, so a member of the
  group is no control for them; the way to see such a test bite is to revert the fix. The
  activity stream replays from its start with `from={}` (2026-12-08, the marker test).
- Partition IDs are 64-bit and stored as `bigint` bit for bit: half of them read back negative.
  The one conversion is `scatter_log_postgres::ids::partition_from_db` and `partition_to_db`
  (`triplespace_db::ids` for a crate that does not depend on `scatter-log-postgres`); a
  partition column is still read as a plain `i64`, so new SQL has to call them.
- `owner` holds every permission and reads every group but the suppression group
  (`includes = ["*"]`); it is still in no other group for edit restrictions and the lock-out. A
  test that needs a logged-in reader outside a group uses `suppress` as the group, or a non-owner
  account; tests that need the owner in a group grant it (`grant` helper).
- Every request evaluates against the tenant's groups (`triplespace_accounts::groups::registry`),
  not `GroupRegistry::default_registry()`; new code that evaluates or lists groups should do the
  same.
- Membership records project into `view.activity`, whose `logid` is unique per tenant: a test
  writing membership records needs distinct log IDs.
- Projections in steps 6–7 (addressing; later RDF) never run inside a write: a test that reads
  their output calls `App::catch_up_async` first, or reads through a module that does
  (`meta=notifications`).
- Actor records share their key (the account) across payloads: a projection looking up "the
  previous record under the key" must filter by payload type. Actor keys of adopted accounts use
  the tenant's derived issuer code (`ActorKey::numeric(issuer, id)`), not the tenant slug.
- A real instance has no `board` group: `action=protect read=board` on it is
  `ts-unknown-group`, as over `/acl`. Define a group over `/group` first, or give it a member,
  as the tests' `grant` helper does.
- A test that registers accounts at the default challenge (20 bits, one more per account from
  the same address) spends most of its time in `scatter_challenge::solve`: a debug build hashes
  at about 0.2 million a second, so the first account costs five seconds and the third twenty.
  `moderation accountability` took 68 s against 4 s with the challenge at 8 bits (2026-11-06).
  Every harness that registers lowers `challenge.bits` on its tenant (`cheap_challenge` in the
  server tests, `settings set` in `ui/e2e/run.sh` and `tools/acl_check.sh`), and
  `[profile.dev.package."*"]` optimizes dependencies; a new harness must do the same.
- A change that makes a client check, the battery or the end-to-end suite reach a permission,
  route, module, setting or log event for the first time must delete its line from
  `tools/probe_baseline.txt`, or CI's *Catalogues exercised* job fails (22 §4.9). No local check
  says so: the job reads the probe files of the end-to-end and client jobs together. To rerun it,
  `gh run download RUN --name probe-e2e` and `--name probe-clients`, then
  `tools/probe_report.py --strict --ratchet tools/probe_baseline.txt` over both files; the script
  needs Python 3.11, or `tomli`.
- The attack battery is `tools/acl_check.sh`. Registration is throttled at six accounts a day per
  address and the challenge rises a bit per account: a live script that registers users must stay
  under six and lower `challenge.bits` on its test tenant. `autoconfirmed` is implied, never
  granted. Needles in a leak probe must be specific: the fixture holds an item labelled "The
  Secret life of Adolf Hitler", and a page title that contains the hidden user's name echoes it.
  Through the web tier (`WEB=1`) each page is several API requests counted against its reader, so
  the battery passes the anonymous `read` limit of 1000 a minute near its end; its sessions wait a
  refusal out and retry, since a leak probe that read a `ratelimited` answer would pass for nothing.
  The web tier answers such a reader `429` with the API's `Retry-After` (0057 A23). Before it
  did, a refusal of one of the frame's own requests came back as "The site is unavailable" under
  `502`, which the sessions took for an answer: 18 findings in CI on 2026-12-07, once a new
  section's anonymous reads fell in the same minute as the `cache` section's.
  A probe of a route proves nothing unless the route carried the text before it was hidden: the
  `hidden-text` section checks that first.
  CI audits every leak probe so (`AUDIT=1 tools/acl_check.sh`, about four minutes) and fails on one
  that finds nothing as the owner and is not in `tools/probe_silent.txt` (22 §4.2). The list is of
  the whole battery: run with `SECTIONS`, a section that reads what another wrote may differ from it.
  A section whose probe is answered differently as time passes (a job still waiting, then done)
  says itself that the route carried the text (`proven`), or the audit's result changes from run to run.
  A probe of something decided and not built goes in as `owed(reason, …)`, not `absent`: it is
  printed with `..`, is no finding while it leaks, and becomes one (`STALE`) when it stops, which
  is the day to make it an `absent` probe. Do not leave such a probe out or comment it out.
  A dump is named to the second, and a suppression reaches a dump taken in the second of either
  of its ends (0118 A8): the `dumps` section waits a second on each side of every dump it takes,
  and two dumps asked for in one second are one. No route and no command writes a `read`
  restriction on a graph (the in-process tests write `view.acl`), so the battery has no probe
  under one; each section that would have one checks that the restriction is still refused, and
  that check fails when it no longer is. A load's records have no activity row, so no route
  gives their place in the log: the `lag` section asks the database with `psql`, and takes a row
  out of `view.activity` to make a record whose projection has not run.
  The probe sees the REST routes, and outside `rest.php` only the routes `routes.toml` lists
  that the server reports: `/dumps/…` and `/.well-known/tlog/…` (0108 A1). A read of
  `Special:EntityData`, `/entity/{id}`, a site page or the auth base writes no `route` line, so
  a baseline line for one of those would stay however much a section read it. A new route
  under the tlog wildcard needs its name in `modules::tlog::route` and a row in `routes.toml`,
  or the probe's strict check fails the first run that reads it.
  A run that passes section by section can fail whole: through the web tier the anonymous `read`
  limit makes the sessions wait, and a wait in the wrong place changes what the web tier holds.
  On 2026-12-10 eight checks of the `cache` section failed only in the full `WEB=1` run, where a
  wait fell while the tenant was private and the web tier kept the private `siteinfo` into the
  minute after (0057 A25). Run both modes whole before pushing, not the new sections alone.
  The runner takes a waiting job within a second, so a check of what a job looks like while it
  waits races it: the `jobs` section's passed on a laptop and failed in CI on 2026-12-10, where
  the export had finished before the sysops read it. Such a check reads the job at once, judges
  each answer by the `status` it carries, counts nothing unless every answer is of the waiting
  job, and submits another job when the runner was first (`waiting_form`).
- A test that changes a table (a trigger, a constraint) while something migrates the same database
  races the grants of the migrations, and the migrator's own where one is missing (0013 A142):
  `GRANT … ON ALL TABLES` changes each table's row in `pg_class` and takes no lock on the table,
  so the later of the two fails with "tuple concurrently updated" (`XX000`), and that can be the
  migration. Trying the test's own statement again mends only half of it: hold the other side at a
  lock it takes after its grants, as `restoring` in
  `triplespace-server/tests/moderation/rebuild.rs` does (2027-01-01).
- A test that writes `view.acl` directly (bypassing records) calls `write_acl` and `remove_acl`
  in `triplespace-server/tests/common/mod.rs` (`mod common;`), which move the tenant's L0
  epoch on as the ACL projection does (0014 A39); after a bare `INSERT` the server's L0 goes
  on answering the tenant's chains, sets and "nothing hidden" from before.
- `tests/moderation.rs` has helpers for more accounts: `instance(name)` (a fresh database per
  test), `account(router, name, password)` (`action=createaccount`, solving the challenge) and
  `grant(app, name, group)` (a membership record written through the pipeline).
- Entities have no `view.page` row: code that checks "does this page ID exist" must also look in
  `view.entity` (SCA-436).
- An XML dump's entity JSON carries no snak `datatype`; `sync` fills them from the dump's property
  pages (`DumpPropertyTypes`). The API's `wbgetentities` carries them, so the follower applies no
  typing; a mock wiki built from dump text must add them or every state reads as changed.
- `Index::observe` is idempotent (a follower re-reads items): the same item with the same key is
  not a conflict, and a changed key releases the old one.
- Applied migrations are checksummed (`ops.migration`): never edit one, even a comment; add a new
  migration.
- Pywikibot's API cache can mask whether a fix worked; clear it between runs.
- The fuzz targets (`fuzz/`, 22 §4.9) need a nightly toolchain and cargo-fuzz; `fuzz/run.sh`
  seeds and runs one. On a Mac whose Command Line Tools ship an incomplete
  `usr/include/c++/v1`, libfuzzer-sys's C++ build fails with `'cassert' file not found`
  although the SDK has it: point cc-rs at the SDK's copy,
  `CXXFLAGS="-I$(xcrun --show-sdk-path)/usr/include/c++/v1"`. Linux CI needs nothing.
  cargo-fuzz builds for the triple it was compiled for, not the toolchain's host: a prebuilt
  cargo-fuzz from cargo-binstall (what CI's `install-action` falls back to) is a musl binary,
  and a bare `cargo fuzz run` then fails with `sanitizer is incompatible with statically
  linked libc`. `run.sh` passes `--target` with the nightly host triple; pass it by hand when
  reproducing a crash too.
- `fuzz/` is its own workspace with its own `Cargo.lock`, and CI's Lint job checks it with
  `--locked`. A new dependency of a crate it uses (`scatter-log`, `scatter-pages`, the wikitext
  crates…), a new workspace crate included, fails Lint with `cannot update the lock file
  fuzz/Cargo.lock`. Refresh it in the same change:
  `cargo metadata -q --manifest-path fuzz/Cargo.toml --format-version 1 >/dev/null`.
- A test that writes rows of `view` directly proves the reader and nothing else. Entity
  search was ranked by `view.entity_ref` and tested by inserting its rows, while no
  projection wrote the table: the ranking passed its tests and did nothing on a real
  instance. Where a reader depends on a table, have one test reach it through a real write
  and the worker (`references_written_by_edits_order_the_results` in
  `crates/triplespace-server/tests/search.rs` is the pattern), and check that something
  writes the table before building on it: `grep -rn 'INSERT INTO view.<table>' crates/*/src`.
- On a Mac, Homebrew's Postgres refuses to start from a shell with no locale ("postmaster
  became multithreaded during startup"): start it with `LC_ALL=C`.
- Every API request is counted in the `read` rate class (07 §6.2), 1,000 a minute for an
  anonymous address. A check that reads a few hundred entities without logging in passes it
  and gets `429` with `Retry-After`; `tools/api_check.py` waits as told and goes on, and a new
  check that reads in bulk must do the same or log in.
- A test that looks for the front end's hashed files in a page must allow for a build without
  `ui/dist`: CI's Rust job has no Node, and its pages link no stylesheet or script
  (`triplespace_ui::assets::entries()` says what the build has).
- **With a test Valkey, every test instance shares the counters that are kept in it.** The
  rate-limit and account-creation counters (`rl:{class}:{tenant}:{address}`) are under no
  cache epoch, and the test instances all have the tenant `lbwiki` and one client address,
  so with `TRIPLESPACE_TEST_VALKEY_URL` set the seventh account a run creates through a
  server with L1 on is refused (`acct_creation_throttle_hit`), in whichever test asks for it,
  and the count lasts a day. The `moderation` tests raise `account.creation_limit` where they
  turn L1 on (`l1::with_l1`); a test elsewhere that turns L1 on and registers accounts must
  do the same. Without the variable nothing shows, since the count is then each database's.
- The response cache's Valkey test needs `TRIPLESPACE_TEST_VALKEY_URL`:
  `crates/triplespace-client/tests/response_cache.rs` runs the same rules against the
  in-process cache and against a Valkey, and without the variable the Valkey half prints
  "skipping" and passes vacuously, as the database tests do without theirs.
  `tools/dev_env.sh` starts a `valkey-server` or `redis-server` on port 6390 where one is
  installed and exports the variable; CI runs a `valkey` service. The TLS run of the same
  test needs `TRIPLESPACE_TEST_VALKEY_TLS_URL` and `TRIPLESPACE_TEST_VALKEY_CA_FILE` and skips
  likewise: `dev_env.sh` makes a throwaway authority and certificate with `openssl` under
  `target/valkey-tls/` and starts a second server with TLS on port 6391.
- **`mkdocs build` writes `site/` at the repository root.** It is ignored (`.gitignore`), since
  Read the Docs builds the site and nothing of it is committed (24 §16). Before it was ignored,
  a `git add -A` after a local build committed 272 built pages to a pull request.
- **A talk page is written by its threads alone, and a talk namespace has no subpages.**
  `action=edit` on a title in a talk namespace answers `no-direct-editing`: a test makes a talk
  page by posting a thread on its subject (`POST /thread`). `Project talk:Foo/bar` is not a
  subpage of `Project talk:Foo`; of the registry's talk namespaces only `Query talk` has
  subpages, so a test of what a talk page encloses uses `Query:Foo` and `Query:Foo/doc`.
- **An ACL written straight into `view.acl` is not validated.** `common::write_acl` in the server
  tests takes the target as a string: a tenant's is `acl:tenant:{slug}`, and a misspelt one
  (`acl:tenant`) is stored and read by nothing, so the test passes while restricting nothing.
  Assert that the restriction changed an answer before asserting what it left alone.
- **Two free ports asked for one after the other can be the same port.** A test that binds
  `127.0.0.1:0`, reads the port and drops the listener, twice, may be handed one port for both;
  the process under test then binds the first listener and fails on the second. Hold both
  listeners until both ports are read (`free_ports` in `crates/triplespace-web/tests/ready.rs`),
  and wait for the start-up line of the listener meant, not for any line with the port in it
  (2026-12-17).
- **A transaction in one test's database holds back vacuums in every other's.** The oldest
  running transaction is the cluster's, and the tests' databases share one server, so a test
  of the erasure worker (`triplespace_projections::vacuum::pass`) that passes alone finds
  nothing ready to vacuum while other tests run. Repeat the pass until the queue is empty, as
  `an_erasure_queues_its_tables_and_the_worker_vacuums_them` does, and never assert on the
  first one (2026-12-18).
- **A pass of the erasure worker vacuums one role's schemas, and leaves the other's rows
  queued.** `vacuum::pass(app.pool(), vacuum::PUBLIC)` takes the tables of `log` and `view`;
  a table of `private`, which an erased binding or login queues, is taken only by
  `vacuum::pass(app.accounts_pool(), vacuum::PRIVATE)`. A test that erases a sign-in method
  and then waits for `ops.erase_vacuum` to be empty must run both, or it waits for ever
  (2026-12-28).
- **A test that rebuilds with `Pipeline::rebuild` leaves the views marked as not whole.** Over a
  `PgBackend` it sets the mark of `ops.rebuild` before it empties them
  ([03](../architecture/03-storage-caches-and-search.md) §6.1), and what takes the mark away is
  the end of `triplespace rebuild`, not of the replay. The API then answers 503 to every request
  and every other backend refuses its next unit of work, while the test's own goes on. Call
  `backend().rebuilt(&[])` once the replay has ended, as
  `a_partition_rebuild_keeps_the_other_partitions_acls` does; with the projections' names in
  place of `&[]` it leaves the mark where one is behind. Or run `status::rebuild_database`
  (2026-12-30).
- **A rebuild waits ten seconds for what is being read, in a test too.** Give the backend
  `waits_for_reads(Duration::ZERO)`, or `status::Rebuild` `wait_for_reads: 0`;
  `status::rebuild_database` and `rebuild_in` do not wait (2027-01-02).
- **A test that holds a unit of work open stops every rebuild it then runs.** A rebuild waits for
  what was open before it (`triplespace_db::rebuild::LOCK`), for ten minutes, and refuses new
  units of work meanwhile. End it first, or run the rebuild as a task and end it while that
  waits, as `a_rebuild_waits_for_open_units_of_work_and_lets_none_begin_meanwhile` does
  (2026-12-30).
- **The log dates its records, not the test.** An append asks for a time, and the record gets
  the database's clock instead where the time asked for is not after the log's newest record or is
  ahead of that clock ([03](../architecture/03-storage-caches-and-search.md) §2.1). Of a test that
  gives one `NOW` to every write, the first transaction gets it, and each one after it the time at
  which the test runs. Take a record's time from the record, not from the `now` that was asked for,
  and compare the views of two runs as `views` in `triplespace-api-ingest`'s `end_to_end` test does:
  by the order of the log's times, or without them where the runs append in different numbers of
  transactions. A log with times in the wrong order, as an older release could leave, is made with
  `log::append_slot`, which keeps what it is given, and one that is ahead of the clock by moving
  `newest_at` (2026-12-31).
