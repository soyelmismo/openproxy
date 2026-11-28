-- Indexed pricing alias populated by the Rust catalog sync and boot backfill.
-- Capability matching retains its original, separate normalized IDs.
ALTER TABLE model_capabilities_sync ADD COLUMN pricing_model_key TEXT;
CREATE INDEX idx_sync_pricing_model_key ON model_capabilities_sync(pricing_model_key);
