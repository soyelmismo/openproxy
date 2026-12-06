# Checkout RPC: checkpoint recovery

Enabling RPC fallbacks switches the watcher to `finalized`. An existing
nonzero cursor without a hash is not a verified finalized checkpoint. The
watcher stops rather than silently adopting whichever chain a new RPC serves.

Before committing a fallback-mode batch, the watcher requires a second
configured RPC to reproduce the terminal block hash and the normalized
checkout transfers (including excluded senders). If no second RPC agrees,
the cursor stays put. Configure administratively independent sources; two
URLs can share a backend. Agreement is not a cryptographic proof of
completeness and cannot detect omissions shared by the corroborating pair.


## Legacy cursor or checkpoint conflict

1. Freeze checkout and stop all processes that can write payment or ledger
   state before taking the reconciliation snapshot. Preserve a consistent
   SQLite backup and record the stored checkpoint and the earliest order or
   credit potentially affected. Do not delete payment
   records, rewind the cursor, or populate its hash from a single response.
2. Compare finalized block identities using independent providers. If they do
   not agree, or finality has not reached the affected interval, keep the
   watcher paused. For a hash conflict, identify the last common ancestor
   using records of the previous branch; if the ancestor cannot be verified,
   expand the reconciliation window rather than guessing it.
3. Reconcile the full affected interval, including the block to be sealed,
   before changing the checkpoint. Record the resolution of each exception
   against the frozen snapshot. Compare
   the actual USDC `Transfer` events (token, recipient, amount and event
   identity) with credited records, not just transaction status. Review missing
   deposits and orphaned credits explicitly. An orphaned credit may already
   have been spent; do not undo it by deleting ledger rows.
4. Keep the writers stopped and take a fresh consistent backup. Use
   `python3 scripts/recover-checkout-checkpoint.py --help`. Run a dry run with
   the expected old height/hash and the verified finalized height plus the
   hashes obtained independently from two sources. For a legacy cursor omit
   `--expected-hash`. After reconciling all affected payments, add
   `--apply-after-reconciliation`. The tool checks both hashes agree and
   atomically replaces only the expected cursor; it does not query providers,
   verify their independence, reconcile payments, or edit the ledger.
5. Start only a checkpoint-aware watcher and verify progress. Do not run an
   older binary against the migrated database, including during a rollback.
   A database trigger rejects a legacy height-only update that would carry a
   verified hash forward, but it does not prevent an old process from writing
   payment records before attempting to update the cursor. Replaying after a rewind is not a
   substitute for reviewing orphaned credits or deposits that were assigned
   to a different order on the old branch.

A successful `/v1/health` is not evidence that payments are being processed.
Check the persisted cursor and watcher logs for progress after recovery.

### Offline comparison aid

Run `python3 scripts/audit-checkout-history.py SNAPSHOT FIRST CURSOR A.json B.json`
on the frozen snapshot. Supply separate exports from independent finalized
sources. Each export is a JSON object with `complete: true`, `ranges` (sorted
contiguous inclusive `[first, last]` pairs actually retrieved), `end_hash`
(the finalized cursor block hash), and `events` (rows of
`[tx_hash, log_index, block_number, amount_micro_usdc, sender]`). The tool
rejects coverage gaps and differing end hashes, but the exporter is responsible
for reporting only successful reads and verifying finality. Export the configured token and recipient,
exclude removed events and non-creditable amounts, and include the cursor
block itself. Keep transfers from currently excluded senders in the exports:
previous policy may have recorded or credited them. By default, review all
unrecorded events; `--current-excluded-sender ADDRESS` can count instead of
flagging unrecorded events from that sender, but does not establish when the
exclusion took effect or suppress findings for recorded events. Verify block hashes and source coverage
before exporting. Exit 1 reports discrepancies; exit 2 means comparison was
not possible. Exit 0 only means the supplied events match recorded events;
it does not prove source completeness, correct order assignment, or accounting
resolution. The comparison never writes SQLite or seals the cursor.

### Resume after RPC throttling

If a provider returns HTTP 429 during a historical export, stop that run.
A partial export is not a valid empty result. Record the source, exact
inclusive ranges completed, and any gaps. Resume only after capacity is
available; honor `Retry-After` if provided. Revalidate the frozen snapshot's
cursor and finalized boundary hashes before accepting resumed exports.

The initial production audit is incomplete: the two credited events for
orders 45 and 54 were each observed in matching receipts from PublicNode
and Tenderly. For order 54, PublicNode returned three transfer events in
`[66592400, 66597067]`; SQLite contains three records in that interval. The
matching counts do not establish event-level reconciliation. Tenderly
returned HTTP 429 during the range export, so the second complete export
is still missing. These checks were read-only on the live database, not
performed on the frozen migration snapshot. Do not use them to seal a cursor.

For a bounded, resumable export, use
`python3 scripts/export-checkout-history.py CONFIG FALLBACK FIRST LAST OUTPUT --span N`.
`FALLBACK` is one-based. This tool makes no automatic retries. A `.partial`
file records successful ranges and is never accepted by the comparator. Exit
3 means the request budget was reached; run the same command again when
capacity allows. Do not run concurrent exporters against the same output.
The exporter checks the finalized boundary before resuming and before
publishing; this does not prove that the RPC returned every event.

Exports also carry source fingerprints (endpoint and host), not credentials.
The comparator requires distinct hosts; this does not establish operator or
backend independence. Regenerate older exports that lack these fingerprints.

The comparison also requires matching Base checkout filters and explicit
interval metadata from both exports. Confirm the token and recipient in the
report against the historical configuration before sealing a checkpoint.
