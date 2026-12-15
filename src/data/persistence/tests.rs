use super::{ORDINARY_CAPACITY, PersistenceKey, PersistenceWorker};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::mpsc::{self, sync_channel};

#[test]
fn flush_waits_for_ordered_jobs_and_reports_failures() {
    let worker = PersistenceWorker::spawn("persistence-test").unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let first = seen.clone();
    worker
        .handle()
        .enqueue(move || {
            first.lock().push(1);
            Ok(())
        })
        .unwrap();
    let second = seen.clone();
    worker
        .handle()
        .enqueue(move || {
            second.lock().push(2);
            Err(anyhow::anyhow!("expected failure"))
        })
        .unwrap();
    assert_eq!(worker.flush().unwrap(), ["expected failure"]);
    assert_eq!(*seen.lock(), vec![1, 2]);
}

#[test]
fn background_failure_is_reported_once_across_take_and_flush() {
    let worker = PersistenceWorker::spawn("persistence-report-once-test").unwrap();
    for _ in 0..3 {
        worker
            .handle()
            .enqueue(|| Err(anyhow::anyhow!("disk full")))
            .unwrap();
    }
    let (done_tx, done_rx) = mpsc::channel();
    worker
        .handle()
        .enqueue(move || {
            done_tx.send(()).unwrap();
            Ok(())
        })
        .unwrap();
    done_rx.recv().unwrap();

    // 主循环每帧都会问一次：同一批失败只交出一次，否则日志与退出报告会被刷屏。
    assert_eq!(worker.take_unreported_error().as_deref(), Some("disk full"));
    assert_eq!(worker.take_unreported_error(), None);
    // 已经报告过的失败不再由退出时的 flush 重复报告。
    assert!(worker.flush().unwrap().is_empty());
}

#[test]
fn keyed_updates_keep_latest_value_and_move_to_tail() {
    let worker = PersistenceWorker::spawn("persistence-keyed-test").unwrap();
    let (gate_tx, gate_rx) = sync_channel(0);
    let (started_tx, started_rx) = mpsc::channel();
    let events = Arc::new(Mutex::new(Vec::new()));
    let first_events = events.clone();
    worker
        .handle()
        .enqueue(move || {
            started_tx.send(()).unwrap();
            gate_rx.recv().unwrap();
            first_events.lock().push("ordinary".to_string());
            Ok(())
        })
        .unwrap();
    started_rx.recv().unwrap();

    let config = events.clone();
    worker
        .enqueue_latest(PersistenceKey::Config, move || {
            config.lock().push("config:old".to_string());
            Ok(())
        })
        .unwrap();
    let session = events.clone();
    worker
        .enqueue_latest(PersistenceKey::Session, move || {
            session.lock().push("session".to_string());
            Ok(())
        })
        .unwrap();
    let config = events.clone();
    worker
        .enqueue_latest(PersistenceKey::Config, move || {
            config.lock().push("config:new".to_string());
            Ok(())
        })
        .unwrap();

    gate_tx.send(()).unwrap();
    assert!(worker.flush().unwrap().is_empty());
    assert_eq!(*events.lock(), vec!["ordinary", "session", "config:new"]);
}

#[test]
fn flush_does_not_merge_keyed_updates_across_barrier() {
    let worker = PersistenceWorker::spawn("persistence-barrier-test").unwrap();
    let (gate_tx, gate_rx) = sync_channel(0);
    let (started_tx, started_rx) = mpsc::channel();
    let events = Arc::new(Mutex::new(Vec::new()));
    let first_events = events.clone();
    worker
        .handle()
        .enqueue(move || {
            started_tx.send(()).unwrap();
            gate_rx.recv().unwrap();
            first_events.lock().push("ordinary".to_string());
            Ok(())
        })
        .unwrap();
    started_rx.recv().unwrap();

    let old = events.clone();
    worker
        .enqueue_latest(PersistenceKey::Config, move || {
            old.lock().push("config:before".to_string());
            Err(anyhow::anyhow!("before"))
        })
        .unwrap();

    std::thread::scope(|scope| {
        let flush = scope.spawn(|| worker.flush());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let barrier_queued = loop {
            let queued = {
                let state = worker.shared.state.lock();
                state
                    .queue
                    .iter()
                    .any(|item| matches!(item, super::Item::Flush { .. }))
            };
            if queued {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        if !barrier_queued {
            gate_tx.send(()).unwrap();
            let _ = flush.join();
            panic!("flush barrier was not admitted");
        }

        let new = events.clone();
        worker
            .enqueue_latest(PersistenceKey::Config, move || {
                new.lock().push("config:after".to_string());
                Err(anyhow::anyhow!("after"))
            })
            .unwrap();
        gate_tx.send(()).unwrap();
        assert_eq!(flush.join().unwrap().unwrap(), ["before"]);
    });

    assert_eq!(worker.flush().unwrap(), ["after"]);
    assert_eq!(
        *events.lock(),
        vec!["ordinary", "config:before", "config:after"]
    );
}

#[test]
fn ordinary_queue_is_bounded_and_rejected_job_is_dropped() {
    let worker = PersistenceWorker::spawn("persistence-capacity-test").unwrap();
    let (gate_tx, gate_rx) = sync_channel(0);
    let (started_tx, started_rx) = mpsc::channel();
    worker
        .handle()
        .enqueue(move || {
            started_tx.send(()).unwrap();
            gate_rx.recv().unwrap();
            Ok(())
        })
        .unwrap();
    started_rx.recv().unwrap();
    for _ in 0..ORDINARY_CAPACITY {
        worker.handle().enqueue(|| Ok(())).unwrap();
    }
    let payload = Arc::new(());
    let payload_weak = Arc::downgrade(&payload);
    let error = worker
        .handle()
        .enqueue(move || {
            drop(payload);
            Ok(())
        })
        .unwrap_err();
    assert!(error.to_string().contains("ordinary queue full"));
    assert!(payload_weak.upgrade().is_none());
    gate_tx.send(()).unwrap();
}

#[test]
fn multiple_save_failures_survive_a_single_flush_and_are_not_repeated() {
    let worker = PersistenceWorker::spawn("persistence-distinct").unwrap();
    worker
        .handle()
        .enqueue(|| Err(anyhow::anyhow!("cover")))
        .unwrap();
    worker
        .handle()
        .enqueue(|| Err(anyhow::anyhow!("cover")))
        .unwrap();
    worker
        .enqueue_latest(PersistenceKey::Session, || Err(anyhow::anyhow!("denied")))
        .unwrap();
    worker
        .enqueue_latest(PersistenceKey::Config, || Err(anyhow::anyhow!("denied")))
        .unwrap();
    worker
        .handle()
        .enqueue(|| Err(anyhow::anyhow!("storage")))
        .unwrap();
    let (tx, rx) = mpsc::channel();
    worker
        .handle()
        .enqueue(move || {
            tx.send(()).unwrap();
            Ok(())
        })
        .unwrap();
    rx.recv().unwrap();
    assert_eq!(worker.take_unreported_error().as_deref(), Some("cover"));
    // 会话和配置各失败一次，退出报告应把同文案计为两次，而不是拼成一条。
    assert_eq!(worker.flush().unwrap(), ["denied", "denied", "storage"]);
    assert!(worker.take_unreported_error().is_none());
    assert!(worker.flush().unwrap().is_empty());
}

#[test]
fn cloned_handle_rejects_after_shutdown() {
    let worker = PersistenceWorker::spawn("persistence-shutdown-test").unwrap();
    let handle = worker.handle();
    drop(worker);
    assert!(handle.enqueue(|| Ok(())).is_err());
}
