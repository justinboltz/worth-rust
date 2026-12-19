-- Run as the migration owner with psql -v backup=... on the dedicated Worth DB.
-- Use a separate fresh login. Reapply after migrations that add tables or sequences.
\set ON_ERROR_STOP 1
BEGIN;
GRANT USAGE ON SCHEMA public TO :"backup";
GRANT SELECT ON ALL TABLES IN SCHEMA public TO :"backup";
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO :"backup";
COMMIT;
