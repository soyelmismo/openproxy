use super::*;

#[test]
fn safe_url_segment_rejects_traversal_delimiters_and_controls() {
    assert!(is_safe_url_segment("org_123-abc.def"));
    assert!(!is_safe_url_segment(""));
    assert!(!is_safe_url_segment("../admin"));
    assert!(!is_safe_url_segment("a/b"));
    assert!(!is_safe_url_segment("a\\b"));
    assert!(!is_safe_url_segment("a?b=1"));
    assert!(!is_safe_url_segment("a#frag"));
    assert!(!is_safe_url_segment("a b"));
    assert!(!is_safe_url_segment("a\r\nb"));
}

#[test]
fn pick_org_and_project_skips_unsafe_ids() {
    let payload = serde_json::json!({
        "organizations": [
            {
                "organizationId": "../evil",
                "organizationName": "bad",
                "isDefault": true,
                "projects": [{"projectId": "proj-1", "isDefault": true}]
            },
            {
                "organizationId": "org-good",
                "organizationName": "good",
                "isDefault": false,
                "projects": [
                    {"projectId": "bad/proj?x=1", "isDefault": true},
                    {"projectId": "proj-good", "isDefault": false}
                ]
            }
        ]
    });
    let picked = pick_org_and_project(&payload).expect("should select safe fallback");
    assert_eq!(picked.organization_id, "org-good");
    assert_eq!(picked.project_id, "proj-good");
}
