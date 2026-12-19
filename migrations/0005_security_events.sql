-- This intentionally stores no request data, tokens, email addresses or ledger details.
CREATE TABLE security_events (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    occurred_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    kind TEXT NOT NULL CHECK (kind IN ('account_created','signed_in','passkey_sign_in',
        'passkey_added','passkey_removed','password_changed','signed_out_everywhere'))
);
CREATE INDEX security_events_owner ON security_events(user_id, id DESC);
CREATE INDEX security_events_expiry ON security_events(occurred_at);
CREATE INDEX web_sessions_owner ON web_sessions(user_id) WHERE user_id IS NOT NULL;
