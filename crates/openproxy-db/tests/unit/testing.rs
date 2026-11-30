use super::*;

#[test]
fn test_fresh_pool_creates_isolated_db_with_migrations() {
    let (pool, path) = fresh_pool();
    assert!(path.exists());
    let writer = pool.writer();
    let count: i64 = writer
        .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
        .expect("query schema_migrations");
    assert!(count > 0, "migrations should be applied");
}

#[test]
fn test_fresh_pool_with_prefix() {
    let (_pool, path) = fresh_pool_with_prefix("custom-prefix");
    assert!(path.exists());
    assert!(path.to_string_lossy().contains("custom-prefix"));
}

#[test]
fn test_fresh_pool_only() {
    let pool = fresh_pool_only();
    assert!(pool.path().exists());
}
