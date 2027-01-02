# Moving an instance to another installation

You run a Triplespace instance and want it somewhere else: a new server, a new Postgres, a new
data centre. This guide takes the whole instance across (every wiki on it, its full history,
accounts, settings, keys and queued work) so that the new installation carries on where the
old one stopped. Nothing is renumbered and nothing is re-signed: every entity, revision, page and
user ID stays the same, and the log still verifies against the instance's signatures.

The design is in [architecture 08](../architecture/08-tenants-and-instances.md) §6.7
(*Rehosting an instance*) and [01](../architecture/01-log-and-records.md) §8; the decisions behind
it are [0103](../decisions/0103-export-transfer-and-backup.md).

!!! note "Moving one wiki is a different job"
    This guide moves an **instance**, everything a `triplespace` database holds. Moving a single
    wiki (tenant) out of an instance into someone else's is a **transfer**
    ([08](../architecture/08-tenants-and-instances.md) §6.2–6.3), which is not built yet:
    `triplespace export --scope transfer` says so. On an instance with only one wiki, moving
    the instance moves the wiki.

## How it works

The old installation writes a **backup**: a directory, called a bundle, holding every partition
of the log verbatim with its checkpoints, the registry of partitions, the operational state that
no replay of the log could recover (queued jobs, inbox read marks, forwarder keys and the like),
and, encrypted, the `private` schema: passwords, sessions, preferences, email addresses. The new
installation **restores** it into an empty database: it loads the log, checks every checkpoint
against it, rebuilds every view from the log, and puts the operational and private state back.

Two things are not in the bundle, and you carry them yourself:

- **The instance signing key** (`triplespace.key`). The new installation signs new checkpoints
  with it, as the same instance; the log's key chain names it.
- **Your configuration**: the environment variables or `.env` file, the server's flags, the
  database logins of each part of the server, and the proxy in front.

The `private` part of the backup is sealed to a **backup key set** that you register in advance.
Its secret keys live off the instance, with the people who may restore it, so a stolen backup
does not give away anyone's password hashes or email addresses. You can make a backup without
it (`--without-private`), but then nobody can log in on the new installation until their
password is set again.

## Before you start

You need:

- **On the new installation**: the Triplespace binaries, built as in the
  [Quickstart](quickstart.md) (steps 1–3), from the **same release as the old installation or a
  newer one**. A restore migrates a backup from an older schema forward, but refuses one written
  by a newer binary than itself. PostgreSQL, and an **empty** database to restore into.
- **On the old installation**: shell access as the database owner, and the instance key file.
- **Disk** for the bundle: roughly the size of the log, plus the private and operational tables.
  For a large mirror this is a lot; put it somewhere both machines can reach, or plan to copy it.
- **Downtime**. The backup is one consistent snapshot, but anything written to the old
  installation after it starts is not in it. Stop writes for the duration (step 3).

The examples use these variables. `OLD` and `NEW` are the owner's database URLs on each side,
the ones in each installation's `.env` that `triplespace instance setup` and `migrate` use, not
the server's own logins. Every command below takes `--database` explicitly, so that nothing
reads the wrong side's `.env` by accident.

```sh
export OLD=postgres://triplespace@old-db/triplespace
export NEW=postgres://triplespace@new-db/triplespace
```

## 1. Register a backup key set (once)

Skip this if your instance already has one: `triplespace backup-key show --database "$OLD"`
prints the set in force, or says that none is registered.

Each person who may restore the instance makes a key **on their own machine**, not on the
server:

```sh
triplespace backup-key generate --out ~/triplespace-backup.key
```

It writes the secret key to the file, readable only by you, and prints the public half,
`backup-key:…`. Keep the secret offline; whoever holds it can open the private part of every
backup sealed to it.

