-- Mark combo targets as reserve-only fallbacks.
-- Reserve targets are excluded from dynamic load-balancing promotion and
-- exploration (such as LKGP recent-success sorting and 10% exploration),
-- staying at the tail of the candidate list in their configured priority_order.
ALTER TABLE combo_targets ADD COLUMN reserve INTEGER NOT NULL DEFAULT 0;
