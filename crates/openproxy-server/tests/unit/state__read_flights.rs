use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coalesces_overlap_but_never_retains_completed_results() {
    let flights = Arc::new(ReadFlights::default());
    let count = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..20 {
        let f = Arc::clone(&flights);
        let n = Arc::clone(&count);
        tasks.push(tokio::spawn(async move {
            f.json("tenant1:query".into(), move || {
                n.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(50));
                Ok(Json(serde_json::json!({"value":1})))
            })
            .await
            .unwrap()
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let n = Arc::clone(&count);
    flights
        .json("tenant1:query".into(), move || {
            n.fetch_add(1, Ordering::SeqCst);
            Ok(Json(2))
        })
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 2);
    flights
        .json("tenant2:query".into(), || Ok(Json(3)))
        .await
        .unwrap();
}
