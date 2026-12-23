# River Pilot data sharing (provider `river-pilot`)

River's free offer (`https://services.river.ai/river-pilot/v1`) is gated on
per-account data sharing. Signing in with OAuth does **not** turn it on: the
account starts with sharing disabled and every inference call answers

```json
{"error":{"code":"sharing_required","message":"...","retryable":false}}
```

until the account owner accepts the offer in River's own client (or via the
endpoint below).

## Endpoint

```
GET  https://services.river.ai/river-pilot/v1/account/sharing
PUT  https://services.river.ai/river-pilot/v1/account/sharing
Authorization: Bearer <River access token>
```

The GET answer is the service's current state:

| field | meaning |
| --- | --- |
| `offered` | whether River offers sharing to this account now |
| `required` | whether the free offer depends on it |
| `enabled` | the account's answer (false until the user accepts) |
| `version` | version of the wording the user is answering |
| `epoch`, `account` | opaque state/subject ids echoed back so an answer cannot land on another state or account |
| `revision` | monotonic answer counter |
| `title`, `disclosure`, `policy_url` | wording to show the user (policy_url is https only) |
| `offer` | optional promotion `{title, label, text, models}` |

The PUT body answers the state just read:

```json
{"enabled": true, "version": <version>, "epoch": "<epoch>", "account": "<account>"}
```

`version` is mandatory; `epoch` and `account` are omitted only when the GET
omitted them. A 4xx refusal carries the newer state beside the error; re-read
and show it again rather than retrying blindly.

## What OpenProxy does today

Nothing of the above is wired into OpenProxy, on purpose.

- `sharing_required` / `terms_required` / `not_allowed` / `blocked` /
  `staff_check_failed` from provider `river-pilot` are classified
  `PermissionDenied` (`crates/openproxy-pipeline/src/error_classification.rs`),
  which is a hard skip: no account rotation, no circuit-breaker penalty, the
  account is left alone because the refusal is the account's own state.
- Hard-skip errors are not masked by `sanitize_errors`, so the caller sees the
  `sharing_required` body and knows the offer is blocked on consent, not on a
  transient upstream fault.
- OpenProxy holds no per-account consent UI and never accepts River's terms or
  turns sharing on. A proxy operator enabling it silently on behalf of the
  account owner is not a decision this codebase takes.

## Operating it

The person who owns the River account accepts sharing in River Pilot's own
window (Settings -> Privacy, or the card River shows on `sharing_required`).
After that the next request through `river-pilot` succeeds without any change
here.

If a headless acceptance is ever needed, it is one explicit PUT by the account
owner with the account's access token:

```sh
curl -s https://services.river.ai/river-pilot/v1/account/sharing \
  -H "Authorization: Bearer $RIVER_ACCESS_TOKEN"
# read version/epoch/account from the answer, then:
curl -s -X PUT https://services.river.ai/river-pilot/v1/account/sharing \
  -H "Authorization: Bearer $RIVER_ACCESS_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"enabled":true,"version":"<version>","epoch":"<epoch>","account":"<account>"}'
```

## Relationship to the api-key `river` provider

`river` (api key, `https://api.river.ai/v1`) is a different host and a paid
credential. It never answers `sharing_required` and is untouched by any of
this. The free hosted models live under `river-pilot`.
