-- models.dev: subq-savant* on OpenCode Go/Zen is served on the Responses API
-- (@ai-sdk/openai, routing_format = responses). Sent through chat/completions
-- its tool-call history is rejected upstream with
-- `[validation_error] input/N/output`. Preserve every other capability key
-- and the manual activation state.
UPDATE models
SET target_format = 'responses',
    capabilities_json = json_patch(
        CASE WHEN json_valid(capabilities_json) THEN capabilities_json ELSE '{}' END,
        '{"reasoning":true}'
    )
WHERE provider_id IN ('opencode-go', 'opencode-zen')
  AND (lower(model_id) = 'subq-savant' OR lower(model_id) GLOB 'subq-savant-*')
  AND (target_format IS NOT 'responses'
       OR CASE WHEN json_valid(capabilities_json)
               THEN json_type(capabilities_json, '$.reasoning') END IS NOT 'true');

-- Exact routing overrides also participate in DB-backed discovery.
UPDATE model_capabilities_sync
SET routing_format = 'responses', reasoning = 1
WHERE provider_id IN ('opencode-go', 'opencode-zen')
  AND (lower(model_id) = 'subq-savant' OR lower(model_id) GLOB 'subq-savant-*')
  AND (routing_format IS NOT 'responses' OR reasoning IS NOT 1);
