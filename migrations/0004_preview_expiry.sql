-- Limit new uploads. Existing previews and copied Rails data have no automatic deletion date.
ALTER TABLE import_batches ADD COLUMN preview_expires_at TIMESTAMPTZ;
ALTER TABLE import_batches ALTER COLUMN preview_expires_at SET DEFAULT now()+interval '24 hours';
CREATE INDEX import_preview_expiry ON import_batches(preview_expires_at) WHERE imported_at IS NULL;
