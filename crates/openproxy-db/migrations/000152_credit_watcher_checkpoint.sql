ALTER TABLE credits_watcher_state
    ADD COLUMN last_scanned_hash TEXT
    CHECK (last_scanned_hash IS NULL OR length(trim(last_scanned_hash)) > 0);

-- Older watchers update the height only. Never let that statement carry
-- a verified hash forward to a different height during a mixed rollout.
CREATE TRIGGER IF NOT EXISTS credits_watcher_checkpoint_height_requires_hash_update
BEFORE UPDATE OF last_scanned_block ON credits_watcher_state
WHEN OLD.last_scanned_block <> NEW.last_scanned_block
 AND OLD.last_scanned_hash IS NOT NULL
 AND NEW.last_scanned_hash IS OLD.last_scanned_hash
BEGIN
    SELECT RAISE(ABORT, 'checkout watcher height changed without updating checkpoint hash');
END;

CREATE TRIGGER IF NOT EXISTS trg_credits_watcher_non_negative_block
BEFORE UPDATE OF last_scanned_block ON credits_watcher_state
WHEN NEW.last_scanned_block < 0
BEGIN
    SELECT RAISE(ABORT, 'credits_watcher_state.last_scanned_block must be non-negative');
END;
