# Hosting Worth on Render

The deployment target is the existing Worth web service at
`https://worth-justinboltz.onrender.com`. Changing its repository and native runtime
keeps the existing service and URL. `render.yaml` is the intended Rust configuration,
not a record that the cutover has happened.

## Runtime settings

Use the Rust runtime, Ohio region, and existing Free plan. Build with
`cargo build --locked --release --bins` and start `./target/release/worth`.
Keep automatic deployment off during the migration. The application binds to
Render's `PORT` on `0.0.0.0`; leave `BIND_ADDRESS` unset on Render.

Set `COOKIE_SECURE=true` and pin `RUSTUP_TOOLCHAIN=1.88.0`. Store these secrets only
in the hosting environment:

- `DATABASE_URL`: a dedicated `worth_rust_*` PostgreSQL database, with TLS enabled.
- `WORTH_ENCRYPTION_KEY`: a base64-encoded, random 32-byte key. Keep the same key
  after creating or importing encrypted bank tokens.
- Optional Plaid configuration, only if the hosted app is intended to link banks.

The existing Rails Neon database must remain intact. A different database in the
same personal Neon project is suitable if its current limits permit it. Do not
point Rust at the Rails database or copy the local personal database by default.

`/up` checks database connectivity, responds with 503 on failure, and includes
`X-Worth-Runtime: rust`. The server drains HTTP requests on SIGTERM or Ctrl+C.
The process-level test starts a real server against a disposable database, checks
the hosting port, secure cookies and static assets, then verifies a clean SIGTERM exit.
Render's Free service can sleep when idle, so initial loading may be slow. It is
not an always-on service and unattended bank refreshes are not guaranteed.

## Replacement procedure

1. Record the live Rails commit, repository, branch, runtime, build/start commands,
   health-check path, environment variables and current database identity in a
   private operations record. Export or snapshot the hosted database and verify
   that the backup is readable. Do not commit credentials or database exports.
2. Inspect current hosted record counts. Preserve hosted accounts and records if
   present. If the hosted database is empty, initialize an empty Rust database.
3. For a populated source, use the Rails exporter with the hosted source settings
   and pipe it into the Rust importer targeting the new database. Read the source
   in a read-only transaction; never apply Rust migrations to it. The importer
   checks monthly totals, preserves IDs/password hashes and re-encrypts bank tokens.
   Run the independent cash-flow/net-worth comparison too. Coordinate a write-free
   cutover window so changes cannot be lost after the snapshot.
4. Validate the new configuration with synthetic data before cutover. Then update
   the existing Render service's source, runtime and environment together. Keep
   the existing plan and public URL. The previous Rails deployment remains active
   until the new deployment passes its health check.
5. Verify HTTPS sign-in, secure session cookies, static assets, account isolation,
   persistence across a restart, and the Rust readiness header. Review application
   logs without exposing credentials. Test bank linking separately if configured.
6. Rebuild the Android app with the existing HTTPS origin and verify the embedded
   URL. The app name remains Worth; the Rust debug package stays separate from the
   Rails debug package.

## Rollback

Save the Rails source/runtime/environment settings before switching. If the Rust
launch fails verification, restore those settings and select the previous successful
Rails build. Restore the original Rails `DATABASE_URL` and encryption configuration;
Render rollback behavior for environment settings must be verified at action time.
Do not assume a code rollback alone restores every setting. Retain the Rust database
for diagnosis rather than deleting it.

If users have already written new records in Rust, stop further writes and reconcile
those records before reverting to the older Rails data snapshot. The databases are
independent, so a post-cutover rollback is not automatic data synchronization.

## Android APK

After the Rust cutover is verified:

```sh
bin/android build -PworthBaseUrl=https://worth-justinboltz.onrender.com
```

This hosted build needs internet access but no Mac or USB forwarding. The APK contains
the public server address, not database credentials, bank tokens or financial data.
A hosted debug APK is still a development distribution, not a Play Store release.

References:
- [Changing Render runtimes](https://render.com/docs/native-runtimes#changing-a-services-runtime)
- [Changing the backing repository](https://render.com/changelog/change-your-services-backing-repo-or-image-in-the-render-dashboard)
- [Deployment and shutdown](https://render.com/docs/deploys)
- [Rollback behavior](https://render.com/docs/rollbacks)
