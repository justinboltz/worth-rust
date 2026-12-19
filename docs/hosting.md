# Hosting Worth on Render and Neon

[render.yaml](../render.yaml) records the intended settings. When replacing an
existing service, change its source and runtime in place to preserve the HTTPS
origin. Applying a new Blueprint could create a second service. Record the
current version, source, configuration and recovery procedure privately first.
Check for existing users and data before switching applications. A new Rust
database starts empty and does not read Rails sessions, users or ledgers.

## Prepare the database

1. Use a separate `worth_rust_*` database. Keep its PostgreSQL owner credentials
   outside the web service. Set the direct connection URL to use
   `sslmode=verify-full`. Preserve the DNS hostname for certificate checks.
2. Set an exact HTTPS `WORTH_ORIGIN`, `COOKIE_SECURE=true` and a stable
   `WORTH_ENCRYPTION_KEY` generated with `openssl rand -base64 32`. Protect a
   backup of that key separately. Keep bank credentials unset during testing.
3. From the matching release directory, run `./target/release/worth migrate`
   as the owner. Create a restricted login and apply [the grants](../ops/runtime.sql)
   with `psql -X -v runtime=LOGIN -f ops/runtime.sql` as the owner. Verify
   `./target/release/worth check` with the restricted connection.
4. Store only the restricted `DATABASE_URL` and the encryption key as Render
   secrets. Keep `WORTH_AUTO_MIGRATE=false`. Leave `BIND_ADDRESS` unset so
   the server uses Render's `PORT`. Remove unrelated application secrets.

## Invite testers

Keep `WORTH_ALLOW_SIGNUP=false`. With Ruby 3, run `bin/invite` privately and
provide one email per line on standard input, then end input with Ctrl-D.
The output contains private codes and a separate `WORTH_SIGNUP_INVITES` object.
Set the environment variable to the JSON object containing only digests and
Unix expiry times. Keep the codes out of logs, tickets and URLs. Send each
tester only their own code. Codes expire in 72 hours.

On the sign-up page the tester enters their email, code and a new password.
Each email creates a separate ledger. The unique email constraint prevents a
second registration. A code cannot sign in to or reset an existing account.
Unset the variable and restart to revoke pending invitations. Remove any
applicable digest before deleting a test account to prevent reuse.

## Check the switch

Use the tested commit, manually deploy, and run `bin/ops health` with the
canonical `WORTH_ORIGIN`. Both `/up` and `/ready` must pass. Verify a fresh
sign-in, synthetic ledger entry, export, sign-out and session isolation before
inviting testers. Verify each native build against the same HTTPS hostname.
Use the system browser for WebAuthn. Follow the [recovery guide](recovery.md)
for encrypted backups and restore checks before using real records.

If the switch fails, stop new writes and restore the previous source, runtime,
and its original settings together. Preserve both databases. Review any new
Rust records separately since they will be unavailable in the previous app.
