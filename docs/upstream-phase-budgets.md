# Upload and generation budgets

`UpstreamClient` distinguishes connection acquisition, request upload and
response generation. A timeout never races the full Hyper response future
under the upload budget.

- DNS/dial/TLS keep their connector budgets and total ceiling.
- `request_send_ms` starts after connection acquisition, including reuse.
  Completion requires body consumption and a subsequent successful IO flush.
  Bodies are delivered as bounded 16 KiB frames, preserving backpressure.
- Streaming TTFT starts after upload and keeps the same deadline after HTTP
  headers. A stub event does not count as model output. Meaningful output
  switches to the idle chunk budget. Total is always an absolute ceiling.
- Unary generation waits under `total_ms` both before headers and between body
  chunks. It does not apply streaming TTFT or idle chunk budgets. Upload and
  connection timeouts still apply.
- Cancellation remains active in all phases.

HTTP flush means the transport accepted the upload, not that the provider
acknowledged processing. Upload tracking is per request; connection flush
metadata is shared safely for pooled HTTP/1 and multiplexed HTTP/2.

Regression tests: `upstream::upload_tests` uses real Hyper IO for delayed
headers/body, connection reuse, blocked uploads, concurrent HTTP/2 and
cancellation. Existing TTFT/idle/compression tests remain in `upstream::tests`.

## Adaptive streaming budgets

The in-database `app_config.timeouts` overrides the file when present. Model,
provider and combo settings are resolved before the predictor. A combo pin
is per phase; leaving one phase adaptive never unpins the other.

* The learned TTFT never goes below the floor of the request's prompt bucket:
  5 s under 4,000 estimated tokens, 8 s for 4-16k, 12 s for 16-64k and 15 s
  from 64k up (cold prefill grows with the prompt; a warm prefix-cache hit is
  not a safe lower bound). The floor cannot extend a shorter resolved timeout.
  A hung attempt of a fast target still dies well below the resolved timeout.
* A local headers timeout retains `ttft` even with ZDR. The recorded limit
  excludes connection and upload time. The attempt updates the shared
  predictor before the next dispatch: 5 s → 7.5 s → 11.25 s, or 15 s →
  22.5 s for long contexts, capped at the resolved limit. A remote HTTP 504
  does not trigger this adjustment. The status alone cannot identify origin.
* On Responses streams, verified progress advances the gap clock without
  claiming output. Reasoning items/deltas and summary parts protect the
  gap with the pre-prediction limit until item end, normal output, tools
  or completion. Late summaries cannot restart protection without another
  explicit item. `response.in_progress` renews the gap but does not by
  itself prove reasoning. Comments and pings do neither.
* `responses reasoning metadata summary` reports counts, active state,
  timing, normal/ceiling/effective idle budgets and timeout phase, not text
  or ciphertext. Total deadline, cancellation and downstream delivery gates
  are unchanged. Migration 155 repairs the OpenCode Go/Zen Muse Ember route
  and reasoning flag; no combo settings are rewritten.
