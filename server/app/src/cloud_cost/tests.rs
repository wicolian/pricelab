#![forbid(unsafe_code)]

use crate::{db::Db, platform::pg_tests};
use std::{sync::mpsc, time::Duration};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_cost_pg_store_first_compare_and_set_cannot_overwrite_a_concurrent_writer() {
    let Some(pg) = pg_tests::app_pool().await else {
        return;
    };
    let db = Db::pg(pg.clone(), &pg_tests::tenant()).unwrap();
    let other = Db::pg(pg, &pg_tests::tenant()).unwrap();
    let (a_ready, wait_for_a) = mpsc::channel();
    let (b_ready, wait_for_b) = mpsc::channel();
    let write = |value, ready: mpsc::Sender<()>, wait: mpsc::Receiver<()>| {
        let db = db.clone();
        tokio::task::spawn_blocking(move || {
            db.put_if(
                super::STORE,
                |seen: Option<u8>| {
                    assert!(seen.is_none());
                    ready.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                    true
                },
                &value,
            )
            .unwrap()
        })
    };
    let (a, b) = tokio::join!(
        write(1_u8, a_ready, wait_for_b),
        write(2_u8, b_ready, wait_for_a)
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_ne!(a, b);
    assert_eq!(
        db.get::<u8>(super::STORE).unwrap(),
        Some(if a { 1 } else { 2 })
    );
    assert!(other.get::<u8>(super::STORE).unwrap().is_none());
}
