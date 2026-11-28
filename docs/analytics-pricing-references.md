# Analytics pricing references

`analytics_pricing_references` stores operator-approved estimates, not billable
aliases. Migration 146 creates the table empty. References match the exact
`usage.provider_id` and `usage.upstream_model_id` and point to an exact row in
`model_capabilities_sync`; they do not copy or change catalog prices. Record the
source and reason for the approximation in `note`. Do not configure an alias
in shared pricing merely to fill a gap in Analytics.

The operator usage summary returns `reference_cost_rows` and
`reference_cost_usd` separately from `total_cost_usd`. Estimates use the current
catalog rates, not necessarily the rates in effect when the request ran. Only
chat and embedding rows with positive input tokens, a 2xx/3xx status, and
`cost_usd IS NULL` are eligible. A zero estimate counts as an estimate; a
recorded zero is already priced and never estimated. A missing or invalid
catalog tariff yields no estimate. These fields are not returned to customer
keys.

No reference changes the recorded cost, the count of rows without recorded
cost, credit reservations or debits, settlement, or historical backfill. Remove
or update an exact route's reference when its catalog mapping is no longer
appropriate. When a verified tariff records a cost for a row, that row no
longer contributes to the estimate.
