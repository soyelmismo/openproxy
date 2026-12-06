#!/usr/bin/env python3
"""Export a finalized Base interval, with an atomic local progress file."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import tomllib
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
from urllib.parse import urlsplit

TRANSFER = '0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef'


def word(value, size):
    if not isinstance(value, str) or not re.fullmatch(rf'0x[0-9a-fA-F]{{{size}}}', value):
        raise ValueError('invalid hex field')
    return value.lower()


def qty(value):
    if not isinstance(value, str) or not re.fullmatch(r'0x[0-9a-fA-F]+', value):
        raise ValueError('invalid quantity')
    return int(value, 16)


def rpc(url, method, params):
    req = Request(url, data=json.dumps(dict(jsonrpc='2.0', id=1, method=method,
                                            params=params)).encode(),
                  headers={'Content-Type': 'application/json'})
    with urlopen(req, timeout=10) as response:
        result = json.load(response)
    if not isinstance(result, dict) or result.get('id') != 1 or 'result' not in result or 'error' in result:
        raise ValueError(f'{method} did not return a valid result')
    return result['result']


def save(path, state):
    with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, delete=False) as f:
        try:
            json.dump(state, f, separators=(',', ':'))
            f.flush()
            os.fsync(f.fileno())
            os.replace(f.name, path)
        finally:
            Path(f.name).unlink(missing_ok=True)


def batch_events(logs, lo, hi, token, recipient):
    if not isinstance(logs, list):
        raise ValueError('logs result is not an array')
    events = []
    seen = set()
    for log in logs:
        topics = log['topics']
        if (len(topics) != 3 or word(topics[0], 64) != TRANSFER
                or word(topics[2], 64) != recipient or word(log['address'], 40) != token
                or log.get('removed', False) is not False):
            raise ValueError('unexpected log in finalized range')
        sender = word(topics[1], 64)
        if sender[2:26] != '0' * 24:
            raise ValueError('invalid sender padding')
        word(log['blockHash'], 64)
        block, index = qty(log['blockNumber']), qty(log['logIndex'])
        tx, amount = word(log['transactionHash'], 64), qty(word(log['data'], 64))
        if not lo <= block <= hi or (tx, index) in seen:
            raise ValueError('out-of-range or duplicate log')
        seen.add((tx, index))
        if 0 < amount < 2**63:
            events.append([tx, index, block, amount, '0x' + sender[-40:]])
    return events


def export(call, out, start, end, span, budget, chain, token, recipient, source):
    if qty(call('eth_chainId', [])) != chain:
        raise ValueError('RPC chain mismatch')

    def anchor():
        head = call('eth_getBlockByNumber', ['finalized', False])
        if qty(head['number']) < end:
            raise ValueError('RPC has not finalized the requested end block')
        block = call('eth_getBlockByNumber', [hex(end), False])
        if qty(block['number']) != end:
            raise ValueError('RPC returned the wrong block')
        return word(block['hash'], 64)

    end_hash = anchor()
    meta = dict(start=start, end=end, chain=chain, token=token, recipient=recipient,
                end_hash=end_hash, source=source)
    part = out.with_name(out.name + '.partial')
    state = json.loads(part.read_text()) if part.exists() else dict(
        **meta, ranges=[], events=[], complete=False)
    if any(state.get(k) != value for k, value in meta.items()):
        raise ValueError('partial export does not match this interval, source, or finalized hash')
    lo = start
    for left, right in state['ranges']:
        if left != lo or not left <= right <= end:
            raise ValueError('partial export has invalid coverage')
        lo = right + 1
    for _ in range(budget):
        if lo > end:
            break
        hi = min(end, lo + span - 1)
        logs = call('eth_getLogs', [dict(address=token, fromBlock=hex(lo),
                    toBlock=hex(hi), topics=[TRANSFER, None, recipient])])
        state['events'].extend(batch_events(logs, lo, hi, token, recipient))
        if state['ranges']:
            state['ranges'][-1][1] = hi
        else:
            state['ranges'].append([lo, hi])
        save(part, state)
        lo = hi + 1
    if lo <= end:
        print(f'Partial export saved; next block {lo}.')
        return 3
    if anchor() != end_hash:
        raise ValueError('finalized end hash changed during export')
    state['complete'] = True
    save(out, state)
    part.unlink(missing_ok=True)
    return 0


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('config', type=Path)
    p.add_argument('fallback', type=int, help='one-based index in credits.rpc_fallbacks')
    p.add_argument('start', type=int)
    p.add_argument('end', type=int)
    p.add_argument('output', type=Path)
    p.add_argument('--span', type=int, required=True)
    p.add_argument('--budget', type=int, default=20, help='maximum log requests in this run')
    a = p.parse_args()
    if not 0 <= a.start <= a.end < 2**63 or min(a.fallback, a.span, a.budget) < 1:
        p.error('invalid interval, fallback, span or budget')
    try:
        if a.output.exists():
            p.error('output already exists')
        cfg = tomllib.loads(a.config.read_text())['credits']
        url = cfg['rpc_fallbacks'][a.fallback - 1]['url']
        host = urlsplit(url).hostname
        if not host:
            raise ValueError('RPC URL has no host')
        source = {'endpoint': hashlib.sha256(url.encode()).hexdigest(),
                  'host': hashlib.sha256(host.lower().rstrip('.').encode()).hexdigest()}
        return export(lambda m, v: rpc(url, m, v), a.output, a.start, a.end,
                      a.span, a.budget, cfg.get('chain_id', 8453),
                      word(cfg['usdc_address'], 40),
                      '0x' + word(cfg['collector_address'], 40)[2:].zfill(64), source)
    except HTTPError as err:
        print(f'Export stopped: HTTP {err.code}; no retry performed.', file=sys.stderr)
        if err.code == 429:
            delay = err.headers.get('Retry-After', '') if err.headers else ''
            if delay.isascii() and delay.isdigit():
                print(f'Retry-After: {delay} seconds.', file=sys.stderr)
        return 2
    except (URLError, OSError, KeyError, IndexError, TypeError, ValueError) as err:
        message = str(err) if type(err) is ValueError else type(err).__name__
        print(f'Export stopped: {message}', file=sys.stderr)
        return 2


if __name__ == '__main__':
    raise SystemExit(main())
