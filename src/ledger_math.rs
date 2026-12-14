//! Pure ledger rules. `bin/verify` translates this file directly to Lean.
//! All arithmetic uses signed integers in a common unit. Splits and budgets
//! use ten-thousandths. Signing a balance preserves its original scale.

pub fn valid_split(parent: i128, parts: &[i128]) -> bool {
    if parts.len() < 2 {
        return false;
    }
    let mut total = 0;
    let mut i = 0;
    while i < parts.len() {
        total += parts[i];
        i += 1;
    }
    total == parent
}

pub fn signed_balance(balance: i128, liability: bool) -> i128 {
    if liability { -balance } else { balance }
}

pub fn budget(
    monthly: i128,
    elapsed: i128,
    rollover: bool,
    prior: i128,
    spent: i128,
) -> (i128, i128) {
    let available = if elapsed < 0 {
        0
    } else if rollover {
        monthly * (elapsed + 1) - prior
    } else {
        monthly
    };
    (available, available - spent)
}

pub fn should_import(
    existing: bool,
    conflict: bool,
    duplicate: bool,
    include_duplicates: bool,
) -> bool {
    !existing && !conflict && (!duplicate || include_duplicates)
}
