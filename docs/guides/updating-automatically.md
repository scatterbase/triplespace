# Updating an instance automatically

You run a Triplespace instance and want it to follow the repository without anyone logging in to
upgrade it. This guide sets up a systemd timer that checks `main` every ten minutes. Once CI has
passed on a new commit, the timer builds it and moves the instance onto it, then checks that the
site answers. If the migration or the check fails, it puts the old binaries and the old database
back.

Triplespace has no release channel or built-in updater yet, so the commits on `main` that pass CI
are the releases. Use this on a staging or test instance, or anywhere you are content to run
`main`. It assumes an instance that already runs under systemd, set up as in the
[Quickstart](quickstart.md) or [Hosting several wikis](hosting-several-wikis.md), with the
owner's `.env` and the server's own logins.

## How it works

Every ten minutes, `triplespace-update.timer` runs one script, as a user of its own:

1. **Fetch `main`.** If its newest commit is the one deployed, or one that failed before, stop.
2. **Wait for CI.** Ask GitHub for the `ci.yml` run on that exact commit. Until it has finished,
   stop and look again next time; if it failed, mark the commit as failed and skip it.
3. **Build** the front end, the component manifest and the three binaries, as the Quickstart
   does. Install them in a new directory, `releases/<commit>`. Then ask the new binary whether
   the instance's views are whole (`triplespace status --views`). While a rebuild runs, or after
   one stopped, stop here and look again next time: the wiki answers 503 then whichever release
   runs it, so no check could pass ([below](#when-a-rebuild-has-stopped)).
4. **Cut over.** Stop the server and the provisioner, copy the database to
   `<database>_predeploy`, run `triplespace migrate` with the new binary, point
   `releases/current` at the new directory, and start both again.
5. **Check** that `/healthz` and `Special:Version` answer 200 and that the provisioner is
   running.
6. **Roll back** if the migration or the check failed: put the copied database back, point
   `current` at the previous release, start again and mark the commit as failed. The database it
   replaces is kept as `<database>_undone` until the next update.

Everything that uses the database has to be stopped for this, a server on another machine too,
which the script does not know of. What is still connected when the copy is made stops the
update there: the services start again and the next look tries the same commit. What connects
later, and keeps a transaction open, holds up `triplespace migrate`. It waits a moment at a time,
says so in the journal, and fails after a minute with the name and process of what it waited for.
The script then rolls back, but the copied database cannot be put back either until that
connection is closed: the wiki stays down, and the journal says why every ten seconds. Stop what
it names and the rollback ends by itself. A server of the older release that was not stopped and
gets by all this composes some entities again as the older release did: `triplespace migrate`
notes that something was connected, and `triplespace rebuild` puts them right once it is stopped.

The script may be stopped at any line, by a reboot for one, and the next run ends what it began.
Where the database was being migrated or put back, it puts it back. Where nothing was migrated
yet, it starts the update again. Where the new release was in place and not checked yet, it makes
the check; if that fails then, it says so and leaves it to you to [undo the
update](#undoing-an-update-by-hand), since people may have written to the wiki in between.

The instance is down from step 4 to step 5, which is about as long as Postgres takes to copy the
database. The copy stays until the next update replaces it, so the last update can always be
undone. It also means the disk needs room for the database twice.

Rolling back takes the database as well as the binaries because neither one works without the
other. The server refuses to start on a database a newer binary has migrated, just as it refuses
one an older binary left behind ([0033](../decisions/0033-backend-stack.md) A20, A31).

## Before you start

- **The instance runs under systemd** as two services, `triplespace-server` and
  `triplespace-provision`, from a directory that holds their environment files
  (`/srv/triplespace` below). Step 3 changes the binary path they start.
- **The machine can build Triplespace.** The update user needs the Rust toolchain through
  `rustup`. Node 22 or later, `git`, `curl`, `jq` and the Postgres client tools must be
  installed for everyone. The first build, with nothing cached, took 44 minutes of CPU and peaked at
  8.4 GB of memory on the project's staging host; later builds reuse the `target` directory. The checkout and its `target` directory take a few gigabytes more.
  If the system's Node is older than 22, see the end of step 1.
- **The owner login can copy the database.** The script copies, drops and renames the database as
  the owner, the login in the instance's `.env` that `triplespace migrate` uses. That role needs
  `CREATEDB`:

  ```sql
  ALTER ROLE triplespace CREATEDB;   -- the owner role in your .env
  ```

- **Nothing else holds a connection to the database during the cut-over.** Postgres copies a
  database only while nobody is connected to it. If a `triplespace` command is running, such as
  an adoption, the update starts the services again and tries the same commit ten minutes later.

## 1. Create the update user and its checkout

```sh
sudo useradd --system --create-home --home-dir /var/lib/triplespace-update \
  --shell /bin/bash triplespace-update
sudo -u triplespace-update -H sh -c '
  cd
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  git clone https://github.com/scatterbase/triplespace.git src
  mkdir state
'
```

The toolchain pinned in `rust-toolchain.toml` installs itself on the first build. Use `sudo -u …
-H` here, not `sudo -iu`: with `-i`, sudo passes the script to a login shell in a form that
breaks on its line breaks.

If the system's Node is older than 22, give the update user a Node of its own instead of changing
the system's. Unpack a 22.x Linux build from [nodejs.org](https://nodejs.org/dist/latest-v22.x/),
after checking it against that directory's `SHASUMS256.txt`, into
`/var/lib/triplespace-update/node`, and add `/var/lib/triplespace-update/node/bin` to the `PATH`
in the service (step 5).

Give the update user the owner login in a file only it can read. Use the same URL as in the
instance's `.env`, plus the same login on the `postgres` database, from which the script copies,
drops and renames the instance's database:

```sh
sudo -u triplespace-update tee /var/lib/triplespace-update/owner.env >/dev/null <<'END'
OWNER_URL=postgres://triplespace:…@localhost/triplespace
MAINTENANCE_URL=postgres://triplespace:…@localhost/postgres
END
sudo chmod 600 /var/lib/triplespace-update/owner.env
```

If the owner logs in over Postgres's local socket by peer authentication, with no password
(`postgresql://owner@%2Fvar%2Frun%2Fpostgresql/triplespace`), the update user's own name does not
match the role. Map it in `pg_ident.conf` and use the map for that role in `pg_hba.conf`, above
the general `local all all peer` line, then `sudo systemctl reload postgresql`. The map must also
list the owner's own system user, or that user can no longer log in:

```text
# pg_ident.conf
triplespace-update  owner               owner
triplespace-update  triplespace-update  owner

# pg_hba.conf
local   all   owner   peer map=triplespace-update
```

Then `owner.env` holds the same socket URLs, with `postgres` as the database in
`MAINTENANCE_URL`.

## 2. Let it stop and start the services

These are the only commands the update user runs as root. Write them to a sudoers file and check
it:

```sh
sudo tee /etc/sudoers.d/triplespace-update >/dev/null <<'END'
triplespace-update ALL=(root) NOPASSWD: /usr/bin/systemctl stop triplespace-provision triplespace-server, /usr/bin/systemctl start triplespace-server triplespace-provision
END
sudo chmod 440 /etc/sudoers.d/triplespace-update
sudo visudo -cf /etc/sudoers.d/triplespace-update
```

## 3. Run the services from `releases/current`

The update user owns `releases`. The server's user only reads and runs what is in it. Move the
binaries the instance runs now into a first release, and point `current` at it:

The update user must be able to reach `releases`. If `/srv/triplespace` is closed to other users
(mode `0770` or `0750`), let them pass through it without reading it: `sudo chmod o+x
/srv/triplespace`. The files in it keep their own modes, so the environment files and the key
stay closed.

```sh
sudo install -d -o triplespace-update -m 0755 /srv/triplespace/releases
sudo -u triplespace-update sh -c '
  cd /srv/triplespace/releases && mkdir initial &&
  cp /usr/local/bin/triplespace /usr/local/bin/triplespace-server /usr/local/bin/triplespace-web initial/ &&
  ln -s initial current
'
```

Use the path where your binaries are installed now in place of `/usr/local/bin`. Then change
`ExecStart` in both units to start from `current`. Use `sudo systemctl edit --full` on each, or
edit the files in `/etc/systemd/system`:

```ini
# triplespace-server.service
[Service]
User=triplespace
WorkingDirectory=/srv/triplespace
Environment=TRIPLESPACE_ENV_FILE=/srv/triplespace/server.env
ExecStart=/srv/triplespace/releases/current/triplespace-server
Restart=on-failure

# triplespace-provision.service
[Service]
User=triplespace
WorkingDirectory=/srv/triplespace
Environment=TRIPLESPACE_ENV_FILE=/srv/triplespace/provision.env
ExecStart=/srv/triplespace/releases/current/triplespace provision
Restart=on-failure
```

```sh
sudo systemctl daemon-reload
sudo systemctl restart triplespace-server triplespace-provision
```

## 4. Install the script

Install it outside the checkout, so that checking out a new commit never rewrites the script while
it runs. It does not update itself either: when this guide's script changes, install it again. Set the variables at the top for your instance. `HEALTH_HOST` must be the host name of
one of its wikis, because in production mode the server answers 421 for any other host.

```sh
sudo install -d /usr/local/lib/triplespace-update
sudo tee /usr/local/lib/triplespace-update/update.sh >/dev/null <<'SCRIPT'
#!/bin/bash
# Move this Triplespace instance to the newest commit on main once CI has passed on it.
# Runs as triplespace-update from triplespace-update.timer. Log: journalctl -u triplespace-update
set -euo pipefail

HOME_DIR=/var/lib/triplespace-update
SRC=$HOME_DIR/src                  # the checkout it builds
STATE=$HOME_DIR/state              # lock, DEPLOYED, failed, undo
RELEASES=/srv/triplespace/releases # one directory per release, and `current`
DB=triplespace                     # the instance's database
HEALTH_HOST=wiki.example.org       # one of its wikis' host names
LISTEN=127.0.0.1:8080              # where triplespace-server listens
KEEP=5                             # releases to keep
GITHUB=scatterbase/triplespace

# shellcheck source=/dev/null
. "$HOME_DIR/owner.env"            # OWNER_URL, MAINTENANCE_URL
exec 9>"$STATE/lock"
flock -n 9 || exit 0

start() { sudo systemctl start triplespace-server triplespace-provision; }
stop() { sudo systemctl stop triplespace-provision triplespace-server; }
point() { ln -sfn "$1" "$RELEASES/current.new" && mv -T "$RELEASES/current.new" "$RELEASES/current"; }
applied() { psql -At "$OWNER_URL" -c 'SELECT count(*) FROM ops.migration'; }
# `undo` names the release that an update leaves and the commit it moves to, from the copying on:
# with the number of migrations the database had then, until the new release is `current`, and
# without it once the update is to be undone. Written in one step, so that it is whole or not there.
note() { echo "$*" >"$STATE/undo.new" && mv "$STATE/undo.new" "$STATE/undo"; }
# Puts back the copied database and the release $PREV, and starts the services. The two
# databases change names together, so that there is always a whole one. The one that was replaced
# stays as ${DB}_undone until the next update.
undo() {
  local copy
  stop || true
  while true; do
    copy=$(psql -At "$MAINTENANCE_URL" -c "SELECT 1 FROM pg_database WHERE datname = '${DB}_predeploy'") || exit 1
    [ -n "$copy" ] || break # it has its old name again
    dropdb --if-exists --maintenance-db="$MAINTENANCE_URL" "${DB}_undone"
    psql -q -1 -v ON_ERROR_STOP=1 "$MAINTENANCE_URL" -c "ALTER DATABASE \"$DB\" RENAME TO \"${DB}_undone\"" \
      -c "ALTER DATABASE \"${DB}_predeploy\" RENAME TO \"$DB\"" && break
    echo "the database cannot be put back while something else is connected to it; trying again"
    sleep 10
  done
  point "$PREV"
  start
}
if [ -e "$STATE/undo" ]; then
  echo "the last run was stopped in the middle; ending what it began"
  read -r PREV SHA HAD <"$STATE/undo"
  NOW=$(applied)
  if [ -n "$HAD" ] && { [ "$NOW" = "$HAD" ] || [ "$(readlink -e "$RELEASES/current")" != "$PREV" ]; }; then
    # Nothing was migrated yet, or all of it was and the new release is in place: whichever
    # release is `current` fits the database, and may have taken writes since.
    start
  else
    undo
    [ -n "$HAD" ] || echo "$SHA" >>"$STATE/failed"
  fi
  rm "$STATE/undo"
fi

cd "$SRC"
git fetch -q origin main
SHA=$(git rev-parse origin/main)
SHORT=${SHA:0:8}
[ "$SHA" = "$(cat "$STATE/DEPLOYED" 2>/dev/null)" ] && exit 0
grep -qx "$SHA" "$STATE/failed" 2>/dev/null && exit 0

# CI's run on main for exactly this commit.
CI=$(curl -fsS "https://api.github.com/repos/$GITHUB/actions/workflows/ci.yml/runs?branch=main&event=push&head_sha=$SHA&per_page=1" |
  jq -r '.workflow_runs[0] // {} | "\(.status) \(.conclusion)"')
case $CI in
  "completed success") ;;
  completed\ *) echo "$SHORT: CI ${CI#completed }; skipping it"; echo "$SHA" >>"$STATE/failed"; exit 0 ;;
  *) echo "$SHORT: CI has not finished; waiting"; exit 0 ;;
esac

# A release that is there is whole: a look that left the update for later built it.
NEW=$RELEASES/$SHA
if [ ! -d "$NEW" ]; then
  echo "building $SHORT"
  git checkout -q --force --detach "$SHA"
  if ! (cd ui && npm ci --no-audit --no-fund && npm run build) >/dev/null ||
    ! cargo xtask manifest >/dev/null ||
    ! cargo build -q --release --locked -p triplespace-cli -p triplespace-server -p triplespace-web; then
    echo "$SHORT: the build failed"; echo "$SHA" >>"$STATE/failed"; exit 1
  fi
  rm -rf "$NEW.part"
  mkdir -m 0755 "$NEW.part"
  install -m 0755 target/release/triplespace target/release/triplespace-server target/release/triplespace-web "$NEW.part/"
  mv "$NEW.part" "$NEW"
fi
PREV=$(readlink -e "$RELEASES/current")

# Whether the instance's views are whole: 1 where they are not, 2 where that could not be
# asked. Where a rebuild runs or has stopped, every release answers 503, so that says nothing
# against this one. Asked of the new binary: the one that runs may be too old to know.
whole() {
  local views
  views=$("$NEW/triplespace" status --views --database "$OWNER_URL") ||
    { echo "$SHORT: could not ask whether the views are whole"; return 2; }
  [ "${views%% *}" = whole ] || { echo "$SHORT: $views"; return 1; }
}
whole || { no=$?; echo "$SHORT: trying again later; its release is $NEW"; exit $((no - 1)); }

rollback() {
  echo "$SHORT: $1; rolling back to $(basename "$PREV"), and keeping the database it leaves as ${DB}_undone"
  trap - EXIT # the release before cannot run on this database
  undo
  echo "$SHA" >>"$STATE/failed"
  rm -f "$STATE/undo"
  exit 1
}

# It is `current` already where a run was stopped between moving to it and checking it.
if [ "$PREV" != "$NEW" ]; then
  stop
  trap start EXIT # whatever happens from here, the services start again
  dropdb --if-exists --maintenance-db="$MAINTENANCE_URL" "${DB}_predeploy"
  dropdb --if-exists --maintenance-db="$MAINTENANCE_URL" "${DB}_undone"
  if ! createdb --maintenance-db="$MAINTENANCE_URL" -T "$DB" "${DB}_predeploy"; then
    echo "$SHORT: could not copy the database (is something else connected?); trying again later"
    exit 1
  fi
  HAD=$(applied)
  note "$PREV" "$SHA" "$HAD"
  "$NEW/triplespace" migrate --database "$OWNER_URL" || rollback "migrate failed"
  point "$NEW"
  rm "$STATE/undo"
fi
start
trap - EXIT

ok=
for _ in $(seq 30); do
  sleep 2
  h=$(curl -s -o /dev/null -w '%{http_code}' -H "Host: $HEALTH_HOST" "http://$LISTEN/healthz" || true)
  p=$(curl -s -o /dev/null -w '%{http_code}' -H "Host: $HEALTH_HOST" -H 'X-Forwarded-Proto: https' \
    "http://$LISTEN/wiki/Special:Version" || true)
  if [ "$h" = 200 ] && [ "$p" = 200 ] && systemctl -q is-active triplespace-provision; then ok=1; break; fi
done
if [ -z "$ok" ]; then
  # A rebuild that began since the cut-over: nothing to roll back for, or to roll back under.
  whole && no=0 || no=$?
  if [ "$no" != 1 ] && [ "$PREV" = "$NEW" ]; then
    # Time has passed since the move, and the copy has nothing of what was written in it.
    echo "$SHORT: the health check failed (healthz $h, Special:Version $p); undo the update by hand if it stays so"
    exit 1
  elif [ "$no" != 1 ]; then
    note "$PREV" "$SHA" || true # a full disk does not stop the rollback
    rollback "the health check failed (healthz $h, Special:Version $p)"
  fi
  echo "$SHORT: runs, and could not be checked (healthz $h, Special:Version $p)"
fi

echo "$SHA" >"$STATE/DEPLOYED"
# The newest releases stay; `current` is a link, which find does not count as a directory.
find "$RELEASES" -mindepth 1 -maxdepth 1 -type d -printf '%T@ %p\n' | sort -rn |
  tail -n +$((KEEP + 1)) | cut -d' ' -f2- | xargs -r rm -rf
echo "deployed $SHORT; the database before it is kept as ${DB}_predeploy"
SCRIPT
sudo chmod 755 /usr/local/lib/triplespace-update/update.sh
```

## 5. Add the service and the timer

```sh
sudo tee /etc/systemd/system/triplespace-update.service >/dev/null <<'END'
[Unit]
Description=Update Triplespace to the newest commit on main once CI has passed
After=network-online.target postgresql.service
Wants=network-online.target

[Service]
Type=oneshot
User=triplespace-update
Environment=PATH=/var/lib/triplespace-update/.cargo/bin:/usr/local/bin:/usr/bin:/bin
ExecStart=/usr/local/lib/triplespace-update/update.sh
Nice=10
IOSchedulingClass=best-effort
IOSchedulingPriority=7
TimeoutStartSec=2h
END

sudo tee /etc/systemd/system/triplespace-update.timer >/dev/null <<'END'
[Unit]
Description=Check main for a Triplespace update every ten minutes

[Timer]
OnBootSec=5min
OnUnitInactiveSec=10min

[Install]
WantedBy=timers.target
END

sudo systemctl daemon-reload
sudo systemctl enable --now triplespace-update.timer
```

**Pass `--now`.** `enable` on its own starts the timer only at the next boot. Until then, the
service runs only when someone starts it by hand, and the instance never updates.

## 6. Check it

Run the first update now rather than waiting for the timer, and follow it:

```sh
sudo systemctl start --no-block triplespace-update.service
journalctl -fu triplespace-update
```

It should print `building …`, the output of `migrate`, then `deployed …`. After that:

```sh
systemctl list-timers triplespace-update.timer     # NEXT should be a time, not "n/a"
sudo cat /var/lib/triplespace-update/state/DEPLOYED   # the commit that is running
readlink /srv/triplespace/releases/current
```

## Day to day

| To | Run |
|---|---|
| See what it did | `journalctl -u triplespace-update` |
| Pause updates | `sudo systemctl stop triplespace-update.timer` |
| Resume them | `sudo systemctl start triplespace-update.timer` |
| Retry a commit marked as failed | Delete its line from `/var/lib/triplespace-update/state/failed` |
| Skip a commit | Add its full hash to that file |

Pause the timer before you run a long `triplespace` command such as an adoption or a rebuild.
That command's connection already blocks the cut-over. Pausing also stops the build from
competing with it for the machine.

Where an update asks you to run `triplespace rebuild`, run it once the update is in, with the
binary that is running now:

```sh
sudo -u triplespace-update -H bash -c '
  . ~/owner.env
  /srv/triplespace/releases/current/triplespace rebuild --database "$OWNER_URL"'
```

During a rebuild the wiki answers 503 to everyone, and no update is made. If it says *nothing was
rebuilt: the log has lost records*, the wiki goes on as it was: look for a backup that still holds
them before you pass `--accept-lost`, which rebuilds without them and ends by naming what the wiki
now lacks.

## When a rebuild has stopped

If a rebuild stops with an error, the wiki goes on answering 503 until one has come to its end,
and the timer makes no update meanwhile. While `main` has a newer commit, the journal says
`rebuilding since …: the views are not whole, or about to be emptied` at every look. No commit is marked as failed for
it, so updates go on by themselves once the views are whole.

Fix what the error named and run `rebuild` again, as above. If the error is a fault of
Triplespace that a newer commit fixes, move the instance to that commit by hand, since the timer
waits. The script has already built it, in the directory it names in the journal. Stop the timer
and the script as an administrator (`sudo systemctl stop triplespace-update.timer
triplespace-update.service`). If there is a file `state/undo` in the update user's home, a
rollback has not ended: start the service once and let it end, since the next step drops the
copy it needs. Then, as `triplespace-update` (`sudo -iu triplespace-update`):

```sh
. ~/owner.env
new=/srv/triplespace/releases/<commit>
sudo systemctl stop triplespace-provision triplespace-server
dropdb --if-exists --maintenance-db="$MAINTENANCE_URL" triplespace_predeploy
createdb --maintenance-db="$MAINTENANCE_URL" -T triplespace triplespace_predeploy
$new/triplespace migrate --database "$OWNER_URL"     # must succeed before you go on
ln -sfn $new /srv/triplespace/releases/current
echo <commit> > ~/state/DEPLOYED
sudo systemctl start triplespace-server triplespace-provision
$new/triplespace rebuild --database "$OWNER_URL"
```

The services start under the stopped rebuild and wait for the new one, so the wiki answers as
soon as that has ended. Start the timer again then.

A line that begins with `restoring` in place of `rebuilding` is a restore that did not finish. No
rebuild ends it: restore again, into an empty database
([Moving an instance](moving-an-instance.md)).

## Undoing an update by hand

The script rolls back on its own only when the migration or the health check fails. If a release
passes both and turns out wrong later, put the previous one back by hand. **The wiki then has
nothing that was written since that update**, because this restores the copy taken just before it.

Stop the timer first, and the script, as an administrator:

```sh
sudo systemctl stop triplespace-update.timer triplespace-update.service
```

Then, as `triplespace-update` (`sudo -iu triplespace-update`), whose sudoers rule allows the two
`systemctl` commands below:

```sh
sudo systemctl stop triplespace-provision triplespace-server
. ~/owner.env
# Both or neither; it must succeed before you go on. If there is no triplespace_predeploy, or
# there is a triplespace_undone, the script has rolled back already.
psql -1 -v ON_ERROR_STOP=1 "$MAINTENANCE_URL" \
  -c 'ALTER DATABASE triplespace RENAME TO triplespace_undone' \
  -c 'ALTER DATABASE triplespace_predeploy RENAME TO triplespace'
ln -sfn /srv/triplespace/releases/<previous commit> /srv/triplespace/releases/current
cat ~/state/DEPLOYED >> ~/state/failed
echo <previous commit> > ~/state/DEPLOYED
rm -f ~/state/undo
sudo systemctl start triplespace-server triplespace-provision
```

What was written since the update is still in `triplespace_undone`, which the next update drops.
Resume the timer once `main` has a fix. To keep the writes instead, leave the database alone and
wait for that fix: the binaries alone cannot go back to a release older than the database's schema.

## What this does not do

- **No updates without downtime.** Both services stop for the cut-over. Several replicas cannot
  be updated one at a time, because a replica on the old binary refuses to start on a migrated
  database ([0033](../decisions/0033-backend-stack.md) A31). A replica of the old version that is
  left running past the migration is no better: it takes no notice of what the new version
  added, such as the limits kept with a queued job or the lock that keeps a rebuild's half-built
  views from being served. Stop every replica before the first one starts on the new version.
- **No backups.** `<database>_predeploy` holds only the state before the last update, and it lives
  on the same Postgres. Keep taking backups as
  [Moving an instance](moving-an-instance.md) describes.
- **The web tier is not restarted.** The script installs `triplespace-web` but does not stop or
  start it. If you run one, add its service to the sudoers rule and to `start` and `stop`.
