# Worth ledger proofs

From the repository root, run `bin/verify`. It needs Ruby, Git, curl, tar with
zstd support, and rustup on Apple Silicon macOS or x86-64/ARM64 Linux.
The first run downloads several gigabytes into the ignored
`tmp/verification/` directory. Subsequent runs reuse the tools and libraries.
Removing that directory clears the cache. Cargo builds and the running app
have no dependency on these tools.

[Charon and Aeneas](https://github.com/AeneasVerif/aeneas) translate
[`src/ledger_math.rs`](../src/ledger_math.rs) into a fresh Lean module on every
run. [Proofs.lean](Proofs.lean) imports that module directly. A change to the
Rust must still satisfy the theorems. The checker treats proof warnings as
errors and audits the theorems' dependencies for unexpected axioms.

| Rule | Guarantee | What the caller supplies |
| --- | --- | --- |
| `split_conservation` | The loop terminates without overflow. It accepts exactly when there are at least two parts and their mathematical sum equals the parent. | Up to 10^18 signed amounts with magnitude below 10^19 ten-thousandths, covering the ledger's `NUMERIC(19,4)` column. |
| `transfer_neutral` | The two signed contributions to net worth sum to the same value before and after a fee-free transfer. Assets and liabilities can appear on either side. | Two included accounts, one currency and unit, both balance updates reflected, and balances other than the minimum i128. Decimal mantissas fit this bound. |
| `budget_exact` | Before the start date the allocation is zero. Otherwise it is one monthly amount, or all allocations to date less prior spending with rollover. Remaining plus spent equals available, even when negative. | In ten-thousandths, a nonnegative monthly allocation below 10^21 and nonnegative prior and current spending totals each at most 10^37. The month offset is below 10^7. |
| `import_policy`, `replay_skipped`, `no_repeat_ids`, `unchanged_replay_empty` | Existing and conflicting rows are skipped even when duplicates are selected. A later batch accepts no previously committed ID. An identical replay with the same decisions accepts nothing. | IDs scoped to the same user and source. A successful commit makes accepted IDs visible to the next preview. Different options can pick up previously skipped rows. |

The proofs cover the translated functions and the stated mathematical models.
Rust tests cover decimal conversion, CSV/Tiller identity generation, account
selection, and persistence. PostgreSQL's unique index on user, source and source
transaction ID enforces uniqueness during concurrent imports. Lean does not
verify SQL, parsing, the bank's snapshots, or display rounding.

The [checker](../bin/verify) pins Lean, a matching Aeneas/Charon release, and
the Rust nightly used for extraction. It verifies both release archives by
SHA-256 and uses the backend's locked Lake dependencies. Worth still builds
with the repository's stable Rust toolchain. When upgrading, update the pins
and hashes together, clear the tool cache, and rerun the proofs and Rust tests.
