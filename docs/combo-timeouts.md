# Per-combo timeout overrides

In the dashboard, open **Combos → [combo] → Phased timeouts**. Leave fields blank to inherit the existing values. Saving applies to new requests without restarting; clearing all fields restores inheritance. The settings are independent of routing strategy, cooldown and rate limits.

The chat pipeline uses the policy of the requested combo for all its candidates, including those reached through sub-combos. Overrides do not apply to direct provider/model requests or to separate image, audio and embedding executors. All values are integer milliseconds from `1` to `3600000`.

| Field | Effect |
| --- | --- |
| `connect_ms` | Per-phase connection budget for TCP dial and TLS, with half for DNS (minimum 1 ms). Not a single combined connection deadline |
| `request_send_ms` | Upstream request upload |
| `ttft_ms` | Streaming upstream: from upload until the first useful event, including response headers. Use `total_ms` for unary upstreams |
| `idle_chunk_ms` | Streaming upstream: maximum idle gap after the first useful event |
| `total_ms` | Total budget per upstream attempt, including its body |
| `rotation_budget_ms` | Shared budget from execution through races, retry delays and sequential fallback until the first downstream frame or a complete unary response. Does not stop an already delivered stream |

Explicit phase values override inherited server, model and provider defaults for that combo. The predictor may shorten only a phase left blank. For example, `idle_chunk_ms: 60000` pins the gap at 60 s but still allows adaptive TTFT. A shorter total deadline still wins. With a TTFT override, the executor moves on after a TTFT timeout if there are alternatives instead of retrying the same target locally. Independent client and server watchdogs still apply.

## Rotation depends on the timeout phase, not on the masked class

Provider error sanitizing (migration 000138, default on) reduces any upstream failure to a generic masked class per attempt. The phase of a `UpstreamTimeout` survives that sanitizing: `client_result_error` returns the timeout untouched, the same way a hard-skip verdict does, so the executor still sees `phase: "ttft"` when it decides whether to retry the same target or rotate to the next combo target. The client never observes the raw phase, because `Pipeline::run` masks the final result afterwards. Losing the phase would silently turn the TTFT rotation into a local retry loop and burn the rotation budget on the same slow target.

## Admin API

`GET /admin/api/combos/{id}` exposes `timeout_overrides` when configured. Set it with the existing authenticated `PATCH /admin/api/combos/{id}`:

```json
{"timeout_overrides":{"ttft_ms":10000,"rotation_budget_ms":20000}}
```

The object replaces the previous override as a whole. Omit `timeout_overrides` to leave it unchanged. Send `null` or `{}` to clear it. Before tightening limits, compare successful responses and valid tool calls alongside p90/p95 to avoid mistaking faster failures for better service.
