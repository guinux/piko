# Security Policy

## Reporting a vulnerability

Report a security issue privately through
[GitHub Security Advisories](https://github.com/guinux/piko/security/advisories/new)
(the repository's Security tab, "Report a vulnerability"). Do not open a public issue for a
suspected vulnerability.

Include what you found, the affected version or commit, and the steps to reproduce it. Reports
are read and triaged as they arrive; there is no fixed response time.

## Scope

piko runs as root during a transaction, extracts archives onto the target root, and verifies the
OpenPGP signatures of packages and repository databases. A finding in these crates has the
highest priority:

- `piko-txn`: extraction, root confinement, file conflicts, scriptlets and hooks;
- `piko-sig` and `piko-sig-write`: signature verification and the keyring;
- `piko-db-write`: the local database writer and its lock;
- `piko-net`: downloads, and the confined helper that makes them;
- `piko-daemon`: the root service, its polkit checks and the callers it accepts.

A finding in `piko-db`, the database readers and the planner, is in scope too, above all one that
reads attacker-controlled data (a crafted database, archive or metadata file) without a bound.
