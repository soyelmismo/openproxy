#!/usr/bin/env python3
"""Offline checkpoint repair, only after the operator reconciles the interval."""
import argparse
import re
import sqlite3
from pathlib import Path


def hash_arg(value):
    if not re.fullmatch(r"0x[0-9a-fA-F]{64}", value):
        raise argparse.ArgumentTypeError("expected a 32-byte block hash")
    return value.lower()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("db", type=Path)
    p.add_argument("--expected-height", required=True, type=int)
    p.add_argument("--expected-hash", type=hash_arg, help="omit only for a legacy NULL hash")
    p.add_argument("--verified-height", required=True, type=int)
    p.add_argument("--verified-hash", required=True, type=hash_arg)
    p.add_argument("--second-source-hash", required=True, type=hash_arg)
    p.add_argument("--apply-after-reconciliation", action="store_true",
                   help="assert reconciliation is complete and the watcher is stopped")
    a = p.parse_args()
    if not 0 < a.verified_height <= a.expected_height < 2**63:
        p.error("verified height must be positive and no higher than the old cursor")
    if a.verified_hash != a.second_source_hash:
        p.error("the two finalized block hashes must agree")
    expected = (a.expected_height, a.expected_hash)
    verified = (a.verified_height, a.verified_hash)
    mode = "rw" if a.apply_after_reconciliation else "ro"
    try:
        with sqlite3.connect(a.db.resolve().as_uri() + f"?mode={mode}", uri=True) as db:
            if a.apply_after_reconciliation:
                db.execute("BEGIN IMMEDIATE")
            row = db.execute("SELECT last_scanned_block,last_scanned_hash FROM credits_watcher_state WHERE id=1").fetchone()
            if row != expected:
                raise ValueError("cursor no longer matches the expected snapshot")
            if a.apply_after_reconciliation:
                n = db.execute("""UPDATE credits_watcher_state SET last_scanned_block=?, last_scanned_hash=?,
                    updated_at=datetime('now') WHERE id=1 AND last_scanned_block=? AND last_scanned_hash IS ?""",
                    (*verified, *expected)).rowcount
                if n != 1:
                    raise ValueError("checkpoint update rejected")
    except (sqlite3.Error, ValueError) as err:
        p.exit(1, f"Recovery not applied: {err}\n")
    print(f"{'Applied' if a.apply_after_reconciliation else 'Dry run'}: {expected} -> {verified}")


if __name__ == "__main__":
    main()
