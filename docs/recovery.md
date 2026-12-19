# Back up and recover Worth

A backup contains private ledger data, passwords in hashed form, passkey public
credentials, security history, unfinished previews and encrypted bank tokens.
It excludes session rows, open WebAuthn challenges and temporary attempt counters.
Keep the original Worth encryption key in a separate secret store. A database
restore alone cannot recover bank tokens without that key.

## Create an encrypted archive

Use a trusted host with Ruby 3, GnuPG 2.4 or later and a PostgreSQL client at
least as new as the server. Use a dedicated read-only backup identity with
access to all Worth tables and sequences. Provision its password through a
protected PostgreSQL password file. The commands use libpq environment settings
and do not load Worth's `.env`. Use a private Unix socket or a single hostname
with verified TLS. Confirm the source and account before running a dump.

Use an independently managed recovery key. Verify its fingerprint out of band,
export only that recipient's public certificate and protect the file from
replacement. Keep the private key offline with a separate recovery copy.
The archive has to be written to a new name on a filesystem supporting hard links.

```sh
export PGDATABASE=worth_rust_private PGUSER=worth_backup
export PGHOST=db.example.org PGSSLMODE=verify-full
export PGSSLROOTCERT=/secure/postgresql-ca.pem
bin/backup /secure/recipient.asc "/protected/worth-$(date -u +%Y%m%dT%H%M%SZ).dump.gpg"
```

The [PostgreSQL dump](https://www.postgresql.org/docs/current/app-pgdump.html)
flows directly into [GnuPG](https://www.gnupg.org/documentation/manuals/gnupg/Operational-GPG-Commands.html).
Both processes must succeed before the encrypted file is published. The tool
does not create a plaintext dump. Redact and restrict access to scheduler logs.
Copy successful archives to independent storage with protected versions and
authenticated provenance. Anyone holding the public key can encrypt a file.
Verify provenance before opening an archive.

## Rehearse recovery

Use a trusted isolated recovery host, encrypted temporary storage and a
non-root account. Make the correct private key available to the local GPG
agent. Install matching PostgreSQL server and client binaries on PATH.
Allow space for a full second database. Use only trusted backups because
[restoring a database can run SQL from the source](https://www.postgresql.org/docs/current/app-pgrestore.html).

```sh
bin/restore-drill /protected/verified.dump.gpg
```

The drill creates a new temporary PostgreSQL cluster, with TCP disabled,
ignores inherited database connections and restores in a single transaction.
It checks for invalid migrations, transactions without owners and leftover
session or challenge data. Compare the reported counts with the expected
snapshot. It stops the cluster and removes its files. Check the host for
leftovers if a hard shutdown interrupts the drill. It does not start the bank
worker, overwrite an existing database or test a live provider.

## Before returning a restored copy to service

1. Keep writes and workers stopped. Preserve the original data and current
   credential state. Restore a trusted archive to a new, isolated database.
2. Reconcile changes since the backup. A restored old password, revoked passkey
   or old bank credential could otherwise regain access. Keep the copy offline
   until credential state, queued jobs and private drafts have been reviewed.
3. Check migrations, owner access, passkeys on the original sign-in domain,
   latest ledger entries, balances, split totals and bank-token decryption.
   Preserve the prior instance for rollback without running two writers.
4. Reopen to the owner only after checks pass. Monitor readiness, sign-in and
   bank refresh. Keep a record of the last successful restore, elapsed time and
   how much data would have been lost.

For personal use, start with nightly encrypted copies, an alert after a missed
run and a monthly restore drill. Shorten the interval or add managed
point-in-time recovery if losing a day of changes is unacceptable. No hosted
scheduler, retention policy or key is provisioned by these scripts.
