-- Operator estimates only. Do not join this table in request pricing,
-- credit reservations, settlement or the historical cost backfill.
CREATE TABLE analytics_pricing_references (
    route_provider_id TEXT NOT NULL CHECK (length(trim(route_provider_id)) > 0),
    route_model_id TEXT NOT NULL CHECK (length(trim(route_model_id)) > 0),
    catalog_provider_id TEXT NOT NULL CHECK (length(trim(catalog_provider_id)) > 0),
    catalog_model_id TEXT NOT NULL CHECK (length(trim(catalog_model_id)) > 0),
    note TEXT NOT NULL CHECK (length(trim(note)) > 0),
    PRIMARY KEY (route_provider_id, route_model_id)
) WITHOUT ROWID;
