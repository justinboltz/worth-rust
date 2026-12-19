# Back up and recover Worth

A backup contains private ledger data, passwords in hashed form, passkey public
credentials, security history, unfinished previews and encrypted bank tokens.
It excludes session rows, open WebAuthn challenges and temporary attempt counters.
Keep the original Worth encryption key in a separate secret store. A database
restore alone cannot recover bank tokens without that key.

## Create an encrypted archive

Use a trusted host with Ruby 3, GnuPG 2.4 or later and a PostgreSQL client at
least as new as the server. Use a dedicated read-only backup identity with
access to all Worth tables and sequences. In a dedicated Worth database the owner
can use [ops/backup.sql](../ops/backup.sql) with a fresh login and
`psql -X -v backup=worth_backup -f ops/backup.sql`. Reapply after schema additions.
Provision the password through a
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

## Scheduled backups and monitoring

Run these as separate jobs on trusted hosts. They exit nonzero on failure.
A starting schedule for one household follows. Use an external scheduler
that detects failures, timeouts and missed executions, including a stopped
backup host. Test delivery to the owner. Store credentials outside the job
definitions. No scheduler or alert destination is activated by the repository.

| Command | Suggested interval | Required settings |
| --- | --- | --- |
| `bin/ops backup` | Nightly | The libpq settings above, `WORTH_BACKUP_PUBLIC_KEY` and `WORTH_BACKUP_DIR` |
| `bin/ops freshness` | Hourly | Only `WORTH_BACKUP_DIR` |
| `bin/ops health` | Every five minutes from outside the host | Only `WORTH_ORIGIN` |

Use absolute paths and a dedicated directory owned by the backup user with
mode 0700. The backup job takes an exclusive lock on that directory. It writes
a UTC timestamped archive without replacing or pruning earlier copies. Monitor
free space and arrange retention and independent copies separately. Freshness
checks the newest scheduled archive's name, timestamp, ownership, size and
permissions. It fails after 26 hours. It cannot verify decryptability,
off-host copies or provenance. Keep performing restore drills.

Health checks require a bare HTTPS origin (HTTP is allowed on loopback for
tests). They check the exact liveness and database readiness responses,
no-store headers and a positive HTTPS Strict-Transport-Security max age.
The probe rejects redirects and does not send any credentials. Configure
the scheduler to bound job duration and alert if a check stops reporting.
Run `ruby tests/operations.rb` to exercise failure cases locally.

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
It checks migration success, record ownership, split totals for splits
without a pending review, and the absence of session, challenge and throttle
data. Compare the reported counts with the expected
snapshot. It stops the cluster and removes its files. Check the host for
leftovers if a hard shutdown interrupts the drill. It does not start the bank
worker, overwrite an existing database or test a live provider.

### Check the restored database with the release binary

Build the corresponding trusted release with `cargo build --release --locked --bin worth`.
Provide the original `WORTH_ORIGIN` and `WORTH_ENCRYPTION_KEY` through the
recovery host's secret manager. Then run the following in the project checkout.

```sh
bin/restore-drill --check /protected/verified.dump.gpg
```

The extra step runs `worth check` against the restored cluster with a separate
environment before cleanup. It checks schema checksums, recorded passkey
domains and whether saved bank credentials and active encrypted previews can
be opened. With no such encrypted records, the command cannot establish that
the key matches. Unknown legacy passkey domains need a real sign-in check.
Only use the application key on a trusted isolated recovery host.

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
