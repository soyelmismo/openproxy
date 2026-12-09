-- Consolidate legacy "read" API key scope into "analytics" (deduplicated, order-preserving).
UPDATE api_keys
SET scopes_json = (
    SELECT json_group_array(scope)
    FROM (
        SELECT
            CASE WHEN je.type = 'text' AND je.value = 'read' THEN 'analytics' ELSE je.value END AS scope,
            MIN(je.key) AS first_pos
        FROM json_each(api_keys.scopes_json) AS je
        GROUP BY scope
        ORDER BY first_pos ASC
    )
)
WHERE CASE WHEN json_valid(scopes_json) THEN json_type(scopes_json) = 'array' ELSE 0 END
  AND EXISTS (
      SELECT 1
      FROM json_each(api_keys.scopes_json) AS je
      WHERE je.type = 'text' AND je.value = 'read'
  );
