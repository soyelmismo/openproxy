-- Zero Data Retention (ZDR) flag per API key.
-- When zdr = 1, log recording never persists or broadcasts request/response
-- payloads or headers for this key (only analytics metadata), and in-memory
-- request/response buffers are zeroized and excluded from payload caches.
ALTER TABLE api_keys ADD COLUMN zdr INTEGER NOT NULL DEFAULT 0 CHECK (zdr IN (0, 1));
