-- Distinguish registration from a proven sign-in with the key being kept.
ALTER TABLE web_sessions ADD COLUMN sign_in_passkey_id BIGINT REFERENCES passkeys(id) ON DELETE SET NULL;
CREATE INDEX web_sessions_passkey ON web_sessions(sign_in_passkey_id) WHERE sign_in_passkey_id IS NOT NULL;
ALTER TABLE passkeys ADD COLUMN label TEXT CHECK (length(label) BETWEEN 1 AND 64);
