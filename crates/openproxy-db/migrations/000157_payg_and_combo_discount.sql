-- Hybrid PAYG + Subscriptions and Combo Official List Price Discount.
--
-- 1. `combos.pricing_discount_pct`: percentage discount in [0.0, 100.0) applied
--    to a combo's official list price (flat trio or resolved pricing_schedule
--    band) to compute the effective billed rate. 0.0 means no discount.
-- 2. `api_keys.payg_overflow_enabled`: per-key opt-in flag (default 0) allowing
--    a subscription-tier key to fall back to its PAYG credit balance when a
--    plan quota window (5h / weekly / monthly) is exhausted.
-- 3. `usage.billing_source`: immutable audit tag recording how a billable usage
--    row was funded ('plan', 'payg', or 'payg_overflow'; NULL for legacy/free).
--
-- Note on non-expiring PAYG credits: `credit_orders.ttl_days` is INTEGER NOT NULL
-- with no positive CHECK constraint; `ttl_days = 0` denotes a non-expiring PAYG
-- top-up whose `credit_transactions.expires_at` is NULL (consumed last by FEFO
-- ordering `(expires_at IS NULL), expires_at ASC, id ASC`).

ALTER TABLE combos
    ADD COLUMN pricing_discount_pct REAL NOT NULL DEFAULT 0.0
    CHECK (pricing_discount_pct >= 0.0 AND pricing_discount_pct < 100.0);

ALTER TABLE api_keys
    ADD COLUMN payg_overflow_enabled INTEGER NOT NULL DEFAULT 0
    CHECK (payg_overflow_enabled IN (0, 1));

ALTER TABLE usage
    ADD COLUMN billing_source TEXT
    CHECK (billing_source IS NULL OR billing_source IN ('plan', 'payg', 'payg_overflow'));
