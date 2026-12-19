-- Only a completed, user-verified ceremony sets this timestamp.
ALTER TABLE web_sessions ADD COLUMN verified_at TIMESTAMPTZ;
ALTER TABLE web_sessions ADD COLUMN last_seen_at TIMESTAMPTZ NOT NULL DEFAULT now();
ALTER TABLE web_sessions ALTER COLUMN expires_at SET DEFAULT now() + interval '24 hours';

-- Bound sessions created by earlier versions as well.
UPDATE web_sessions SET expires_at=now()+interval '24 hours' WHERE expires_at>now()+interval '24 hours';

CREATE TABLE passkey_users (
    user_id BIGINT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    handle UUID NOT NULL UNIQUE DEFAULT gen_random_uuid()
);
CREATE TABLE passkeys (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES passkey_users(user_id) ON DELETE CASCADE,
    credential_id BYTEA NOT NULL UNIQUE,
    credential JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ
);
CREATE INDEX passkeys_owner ON passkeys(user_id);

-- Server-only state. One outstanding ceremony per session, invalidated by rotation.
CREATE TABLE passkey_challenges (
    session_hash TEXT PRIMARY KEY REFERENCES web_sessions(token_hash) ON DELETE CASCADE,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    user_session_token TEXT NOT NULL,
    purpose TEXT NOT NULL CHECK (purpose IN ('login', 'register')),
    state JSONB NOT NULL,
    options JSONB NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL DEFAULT now() + interval '5 minutes'
);
CREATE INDEX passkey_challenges_expiry ON passkey_challenges(expires_at);
CREATE TABLE auth_attempts (
    bucket TEXT PRIMARY KEY,
    attempts INTEGER NOT NULL,
    reset_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX auth_attempts_expiry ON auth_attempts(reset_at);
