//! The blocking gate bounds how many blocking jobs run at the same time.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use arxide::db::BlockingGate;
use arxide::error::{AppError, Result};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking_gate_bounds_concurrency() {
    let gate = Arc::new(BlockingGate::new(2));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for index in 0..6i64 {
        let gate = Arc::clone(&gate);
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        handles.push(tokio::spawn(async move {
            gate.run(move || {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(20));
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(index * 2)
            })
            .await
        }));
    }

    let mut results = Vec::new();
    for handle in handles {
        results.push(handle.await.expect("task joined").expect("gate run"));
    }

    assert_eq!(results, vec![0, 2, 4, 6, 8, 10]);
    assert!(peak.load(Ordering::SeqCst) <= 2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn blocking_gate_propagates_errors() {
    let gate = BlockingGate::new(1);
    let err = gate
        .run(|| -> Result<()> { Err(AppError::internal("boom")) })
        .await
        .expect_err("the closure error must reach the caller");
    assert_eq!(err.code(), "internal_error");

    let value = gate.run(|| Ok(7i64)).await.expect("gate run");
    assert_eq!(value, 7);
}
