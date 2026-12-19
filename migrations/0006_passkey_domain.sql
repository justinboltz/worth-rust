-- Existing passkeys remain usable. Record their actual relying party after
-- the next verified assertion, never by guessing from deployment settings.
ALTER TABLE passkey_users ADD COLUMN rp_id TEXT;
