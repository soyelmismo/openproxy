ALTER TABLE free_proxies ADD COLUMN consecutive_failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE free_proxies ADD COLUMN last_error TEXT;
