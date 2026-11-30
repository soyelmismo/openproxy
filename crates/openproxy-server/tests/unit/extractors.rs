use super::*;

#[tokio::test(flavor = "current_thread")]
async fn writer_contention_does_not_block_runtime() {
    let pool = Arc::new(db::DbPool::test_pool().unwrap());
    let locked_pool = Arc::clone(&pool);
    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let lock_thread = std::thread::spawn(move || {
        let _writer = locked_pool.writer();
        locked_tx.send(()).unwrap();
        release_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
    });
    locked_rx.await.unwrap();
    let query = tokio::spawn(DbWriter(pool).run(|conn| Ok(conn.is_autocommit())));
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    })
    .await
    .unwrap();
    assert!(!query.is_finished());
    release_tx.send(()).unwrap();
    assert!(query.await.unwrap().unwrap());
    lock_thread.join().unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn read_query_runs_off_runtime_and_propagates_errors() {
    let runtime_thread = std::thread::current().id();
    let pool = Arc::new(db::DbPool::test_pool().unwrap());
    let error = DbReader(pool)
        .run(move |_| -> Result<(), ApiError> {
            assert_ne!(std::thread::current().id(), runtime_thread);
            Err(openproxy_types::CoreError::Validation("read failed".into()).into())
        })
        .await
        .unwrap_err();
    assert!(matches!(error.0, openproxy_types::CoreError::Validation(_)));
}
