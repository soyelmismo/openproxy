# Synthetic Anthropic Message Threads

Default: the native `claude-code` provider only. To opt a compatible custom
provider in at process start, set `OPENPROXY_MESSAGE_THREADS` to a comma-separated
list of exact `provider-id:upstream-model-id` pairs, for example
`lab:claude-fable-5-2`. Remove the pair and restart to opt out. This is not a
client-supplied header. Only effective Anthropic Messages routes qualify. A
Claude Code profile or cache TTL does not opt a custom route in.

Confirm the upstream supports both `thread.create` and `thread.continue` with
`message-threads-2026-08-12` before enabling. A gateway that ignores `thread`
and returns a plausible `msg_` ID cannot be detected from the ID alone. Do not
use a gateway without consistent server-side state across turns.

Clients send normal history to OpenProxy. With a complete matching prefix,
including the prior assistant message, the next upstream request sends only the
new suffix with `previous_message_id`. An edited history, unknown ID or expired
entry requires a full request. A parent is consumed once. No synthetic thread
is created for ZDR, an explicit thread, an active target system prefix,
transformed input history or a provider configured to strip `thread`.
An explicit `thread_unsupported` error disables threads for this session and
route until expiry (270 s). The failure is not silently replayed by this layer.
Other normal retry and routing policies are unchanged.

Debug events: `message thread create` and `message thread continue` (target ID,
number of skipped and new messages, no prompt text). Check the actual outgoing
body in an isolated capture. A cache hit is not evidence of a delta. Payload
size is not the number of billed tokens.
