#!/usr/bin/env python3
"""Compare two exported canonical event lists with a frozen checkout SQLite snapshot."""
import argparse
import json
import re
import sqlite3
from pathlib import Path


def events(path, start, end):
    export = json.loads(path.read_text())
    if not isinstance(export, dict) or export.get('complete') is not True:
        raise ValueError('expected an export explicitly marked complete')
    ranges = export.get('ranges')
    if not isinstance(ranges, list) or not ranges:
        raise ValueError('missing export coverage')
    next_block = start
    for span in ranges:
        if (not isinstance(span, list) or len(span) != 2
                or any(type(n) is not int for n in span)
                or span[0] != next_block or not span[0] <= span[1] <= end):
            raise ValueError('export coverage is invalid or noncontiguous')
        next_block = span[1] + 1
    if next_block != end + 1:
        raise ValueError('export does not cover the cursor block')
    anchor = export.get('end_hash')
    if not isinstance(anchor, str) or not re.fullmatch(r'0x[0-9a-fA-F]{64}', anchor):
        raise ValueError('missing or invalid end block hash')
    source = export.get('source')
    if not isinstance(source, dict) or any(
        not isinstance(source.get(k), str) or not re.fullmatch(r'[0-9a-f]{64}', source[k])
        for k in ('endpoint', 'host')
    ):
        raise ValueError('missing or invalid source provenance')
    token, recipient = export.get('token'), export.get('recipient')
    if (export.get('chain') != 8453
            or not isinstance(token, str) or not re.fullmatch(r'0x[0-9a-f]{40}', token)
            or not isinstance(recipient, str) or not re.fullmatch(r'0x0{24}[0-9a-f]{40}', recipient)):
        raise ValueError('missing or invalid Base checkout filter')
    if export.get('start') != start or export.get('end') != end:
        raise ValueError('export boundaries disagree with requested interval')
    rows = export.get('events')
    if not isinstance(rows, list):
        raise ValueError('expected an events array')
    result = {}
    for row in rows:
        tx, index, block, amount, sender = row
        if (not re.fullmatch(r'0x[0-9a-fA-F]{64}', tx)
                or not re.fullmatch(r'0x[0-9a-fA-F]{40}', sender)
                or any(type(n) is not int for n in (index, block, amount))
                or not (index >= 0 and start <= block <= end and 0 < amount < 2**63)):
            raise ValueError('invalid canonical checkout event')
        key = tx.lower(), index
        if key in result:
            raise ValueError('duplicate canonical event identity')
        result[key] = block, amount, sender.lower()
    return anchor.lower(), result, source, (token, recipient)


def audit(db, start, end, canonical, current_exclusions=()):
    cursor = db.execute('SELECT last_scanned_block FROM credits_watcher_state WHERE id=1').fetchone()
    if cursor is None or cursor[0] != end:
        raise ValueError('snapshot cursor does not equal the inclusive interval end')
    rows = db.execute('''SELECT tx_hash, log_index, block_number, amount_units, from_address,
                                outcome, order_id FROM matched_payments
                         WHERE block_number BETWEEN ? AND ?''', (start, end))
    recorded = {(tx.lower(), index): ((block, amount, (sender or '').lower()), outcome, order)
                for tx, index, block, amount, sender, outcome, order in rows}
    issues = []
    excluded_unrecorded = 0
    for key in sorted(canonical.keys() | recorded.keys()):
        local = recorded.get(key)
        chain = canonical.get(key)
        if local is None:
            if chain[2] in current_exclusions:
                excluded_unrecorded += 1
                continue
            kind = 'unrecorded_event'
        elif chain is None:
            kind = 'possible_orphan_credit' if local[1] == 'credited' else 'noncanonical_record'
        elif local[0] != chain:
            kind = 'event_details_differ'
        else:
            continue
        issues.append({'kind': kind, 'tx_hash': key[0], 'log_index': key[1],
                       'canonical': chain, 'recorded': local})
    return {'inclusive_range': [start, end], 'canonical_events': len(canonical),
            'recorded_events': len(recorded),
            'unrecorded_currently_excluded': excluded_unrecorded, 'issues': issues}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('snapshot', type=Path)
    p.add_argument('start', type=int)
    p.add_argument('end', type=int)
    p.add_argument('source_a', type=Path)
    p.add_argument('source_b', type=Path)
    p.add_argument('--current-excluded-sender', action='append', default=[],
                   help='suppress missing-record findings for a currently excluded sender')
    a = p.parse_args()
    if any(not re.fullmatch(r'0x[0-9a-fA-F]{40}', sender)
           for sender in a.current_excluded_sender):
        p.error('invalid excluded sender address')
    if not 0 <= a.start <= a.end < 2**63:
        p.error('invalid inclusive interval')
    try:
        if a.source_a.samefile(a.source_b):
            raise ValueError('supply two separate exports')
        anchor, left, source_a, filter_a = events(a.source_a, a.start, a.end)
        other_anchor, right, source_b, filter_b = events(a.source_b, a.start, a.end)
        if any(source_a[k] == source_b[k] for k in ('endpoint', 'host')):
            raise ValueError('exports must come from distinct RPC hosts')
        if filter_a != filter_b:
            raise ValueError('exports use different checkout filters')
        if (anchor, left) != (other_anchor, right):
            raise ValueError('sources disagree; no reconciliation report issued')
        with sqlite3.connect(a.snapshot.resolve().as_uri() + '?mode=ro', uri=True) as db:
            db.execute('PRAGMA query_only=ON')
            db.execute('BEGIN')
            result = audit(db, a.start, a.end, left,
                           {sender.lower() for sender in a.current_excluded_sender})
    except (OSError, sqlite3.Error, TypeError, ValueError) as err:
        p.exit(2, f'Audit incomplete: {err}\n')
    result['end_hash'] = anchor
    result['token'], result['recipient_topic'] = filter_a
    print(json.dumps(result, indent=2))
    return int(bool(result['issues']))


if __name__ == '__main__':
    raise SystemExit(main())
