# Worth security review

This is a risk-ranked local engineering review of the Rust web application. It uses selected controls from [OWASP ASVS 5.0.0](https://owasp.org/www-project-application-security-verification-standard/) and [NIST SP 800-63B-4](https://pages.nist.gov/800-63-4/sp800-63b.html). It does not establish an ASVS level, an authentication assurance level, a certification or a production assessment.

## Highest priorities before a hosted rollout

1. **Protect the ledger and backups.** Verify HTTPS enforcement, HSTS, host allowlisting, database TLS with certificate and hostname verification, access restrictions, storage and backup encryption, restore procedures and log redaction. These depend on the host. The database role can read the ledger and preview metadata. Worth encrypts bank access tokens and the source content of new web uploads. See [backup and recovery](recovery.md).
2. **Choose a permanent sign-in address and prepare for lost devices.** Passkeys depend on the domain. Changing the domain can lock out enrolled users. Enroll a second independent credential while the first still works. Give each passkey a recognizable name. If one device is lost, sign in with your password and a different enrolled key. In Account security, remove the lost credential within five minutes, then sign back in and add a replacement. Users who lose all credentials currently have no recovery path. A recovery design needs verified identity, independent authorization, notifications, revocation and audit records. Worth does not issue recovery codes. Never remove passkeys or restore an older password-only version to work around verification.
3. **Confirm real-device support.** Test enrollment, cancellation, sign-in, backup, removal and sign-out in supported browsers on a test hostname with disposable accounts. Test Android separately before using the wrapper with an enrolled account. The web UI needs a secure context and native [WebAuthn JSON conversion](https://developer.mozilla.org/en-US/docs/Web/API/PublicKeyCredential/parseCreationOptionsFromJSON_static). The tested Android 16 emulator directs users to a browser when its WebView lacks passkey support. That browser has its own session. Physical authenticators, hosted settings and live banking still need verification.
4. **Limit abuse and detect changes.** Add trusted edge rate limits for new accounts, anonymous sessions, imports and sign-in. Verify email ownership before relying on it for notifications or recovery. Export security events to protected storage if needed and add verified out-of-band notifications for credential changes. Complete password screening and a dependency maintenance plan.

## Sign-in design and operation

Configure `WORTH_ORIGIN` with exactly one canonical origin, such as `https://worth.example.org`. Use `COOKIE_SECURE=true` and preserve the public Host at the reverse proxy. Local development allows HTTP with `localhost` and insecure cookies. Omitting the origin locally leaves enrollment disabled. A public listener or secure cookies require HTTPS, an exact origin, and a private PostgreSQL socket or verified TLS. Keep `WORTH_LOCAL_COMPOSE` unset outside the included local environment. Ensure the proxy preserves the public Host header. Hosted self-registration defaults to closed. A user with an enrolled key still needs a passkey when the setting is absent, so that user cannot sign in until the original configuration is restored.

Worth implements **password followed by WebAuthn**. A user-verified passkey can itself function as a multi-factor cryptographic authenticator. This implementation also requires the account password. A local app unlock alone cannot authorize a server session. The authenticator chooses its supported verification method, which may be a fingerprint, face scan or PIN. Worth cannot demand or infer a specific biometric method. A touch-only security key without user verification is insufficient. See [NIST guidance on authenticator types and syncable authenticators](https://pages.nist.gov/800-63-4/sp800-63b.html) and the [webauthn-rs passkey API](https://docs.rs/webauthn-rs/0.5.5/webauthn_rs/struct.Webauthn.html).

- Enrollment requires an authenticated session and the current password. Adding a backup requires a user-verified ceremony within the preceding five minutes. Removing a key requires sign-in during that window with a different key that will remain enrolled. Simply registering a new key does not satisfy removal. After a password change, sign in again before managing existing keys.
- With any enrolled credential the password step rotates into a session with no ledger access. Verification uses an exact relying-party host and origin. The library requires user verification during creation and authentication. Worth also checks the verified flag on the result.
- Challenge state is private PostgreSQL data. The library's state serialization feature is used solely for server storage. Each challenge is tied to one session, account version and purpose for at most five minutes. A finish request consumes it before verification. Cancellation rotates the session. Stored credentials contain public key material, credential IDs and usage metadata. The server receives no fingerprint, face image, PIN or private key.
- Credential changes invalidate earlier account sessions and pending sign-ins. Removing a key signs out the current browser too. The final credential cannot be removed. Password changes preserve credentials. Multiple authorized credentials provide the current backup mechanism.
- By default migrations run at startup after configuration validation. For a restricted runtime see the separate owner setup in the README. Migration 0006 records the relying-party domain after successful WebAuthn verification and 0007 adds optional labels and the identifier of the key used for sign-in. Previously enrolled keys get their domain on the next successful assertion. Migration 0003 caps existing session lifetimes and adds authentication tables. Migration 0004 adds expiry to new previews and 0005 records security activity. Plan and test the migration on a disposable copy before deployment. Avoid mixed versions that could still grant password-only sessions. Changes here have only run on disposable PostgreSQL.

## Password handling

New and changed passwords are [normalized to Unicode NFC](https://pages.nist.gov/800-63-4/sp800-63b/authenticators/)
before length checks and hashing. An accented character typed in two canonically
equivalent ways works across devices. Worth preserves spaces and case for sign-in.
Migration 0008 leaves existing credentials and Rails imports byte-exact. After a
successful password-only sign-in Worth upgrades legacy bcrypt storage to Argon2id
without changing the password. Only changing the password turns on normalization
for these accounts. If passkeys are already enabled, change the password after
signing in with both factors to upgrade a legacy hash. No password is stored
between sign-in steps.

Optionally set `WORTH_PASSWORD_BLOCKLIST` to a trusted UTF-8 file of common
passwords, one per line, up to 8 MiB. Mount it read-only outside the web root.
Use public common-password examples, never user credentials. Worth compares
whole normalized values without surrounding whitespace or case distinctions
when creating or changing passwords. It does not send password information
to a lookup service. An unreadable, oversized or empty configured file prevents
startup. Update the list from a trusted source and restart to reload. Existing
sign-in continues to work when the list changes.

## Personal account operations

- **Sign out everywhere** under Account security ends this account’s signed-in sessions and cancels pending sign-ins. It does not change credentials or sign out another account. Fully authorized requests already in progress may still finish.
- The activity feed shows the ten most recent events within 90 days. It records successful sign-ins, account creation, password and passkey changes and global sign-out. The table only stores an account ID, event category, timestamp and row ID. Cleanup runs every 15 minutes. This is user-visible history. Database administrators can modify it. It does not replace external incident logs.
- The new secure cookie is host-only and uses the `__Host-` prefix. Existing secure browsers must sign in again. Keep one version active during rollout. Check readiness with `/ready` and liveness with `/up`. Send SIGTERM for graceful HTTP shutdown. Interrupted bank jobs can be reclaimed after their 20-minute lease.
- New preview source content uses the existing encryption key with the owner and batch ID bound to each ciphertext. Filenames, choices, receipts and committed financial records remain readable by the database role. Legacy drafts remain in their prior format. Imported source content is cleared on confirmation. A user can discard an unfinished timed preview earlier. An older binary cannot read new encrypted previews. Allow active reviews to finish or expire before rolling back. Backups may retain older state.
- Connection refreshes serialize final writes by account. A successful job commits the new cursor, ledger and removal of the queue entry together. A retry replaces the worker's claim. Test with a disposable PostgreSQL database and `cargo test --locked --lib plaid::tests::refresh_attempts_are_atomic_and_exclusive -- --ignored --exact` with `WORTH_TEST_ADMIN_URL` set.

## Control coverage and residual risks

| Risk and benchmark | Local evidence | Residual work |
| --- | --- | --- |
| High · ASVS V6, NIST §§3–4, authentication | Passwords created or changed now require 15–256 Unicode characters. RustCrypto Argon2id uses 19 MiB, two iterations and one lane, with a random salt. Legacy bcrypt still verifies up to 72 bytes. Hash work is limited to two concurrent jobs. The database counts attempts by normalized account and by session, with 10 and 20 attempts respectively per ten-minute window. | The built-in common-password list is small. Supply and update the local blocklist below. Older credentials on accounts with passkeys require a password change to upgrade. Account throttling can delay legitimate users. Fresh sessions and varying account names need upstream controls. Password-only accounts remain possible. See the [OWASP password storage recommendations](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html). |
| High · ASVS V7, NIST §§2.2 and 5, sessions | Random server-side sessions, hashed cookie lookup, rotation on sign-in, credential changes and sign-out, one hour idle and 24 hours maximum. Cookies are HttpOnly, SameSite=Lax, Secure when configured. CSRF tokens are compared in constant time and supplied origins must match. Account pages and exports use no-store. Turbo snapshots are disabled. | Verify cookie flags and proxy behavior end to end, browser history after logout, and multi-tab race behavior. Review reauthentication for bulk exports. |
| High · ASVS V8, authorization | Reads and writes use the signed-in user. Shared system categories are readable. Asset valuations are joined to owned assets. Tests exercise a second user's access to records, previews, commits, exports, account preferences, assets, recurring items and bank jobs. Shared institution metadata comes from [Plaid's authenticated accounts response](https://plaid.com/docs/api/accounts/). | Expand the negative test matrix to every route, including concurrency and provider-side account changes. Use the [restricted runtime grants](../ops/runtime.sql) and separate migration owner described in the README. The web process can still access data across users. Verify deployed grants. |
| High · ASVS V5 and V14, private files | Multipart requests are limited to 26 MiB, XLSX files to 25 MiB and UTF-8 CSV to 5 MiB. ZIP entries, expanded sizes, XML nodes, decoded strings, cells, rows, columns and form depth are bounded. One workbook parses at a time per process. Formulas use saved values. CSV text resembling formulas is prefixed while signed amounts stay numeric. | Test memory and latency on the deployment size. CSV exports are sensitive local files. Verify retention and access to downloads. |
| High · ASVS V11–V14, storage and operations | Bank tokens and new upload sources use AES-GCM and distinct associated data. Encryption key comes from configuration. New unfinished previews expire after 24 hours. Cleanup runs every 15 minutes while the server is running. Commit replaces the stored source with a marker. | Review legacy drafts separately. Imported receipts, mappings, derived records and backups can retain private information. Verify key rotation, separately protected recovery keys, tested encrypted backups and the retention policy. |
| Medium · ASVS V3, V13, V16, browser and logs | Framing and object embedding are blocked. Form submissions are limited to the same origin. Request URI tracing was removed. Passwords are excluded from failed form restoration. Release container runs as an unprivileged user. | The script policy permits this origin and Plaid’s CDN. Verify live Plaid Link on the hosted origin. Keep debug logging off. Redact query strings, request bodies, session cookies, provider tokens and credentials at proxies and collectors. Verify deployment secrets and scan the actual container image. |

## Bank updates

The worker collects a complete update before applying changes and advancing the cursor together. If the provider [reports a mutation during pagination](https://plaid.com/docs/errors/transactions/), it discards the partial update and retries from the saved cursor once. Missing page metadata, invalid amounts, incomplete identifiers and cross-connection ID conflicts fail the update. Offline tests cover page retries and pending-to-posted transitions with user splits. Verify actual Link, consent changes and sync behavior in Plaid Sandbox before enabling a live connection.

## Dependencies and verification

RustSec initially reported 11 findings in the lockfile. Updating ZIP to 9.7.3 and serde_json to 1.0.157 cleared nine. The second scan still exits nonzero for [libsqlite3-sys](https://rustsec.org/advisories/RUSTSEC-2026-0459) and [rsa](https://rustsec.org/advisories/RUSTSEC-2023-0071) in optional SQLx drivers. Neither appeared in the local normal/build dependency tree, which uses PostgreSQL. Recheck target-specific builds and the lockfile when upgrading SQLx or enabling features. The audit also warned about [Chrono maintenance](https://rustsec.org/advisories/RUSTSEC-2026-0543). No advisory was suppressed.

Run `bin/audit-dependencies` with cargo-audit 0.23.0 on the intended build system. It lists every finding and fails on vulnerabilities in the normal or build dependency tree for that system. The separate weekly Linux workflow uses the same command. The stricter `bin/audit-dependencies --lockfile` includes optional packages in the failure criteria. Both findings above were still present in the local audit at RustSec revision `5b2b7853b76ff541d8c5af72de0f8b919abed179`. This scan does not cover the OS image, Gradle dependencies or JavaScript.

Use `cargo audit` and `cargo tree --locked --edges normal,build` to repeat those checks. Run `cargo test --locked --lib` and `cargo test --locked --test domain` for database-free tests. The workflow suite requires a disposable PostgreSQL admin URL through `WORTH_TEST_ADMIN_URL`. It creates and drops its own randomly named database. The WebAuthn test uses the library's software authenticator in a test-only dependency to simulate user verification. This exercises the server protocol and database state transitions. For a browser recovery rehearsal, use a fresh disposable server with open registration and an HTTP localhost origin. Set `WORTH_QA_ORIGIN` to that exact URL and run `node tests/backup-passkey.cjs` with Playwright and Chrome available. It creates an account with virtual authenticators and leaves it in the disposable database. Hardware, biometric accuracy, native app unlock and hosted configuration remain unverified.

## Rehearse a workbook import and export

Run the local disposable test server with open registration and
`WORTH_PASSWORD_BLOCKLIST=tests/fixtures/blocked-example.txt` from the
repository root. This single synthetic entry is for testing only. With
Playwright and Chrome available, run
`WORTH_QA_ORIGIN=http://localhost:3001 node tests/browser-import.cjs`
using the test port. It checks password screening, Unicode sign-in, Excel
import and replay, preservation of daily balances and a real CSV download.
It leaves the synthetic user and records in the disposable database.

## Rehearse two active sessions

On an empty disposable **local test database**, start the release build on
loopback with open registration. With Ruby 3, CSV and BigDecimal available, run
`WORTH_QA_ORIGIN=http://localhost:3001 ruby tests/local-load.rb --disposable`
using the actual test port. Two sessions share one synthetic account, post
signed amounts with four decimal places, read the ledger and dashboard, and
compare both exports against every expected entry. The script leaves the
account and an encrypted CSV preview for a [restore drill](recovery.md).
It reports local latency including reads and exports, excluding sign-in.
Size and latency on a hosted database with years of history need separate
testing. Never point this or the browser test at a personal server.
