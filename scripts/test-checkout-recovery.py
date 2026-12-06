#!/usr/bin/env python3
"""Offline checkout recovery regressions using disposable SQLite databases."""
from contextlib import closing
import json
import runpy
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
MIGRATIONS = SCRIPTS.parent / 'crates/openproxy-db/migrations'
SENDER = '0x' + '1' * 40
A = '0x' + 'a' * 64
B = '0x' + 'b' * 64


class CheckoutRecoveryTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.snapshot = Path(tmp.name) / 'snapshot.sqlite'
        self.left = Path(tmp.name) / 'left.json'
        self.right = Path(tmp.name) / 'right.json'
        with closing(sqlite3.connect(self.snapshot)) as db, db:
            db.executescript(next(MIGRATIONS.glob('000111_*.sql')).read_text())
            db.execute('ALTER TABLE matched_payments ADD COLUMN outcome TEXT')
            db.execute('ALTER TABLE matched_payments ADD COLUMN order_id INTEGER')
            db.execute('UPDATE credits_watcher_state SET last_scanned_block=100')
            db.execute('''INSERT INTO matched_payments
                          (tx_hash,log_index,block_number,amount_units,from_address,outcome,order_id)
                          VALUES (?,0,100,500,?,'credited',54)''', (A, SENDER))
            db.executescript(next(MIGRATIONS.glob('000152_*.sql')).read_text())
        self.export([[A, 0, 100, 500, SENDER]])

    def export(self, events):
        for path in (self.left, self.right):
            self.write_export(path, events)

    def write_export(self, path, events, **changes):
        document = dict(complete=True, start=99, end=100, ranges=[[99, 100]],
                        end_hash=B, events=events, chain=8453, token=SENDER,
                        recipient='0x' + '0' * 24 + '2' * 40)
        fingerprint = ('a' if path == self.left else 'b') * 64
        document['source'] = dict(endpoint=fingerprint, host=fingerprint)
        document.update(changes)
        path.write_text(json.dumps(document))

    def run_script(self, name, *args):
        return subprocess.run([sys.executable, str(SCRIPTS / name), *map(str, args)],
                              capture_output=True, text=True, check=False)

    def audit(self, *args):
        return self.run_script('audit-checkout-history.py', self.snapshot,
                               99, 100, self.left, self.right, *args)

    def test_inclusive_boundary_and_distinct_equal_amount_events(self):
        self.export([[A, 0, 100, 500, SENDER], [A, 1, 100, 500, SENDER]])
        before = self.snapshot.read_bytes()
        result = self.audit()
        self.assertEqual(result.returncode, 1, result.stderr)
        issues = json.loads(result.stdout)['issues']
        self.assertEqual([(i['kind'], i['log_index']) for i in issues],
                         [('unrecorded_event', 1)])
        self.assertEqual(self.snapshot.read_bytes(), before)

    def test_historical_credit_is_not_filtered_by_current_exclusions(self):
        self.assertEqual(self.audit('--current-excluded-sender', SENDER).returncode, 0)
        self.export([])
        result = self.audit('--current-excluded-sender', SENDER)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(json.loads(result.stdout)['issues'][0]['kind'],
                         'possible_orphan_credit')

    def test_disagreement_does_not_produce_a_report(self):
        self.write_export(self.right, [])
        result = self.audit()
        self.assertEqual(result.returncode, 2)
        self.assertIn('sources disagree', result.stderr)
        self.assertEqual(result.stdout, '')

    def test_distinct_files_from_same_host_are_rejected(self):
        self.write_export(self.right, [[A, 0, 100, 500, SENDER]],
                          source=dict(endpoint='c' * 64, host='a' * 64))
        result = self.audit()
        self.assertEqual(result.returncode, 2)
        self.assertIn('distinct RPC hosts', result.stderr)
        self.assertEqual(result.stdout, '')

    def test_same_events_cannot_hide_incompatible_filters(self):
        for change in (dict(chain=1), dict(token='0x' + '3' * 40),
                       dict(recipient='0x' + '0' * 24 + '3' * 40), dict(start=98)):
            with self.subTest(change=change):
                self.write_export(self.right, [[A, 0, 100, 500, SENDER]], **change)
                result = self.audit()
                self.assertEqual(result.returncode, 2, result.stdout)
                self.assertEqual(result.stdout, '')

    def test_partial_exports_and_fork_disagreement_fail_closed(self):
        for change in (dict(complete=False), dict(ranges=[[99, 99]]),
                       dict(ranges=[[100, 100]]), dict(end_hash=A)):
            with self.subTest(change=change):
                self.write_export(self.right, [[A, 0, 100, 500, SENDER]], **change)
                result = self.audit()
                self.assertEqual(result.returncode, 2, result.stdout)
                self.assertEqual(result.stdout, '')

    def test_export_resumes_after_rate_limit_without_publishing_partial_file(self):
        from urllib.error import HTTPError

        export = runpy.run_path(str(SCRIPTS / 'export-checkout-history.py'))['export']
        out = self.snapshot.with_name('export.json')
        pending = out.with_name('export.json.partial')
        calls = []
        limited = HTTPError(None, 429, 'limited', None, None)
        self.addCleanup(limited.close)

        def rpc(method, params):
            if method == 'eth_chainId':
                return hex(8453)
            if method == 'eth_getBlockByNumber':
                return {'number': hex(100), 'hash': B}
            start = int(params[0]['fromBlock'], 16)
            calls.append(start)
            if calls == [99, 100]:
                raise limited
            return []

        args = (rpc, out, 99, 100, 1, 2, 8453, SENDER, A, 'mock')
        with self.assertRaises(HTTPError):
            export(*args)
        self.assertFalse(out.exists())
        self.assertEqual(json.loads(pending.read_text())['ranges'], [[99, 99]])
        self.assertEqual(export(*args), 0)
        self.assertEqual(calls, [99, 100, 100])
        self.assertTrue(json.loads(out.read_text())['complete'])
        self.assertFalse(pending.exists())

    def test_repair_cas_and_legacy_height_only_write(self):
        args = (self.snapshot, '--expected-height', 100, '--verified-height', 100,
                '--verified-hash', A, '--second-source-hash', A)
        run = lambda *extra: self.run_script('recover-checkout-checkpoint.py', *args, *extra)
        self.assertEqual(run().returncode, 0)
        with closing(sqlite3.connect(self.snapshot)) as db, db:
            sql = 'SELECT last_scanned_block,last_scanned_hash FROM credits_watcher_state'
            self.assertEqual(db.execute(sql).fetchone(), (100, None))
        self.assertEqual(run('--apply-after-reconciliation').returncode, 0)
        self.assertNotEqual(run('--apply-after-reconciliation').returncode, 0)
        with closing(sqlite3.connect(self.snapshot)) as db, db:
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute('UPDATE credits_watcher_state SET last_scanned_block=101')
            self.assertEqual(db.execute(sql).fetchone(), (100, A))
            db.execute('UPDATE credits_watcher_state SET last_scanned_block=101,last_scanned_hash=?', (B,))
            self.assertEqual(db.execute(sql).fetchone(), (101, B))


if __name__ == '__main__':
    unittest.main(verbosity=2)
