use super::*;
use axum::body::to_bytes;
use openproxy_types::CoreError;

#[tokio::test]
async fn core_err_masks_database_and_internal_errors() {
    let db_resp = core_err(
        "quota_status",
        StatusCode::INTERNAL_SERVER_ERROR,
        "quota_status_failed",
        CoreError::Database {
            message: "sqlite error: no such table: internal_secret_table".into(),
            source: None,
        },
    );
    assert_eq!(db_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let db_body = to_bytes(db_resp.into_body(), usize::MAX).await.unwrap();
    let db_json: serde_json::Value = serde_json::from_slice(&db_body).unwrap();
    assert_eq!(db_json["error"]["code"], "quota_status_failed");
    assert_eq!(db_json["error"]["message"], "Internal server error");

    let int_resp = core_err(
        "list_orders",
        StatusCode::INTERNAL_SERVER_ERROR,
        "orders_failed",
        CoreError::Internal("db file /root/openproxy.db locked".into()),
    );
    let int_body = to_bytes(int_resp.into_body(), usize::MAX).await.unwrap();
    let int_json: serde_json::Value = serde_json::from_slice(&int_body).unwrap();
    assert_eq!(int_json["error"]["code"], "orders_failed");
    assert_eq!(int_json["error"]["message"], "Internal server error");
}

#[tokio::test]
async fn core_err_keeps_sanitized_validation_message() {
    let resp = core_err(
        "create_tier",
        StatusCode::BAD_REQUEST,
        "tier_failed",
        CoreError::Validation("tier name already exists".into()),
    );
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"]["code"], "tier_failed");
    assert_eq!(
        json["error"]["message"],
        "validation: tier name already exists"
    );
}
