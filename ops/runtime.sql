-- Apply as the migration owner in a dedicated Worth database with psql -v runtime=...
-- Use a fresh, unprivileged runtime login. This grants no database or schema ownership.
\set ON_ERROR_STOP 1
BEGIN;
SET LOCAL search_path = pg_catalog, public;
GRANT USAGE ON SCHEMA public TO :"runtime";
GRANT SELECT ON public._sqlx_migrations TO :"runtime";
GRANT SELECT, INSERT, UPDATE ON public.users, public.institutions, public.passkey_users TO :"runtime";
GRANT SELECT, INSERT, DELETE ON public.security_events TO :"runtime";
GRANT SELECT, INSERT, UPDATE, DELETE ON
    public.web_sessions, public.passkeys, public.passkey_challenges, public.auth_attempts,
    public.accounts, public.asset_valuations, public.balance_snapshots, public.budgets,
    public.categories, public.category_expense_types, public.import_batches, public.import_profiles,
    public.manual_assets, public.plaid_items, public.recurring_dismissals, public.recurring_items,
    public.transaction_rules, public.transactions, public.sync_jobs TO :"runtime";
GRANT USAGE ON SEQUENCE
    public.users_id_seq, public.institutions_id_seq, public.passkeys_id_seq, public.security_events_id_seq,
    public.accounts_id_seq, public.asset_valuations_id_seq, public.balance_snapshots_id_seq, public.budgets_id_seq,
    public.categories_id_seq, public.category_expense_types_id_seq, public.import_batches_id_seq, public.import_profiles_id_seq,
    public.manual_assets_id_seq, public.plaid_items_id_seq, public.recurring_dismissals_id_seq, public.recurring_items_id_seq,
    public.transaction_rules_id_seq, public.transactions_id_seq, public.sync_jobs_id_seq TO :"runtime";
COMMIT;
