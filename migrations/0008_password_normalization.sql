-- Keep existing Rust and imported Rails credentials byte-for-byte compatible.
ALTER TABLE users ADD COLUMN password_nfc BOOLEAN NOT NULL DEFAULT false;
