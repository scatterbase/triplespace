# 0107. Settings and log events checked against the running code

- **Status:** Accepted with proposed amendment (A2)
- **Date:** 2026-11-09
- **Updated:** 2027-01-01 (A3)
- **Author:** James Hare / Claude Opus
- **Uses:** [0099](0099-status-from-the-code.md)

## Context

[0105](0105-catalogues-checked-against-the-running-code.md) made a catalogue the code acts on checkable against the running code, and applied it to permissions: the server, asked to, reported every permission it checked, and CI compared the names with `permissions.toml` and `groups.toml`, strictly from its A1. Its Q2 left settings and log events, which have the same failure: `Snapshot::resolve` answers `None` for a key `settings.toml` does not register, so a misspelt key silently falls back to whatever the caller does without a value, and a log event the activity projection writes under a type or action `log-events.toml` does not list is served by `list=logevents` and never documented.

Two things had changed shape by then. The CLI projects records as well as the server (`adopt`, `sync` and `instance create` write log events before any server starts in a test run), and a flag per catalogue would have multiplied flags, files and report scripts by three.

### Direction

James's direction, from the design discussion of 2026-11-09:

- Settings and log events **"the same way"** as permissions (0105 Q2), in one ADR.
- **One probe** for every catalogue: one flag and one file, replacing `--probe-permissions`.
- **The CLI honours the probe too.**
- **Strict at once if the local runs report nothing unlisted**, as permissions became in 0105 A1.

## Decision

### 1. One probe for the catalogues the code acts on (amends 0105 §1, §2; extends 0033 §15)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2; [22](../architecture/22-crates-and-stack.md) §4.9; [24](../architecture/24-documentation.md) §11.*

### 2. Reads of a setting by key are observed (extends 0085 §1)

*Current text: [23](../architecture/23-configuration-and-registry.md) §3.1.*

### 3. The log events written are observed (extends 0011 §6.1)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §2.3.*

### 4. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **A misspelt setting key or an undocumented log event fails CI**, in the client-compatibility and end-to-end jobs, as an unlisted permission already did.
- **A setting the settings pages list is not thereby observed.** `resolve_all` walks the registry rather than asking for keys, so only reads by key count, and "not observed" keeps its meaning.
- **Log events the CLI's projections write are observed** along with the server's, since both binaries take the probe.
- **Its first run found a bug.** The attack battery and the end-to-end suite both read `search.farm_wide` as a setting: Special:Version's feature list resolved every key of `version.toml` through the settings registry, but `search.farm_wide` is a tenancy switch ([0028](0028-tenancy-policy.md) §9), so it always read as its default. The version endpoint now reads a key the settings registry does not know from the instance's `tenancy:` record, and the run is clean.
- **The report is one script** for the three catalogues, and a fourth would be one more kind of line and one more file to compare with.

## Open questions

- **Q1. Routes and modules.** *Settled by [0108](0108-routes-modules-and-tenancy-switches-checked-against-the-running-code.md) §1.*
- **Q2. Tenancy switches.** *Settled by [0108](0108-routes-modules-and-tenancy-switches-checked-against-the-running-code.md) §2.*

## References

- [0105](0105-catalogues-checked-against-the-running-code.md) §1–2, A1, Q2; [0099](0099-status-from-the-code.md) §2

## Amendment log

### A1. The probe reports tenancy switches, routes and modules too

- **Date:** 2026-11-09
- **Source:** 0108 §1, §2
- **Change:** amends §1
- **Summary:** The probe gains three kinds of line: `tenancy` for a tenancy switch read, and, from the server, `module` and `route` for an Action API module or a REST route served. Settles Q1 and Q2. Chapter text: 22 §4.9; 24 §11.

Replaced text: 22 §4.9; 24 §11.

### A2. The not-observed set is held to a baseline

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, asking for a ratchet on the probe report after an audit found catalogue entries no CI run exercised. The baseline file, the job that reads both probe files, and failing on a baseline entry that is observed, Claude, while building it, 2026-12-06; confirmed by James, 2026-12-06
- **Change:** extends §1
- **Summary:** "Not observed" was only reported, so a new route or module no client check, permission probe or end-to-end test reached went unnoticed. `tools/probe_baseline.txt` lists every catalogue entry neither probed job exercises; CI's *Catalogues exercised* job reads both jobs' probe files with `tools/probe_report.py --ratchet` and fails on a listed entry that is neither observed nor in the baseline, and on a baseline entry that is observed or no longer listed. `--write-baseline` rewrites the file. Chapter text: 22 §4.9; 24 §11.

### A3. An entry added to the baseline gives its reason

- **Date:** 2027-01-01
- **Source:** Direct: James, 2027-01-01, chose that CI fails on an entry added to the baseline with no reason (SCA-683). How, Claude, while building it, 2027-01-01; confirmed by James, 2027-01-01: holding the audit's list (0056 A36) to the same rule; the rest unconfirmed: the form of the reason, the comparison with the branch the change goes into, and leaving the entries already there without one
- **Change:** extends A2
- **Summary:** A2 left a new baseline entry to a reviewer's eye, and the file said nothing of why an entry is there. An entry may now carry a reason (`{kind} {name}  # reason`), and `tools/known_list.py`, in CI's *Catalogues exercised* job, fails on one the base branch's file has not and that gives none. `--write-baseline` keeps the reasons. The 516 entries already there stay as they are. Chapter text: 22 §4.9; 24 §11.

Replaced text: 22 §4.9; 24 §11.