Then register the public halves as the instance's set. **The instance's owner account does
this**, at the farm base (on a fresh instance from the Quickstart, the first wiki's base URL),
as `PUT /w/rest.php/triplespace/v0/backup-keys` while logged in:

```json
{"keys": ["backup-key:…", "backup-key:…"], "threshold": 1, "token": "<csrf token>"}
```

The token is the CSRF token of the owner's session (`action=query&meta=tokens`). `threshold` is
how many of the keys a restore needs: `1` lets any single holder restore; `2` of three keys
means no one person can. On an instance with no owner account, the operator registers the set
from the command line instead:

```sh
triplespace backup-key register --database "$OLD" \
    --key backup-key:… --key backup-key:… --threshold 1
```

A backup is sealed to the set in force when it is made. If you later replace the set, older
backups stay sealed to the old one; `triplespace backup-key reseal` reseals one to the new set,
given enough shares of the old.

## 2. Check that the instance is healthy

```sh
triplespace status --database "$OLD"
```

Every projection should be current, and no migration pending. A backup carries the log, not the
views, so a view that is behind is rebuilt on the other side anyway; but a pending migration or
a stuck job is better found now than mid-move.

**If pages were erased whole under an older version**, look for discussions that only this
database still knows to hide. Where the name of a user is hidden, so are the discussions on their
talk page; but if their user page was erased, or moved away first, no record of that time says
whose page it was, and the restored instance shows them
([09](../architecture/09-security-and-moderation.md) §6.6). This lists them, by wiki, with the
user's key:

```sql
SELECT g.tenant, g.actors, t.thread_id
  FROM view.gone g
  JOIN view.talk_page_thread t ON t.tenant = g.tenant AND t.talk_page_id::text = g.id
 WHERE g.kind = 2 AND 3 = ANY (g.namespaces) AND g.actors <> '{}' AND g.erase_offset IS NULL;
```

Restrict each one whose user's name is hidden to a group, while the server still runs: as an
administrator of that wiki, `PUT /w/rest.php/triplespace/v0/acl/page/<thread_id>` with
`{"restrictions": {"read": {"group": "<group>"}}, "token": "<csrf token>"}`. The backup carries
that. A `triplespace rebuild` of this database needs the same done first.

## 3. Stop writes

Stop `triplespace-server` (and `triplespace-web`, if you run it), and any `triplespace follow`
or `sync` that is running. Anything written after the backup starts would be lost, so nothing
should be able to write. Readers can be served a maintenance page by your proxy meanwhile.

## 4. Sign the log's heads

```sh
triplespace checkpoint --database "$OLD" --key-file /path/to/triplespace.key
```

A running server signs the log's heads by itself, about a minute after they are written. This
signs what was written just before you stopped it. The restore checks each checkpoint against the
records it loads, and the new installation will go on from these signed heads. If the command
reports a partition it could not sign, stop here: that partition's log no longer holds what was
signed before.

## 5. Write the backup

```sh
triplespace export --database "$OLD" --scope backup --out /backups/instance-20261113
```

The directory must not exist or must be empty. Without a registered key set this refuses (step 1);
`--without-private` writes a backup without its sealed part instead, and the bundle records that
it is one.

If the command ends with *wrote everything the log still has … the log has lost records*, records
are missing from the old database: a table was emptied or damaged, by something other than
Triplespace. The bundle holds all that is left. **Do not move yet**, and keep every earlier backup.
One of them may still hold the records, and restoring that one may be better than going on
without them. The error may also say that a whole partition is gone, which is the same matter.

If your wikis hold uploaded files, add `--blobs include --blob-dir data/blobs` (the directory
the server is given as `TRIPLESPACE_BLOB_DIR`): the bundle then carries the files' bytes under
`blobs/`. Without it the backup only lists the files its records name, in `blobs.txt`, and you
copy the blob directory yourself.

Then check the bundle on its own, without a database:

```sh
triplespace verify /backups/instance-20261113
```

It checks every partition's tree, checkpoints, key chain, record bodies and the signatures in
them, that no record and no partition is missing, and that the backup is complete: finished, with
every file of its carried and sealed tables there and unchanged, and with the files' list and
bytes if it was written with them. It exits non-zero on any problem. A line near
the end says what it checked beside the log:

```
backup: carried tables: 9 ok; sealed: 21 files whole, not opened
```

How many there are differs between releases. The sealed files are not opened, since that takes the shares. Run it again on the copy, once the
bundle is on the new machine: it finds a file that was left behind or cut short on the way.
`--level structure` is quicker: of these files it checks only that each is there and as long as
it was.

## 6. Copy what the bundle does not carry

To the new installation, by a channel you trust:

- the **bundle** directory;
- the **instance key**, `triplespace.key`, mode `0600`. Never put it in the bundle's directory,
  nor anywhere the backup is stored: the bundle's sealing protects `private`, not the key;
- your **configuration**: the `.env` file, and `server.env` if the server has its own (see the
  [Quickstart](quickstart.md), step 6), or whatever environment and flags you start
  `triplespace-server` with, and your proxy's configuration. Change the database URLs in them
  to the new database's;
- the server's **`data/` directory**, if you want what is in it: the dumps `triplespace dump`
  wrote (`TRIPLESPACE_DUMPS_DIR`), and mail written by the `log` transport. The log does not
  depend on any of them. Leave the files of queued exports: a restore voids them, and whoever
  wants one asks for it again;
- any **rejects files** you kept from `triplespace sync --rejects …`, if you want them;
- **uploaded file bytes**, if your instance has any and the backup was written without
  `--blobs include`: the `sha256/` directory of each wiki under `TRIPLESPACE_BLOB_DIR`.

## 7. Unseal the shares

Each key holder needed for the restore (as many as the set's threshold) opens their share of the
backup **on their own machine**, with their secret key:

```sh
triplespace backup-key unseal \
    --sealed /backups/instance-20261113/sealed/key.cbor \
    --key ~/triplespace-backup.key \
    --out alice.share
```

`sealed/key.cbor` is a small file; the holder needs only it, not the whole bundle. They send the
resulting share file to whoever runs the restore. A share opens this one backup and no other,
but treat it as a secret until the restore is done, then delete it.

Skip this step for a backup written with `--without-private`.

## 8. Restore into the new database

Create an empty database, as its owner. **Empty** means never migrated: do not run
`triplespace migrate` or `instance create` on it first.

```sh
createdb -h new-db triplespace
triplespace restore --database "$NEW" --bundle /backups/instance-20261113 \
    --share alice.share
```

For a backup that carries file bytes, add `--blob-dir data/blobs`, the directory the new server
will be given: the restore copies them in and checks each against its hash. Without it the
restore is refused, before it touches the database. To leave the files for later, pass
`--without-blobs` instead, and run `triplespace restore-blobs --bundle … --blob-dir …` when you
are ready. Once the new server's store is in place, `triplespace verify-blobs --database "$NEW"
--blob-dir data/blobs` checks that every file the log names is there.

Pass `--share` once per share the set's threshold needs. The restore reads every file of the
bundle through before it touches the database, so a bundle cut short or shares that do not open
it fail at once. Then it migrates the database (making the schemas, roles and grants), loads
every partition and checks its checkpoints, rebuilds every projection from the log, and loads the
operational and private state. It ends by printing how many partitions, records and tables it
restored, and how many private rows of erased wikis it deleted, where the backup held any.

While it runs, `triplespace migrate` and `instance create` on the same database wait for it, and
say so. The restore runs as one command, but not as one transaction. If it stops part way, drop the
database, create it again, and run the restore once more: it refuses a database that is not
empty. Until its last step nothing is served from the new database: a server that already runs
on it answers 503, and `triplespace rebuild` refuses to finish what a stopped restore left.

A backup of a log that had lost records (step 5) is refused, before the database is touched, with
the records it lacks. If no earlier backup holds them, add `--accept-lost` to restore it without
them. Every later backup of the instance will then name them again and exit non-zero, no dump is
written of a wiki whose own entities' log lost any, and `triplespace rebuild` needs
`--accept-lost` too.

The restore then ends by naming what is missing, and what it *passed over*: a record that is
there and needs one that is not, such as the end of a job whose start is lost. If it says that the
record that registers a wiki is gone, that wiki is not served; what it holds is kept, and its
address is given to no other. Requests and erasures of wikis that the lost records may have
settled wait, and the provisioner says what to do
([Hosting several wikis](hosting-several-wikis.md)). If it says that nothing makes a
partition again, that wiki can never save to it: without its `pages` it saves no page, and without
its `local` no item, so look hard for an earlier backup before you go on. A lost record may also
have been one that deleted or hid something, which then shows again: look the wiki over before you
open it to readers. The one loss `--accept-lost` cannot get past is the record that says what the
instance is, and the refusal then says so.

If the restore ends with *the backup is not whole* and names `blobs.txt` or `blobs/`, everything
but the wikis' uploaded files is restored: copy what is missing into the bundle, then run
`triplespace restore-blobs`.

To restore a backup without its private part, or to restore a sealed one without opening it,
pass `--without-private` instead of `--share`. Accounts then cannot log in until their
passwords are set again (`triplespace password set`), and inboxes and preferences are empty.

## 9. Give the server its logins

The restore created the roles each part of the server runs as (`ts_server`, `ts_accounts`,
`ts_notify`) on the new Postgres, but not the **logins** you made for them, which belong to the
Postgres server, not the database. If you ran the server under its own logins on the old
installation (Quickstart step 6), make them again on the new one:

```sql
CREATE ROLE ts_server_login LOGIN PASSWORD '…' IN ROLE ts_server;
CREATE ROLE ts_accounts_login LOGIN PASSWORD '…' IN ROLE ts_accounts;
CREATE ROLE ts_notify_login LOGIN PASSWORD '…' IN ROLE ts_notify;
```

and point the server's `TRIPLESPACE_DATABASE_URL`, `TRIPLESPACE_ACCOUNTS_DATABASE_URL` and
`TRIPLESPACE_NOTIFY_DATABASE_URL` (in `server.env`) at them.

## 10. Check, then start

```sh
triplespace status --database "$NEW"
```

Every partition's head should match the old installation's, and every projection be current. The
last line says that nothing is signed here: the log is signed in one database only, and that is
still the old one. With the old server stopped for good, move signing to the new one:

```sh
triplespace checkpoint --database "$NEW" --key-file /path/to/triplespace.key --take-over
```

Then start the server as you did on the old installation, with the same configuration, and
with `TRIPLESPACE_KEY_FILE` naming the instance key you copied. It refuses to start with any other
key.

Do not start the old server again: its database still counts itself as the one to sign in, and
the two would sign two histories of one log. If you restored the backup only to try it, leave out
`--take-over`, and the copy signs nothing. A copy made of the Postgres server's own files or disk,
rather than with this guide, cannot be told from the original: run a server on one with
`--workers 0`, which signs nothing (nor does it run jobs).

Log in as an ordinary account and as the owner, open a page and an entity, and make a test edit.
Restart any `triplespace follow` you ran.

If a wiki has the update stream on (`updates.enabled`), the new server fills it again by itself. A
triplestore that follows it with `triplespace sparql-sync` is told to start over: load the wiki's
newest dump into it, written by the new server, and follow from there.

## 11. Switch over

Point DNS (or your proxy) for every wiki's host, the farm base and the auth base at the new
installation. Keep the **same base URLs**: they are part of each wiki's identity, in every IRI it
has published. Changing one is an alias record ([08](../architecture/08-tenants-and-instances.md)
§6.1), which the command line does not write yet.

Keep the old database, stopped, until you are satisfied with the new one, then decommission it.
Keep the bundle as your most recent backup, or delete it with the shares.

## Another way: a Postgres dump

`pg_dump` and `pg_restore` also move an instance, without the backup key set: faster for a very
large instance, but not checked against the log's signatures on the way, and it carries
`private` unencrypted, so the dump must be guarded as the database is. Steps 2–4, 6 (without
the bundle), 9, 10 and 11 still apply; in place of 5, 7 and 8:

```sh
pg_dump -Fc -f instance.dump "$OLD"
pg_restore --no-owner --no-privileges -d "$NEW" instance.dump
triplespace migrate --database "$NEW"
```

`pg_restore` reports two errors on a server that lacks the roles (`log.record`'s two row-level
security policies name them); `triplespace migrate` then makes the roles and gives every grant
that is missing ([08](../architecture/08-tenants-and-instances.md) §6.7). If the old server went on writing
after the dump, §6.7 also says what to do about the update stream and a shared Valkey.

## If something goes wrong

| The restore says | Meaning |
|---|---|
| waiting for another run of the migrations, a restore or an `instance create`, held by … | Another `triplespace` command is making this database ready, and is named. This one goes on when that one ends. |
| the database already has the schema(s) … | It has been migrated or restored into, or an earlier restore stopped part way. Drop it and create it again. |
| the instance is not whole: a restore has not come to its end … | Said by the server and by every other command: a restore is running, or one stopped part way. If it stopped, drop the database, create it again and restore. |
| the backup's `private` is sealed: give *n* share file(s) | Too few `--share` files for the set's threshold (step 7), or none. |
| the backup's sealed … does not open | The shares are of another key set or another backup. |
| … is not finished, or does not say whether it has its sealed sections | The export did not finish. Write the backup again. |
| … is not the file the backup wrote or the bundle was written with, or does not match the records | The bundle is damaged or was copied incompletely. Run `triplespace verify` on it, and copy it again. |
| part of the bundle is missing or changed | A file of the bundle was lost or cut short. Copy it again. |
| the backup lacks records the log had lost when it was made … | The old database had lost them before the backup. Look for an earlier backup that holds them; `--accept-lost` restores this one without them (step 8). |
| … Among them is the `farm` record … `--accept-lost` does not help | What is lost includes the record that says what the instance is. Only an earlier backup that holds it can be restored. |
| warning: the newest record of the log is dated … s ahead of this database's clock … | Some machine's clock was fast. The wiki works, but until the clock has passed that time Pywikibot, and any other program that sends `basetimestamp` without `baserevid`, gets an edit conflict on a page others have edited since. Correct the clocks and wait. |
| a refusal naming a migration, or an unsupported format | The backup was written by a newer release than the restoring binary. Build that release, or a newer one, on the new installation. |
