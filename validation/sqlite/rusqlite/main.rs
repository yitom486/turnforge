use rusqlite::{Connection, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

#[path = "../workload.rs"]
mod workload;
use workload::*;

type Db = Connection;

async fn open(path: &Path) -> (Db, String) {
    let db = Db::open(path).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.set_prepared_statement_cache_capacity(16);
    db.execute_batch(SETUP).unwrap();
    let info = db.query_row(INFO, [], |r| r.get(0)).unwrap();
    (db, info)
}

fn execute(db: &mut Db, id: i64, write: bool) {
    if write {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let changed = tx.prepare_cached(WRITE).unwrap().execute([id]).unwrap();
        assert_eq!(changed, 1);
        tx.commit().unwrap();
    } else {
        let value: String = db
            .prepare_cached(READ)
            .unwrap()
            .query_row([id], |r| r.get(0))
            .unwrap();
        assert_eq!(value.len(), 256);
    }
}

async fn request(db: &Shared, id: i64, write: bool) {
    #[cfg(feature = "blocking")]
    {
        let mut guard = db.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || execute(&mut guard, id, write))
            .await
            .unwrap();
    }
    #[cfg(not(feature = "blocking"))]
    execute(&mut *db.lock().await, id, write);
}

async fn count(db: &mut Db) -> i64 {
    db.query_row(COUNT, [], |r| r.get(0)).unwrap()
}

fn main() {
    workload::run()
}
