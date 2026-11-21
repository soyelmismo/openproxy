-- Per-combo phased timeout overrides.
--
-- Stores the JSON contract validated by
-- `openproxy_types::combos::ComboTimeoutOverrides`: six optional millisecond
-- deadlines (connect, request send, TTFT, idle chunk, total and rotation
-- budget). NULL means "inherit the global/model budgets"; a non-NULL object
-- replaces only the phases it carries. The API normalizes `{}` to NULL so an
-- empty object is never persisted.
ALTER TABLE combos ADD COLUMN timeout_overrides TEXT;
