use sqlx::{ConnectOptions, Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::path::Path;
use std::time::Duration;

#[path = "../workload.rs"]
mod workload;
use workload::*;

type Db = SqliteConnection;

async fn open(path: &Path) -> (Db, String) {
    let mut db = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .busy_timeout(Duration::from_secs(5))
        .statement_cache_capacity(16)
        .connect()
        .await
        .unwrap();
    sqlx::raw_sql(SETUP).execute(&mut db).await.unwrap();
    let info = sqlx::query_scalar(INFO).fetch_one(&mut db).await.unwrap();
    (db, info)
}

async fn request(db: &Shared, id: i64, write: bool) {
    let mut db = db.lock().await;
    if write {
        let mut tx = db.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let result = sqlx::query(WRITE).bind(id).execute(&mut *tx).await.unwrap();
        assert_eq!(result.rows_affected(), 1);
        tx.commit().await.unwrap();
    } else {
        let value: String = sqlx::query_scalar(READ)
            .bind(id)
            .fetch_one(&mut *db)
            .await
            .unwrap();
        assert_eq!(value.len(), 256);
    }
}

async fn count(db: &mut Db) -> i64 {
    sqlx::query_scalar(COUNT).fetch_one(db).await.unwrap()
}

fn main() {
    workload::run()
}
