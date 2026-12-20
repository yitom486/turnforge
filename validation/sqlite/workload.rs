//! Shared workload for two separate Cargo workspaces (incompatible sqlite3 links).
use super::{Db, count, open, request};
use std::{
    io::{self, Write},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Barrier, Mutex, oneshot};

pub type Shared = Arc<Mutex<Db>>;
pub const SETUP: &str = "
PRAGMA journal_mode=DELETE;
PRAGMA synchronous=FULL;
PRAGMA foreign_keys=ON;
PRAGMA cache_size=-2048;
PRAGMA page_size=4096;
CREATE TABLE steps(id INTEGER PRIMARY KEY, rev INTEGER NOT NULL, payload TEXT NOT NULL);
WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<1024)
INSERT INTO steps SELECT n,0,hex(zeroblob(128)) FROM ids;";
pub const INFO: &str = "SELECT sqlite_version() || ',' || journal_mode || ',' || synchronous ||
    ',' || foreign_keys || ',' || cache_size || ',' || page_size || ',' || timeout
    FROM pragma_journal_mode, pragma_synchronous, pragma_foreign_keys, pragma_cache_size,
         pragma_page_size, pragma_busy_timeout";
pub const READ: &str = "SELECT payload FROM steps WHERE id=?1";
pub const WRITE: &str = "UPDATE steps SET rev=rev+1 WHERE id=?1";
pub const COUNT: &str = "SELECT sum(rev) FROM steps";

pub fn run() {
    // run.py creates a fresh directory for each measurement.
    let args: Vec<_> = std::env::args().collect();
    let workers: usize = args[1].parse().unwrap();
    let mut rt = if workers == 1 {
        tokio::runtime::Builder::new_current_thread()
    } else {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.worker_threads(workers);
        builder
    };
    rt.enable_time().build().unwrap().block_on(measure(
        args[2].parse().unwrap(),
        args[3].parse().unwrap(),
        args[4].parse().unwrap(),
    ));
}

// Measure lateness of a sleeping task, including any delay during the last request.
async fn heartbeat(mut stop: oneshot::Receiver<()>, ready: oneshot::Sender<()>) -> u128 {
    let period = Duration::from_millis(2);
    let mut next = tokio::time::Instant::now() + period;
    ready.send(()).unwrap();
    let mut worst = Duration::ZERO;
    loop {
        tokio::time::sleep_until(next).await;
        let now = tokio::time::Instant::now();
        worst = worst.max(now.saturating_duration_since(next));
        if stop.try_recv().is_ok() {
            return worst.as_micros();
        }
        next = now + period;
    }
}

async fn measure(clients: usize, n: usize, write_pct: usize) {
    let (db, info) = open(Path::new("data.sqlite")).await;
    assert!(info.ends_with(",delete,2,1,-2048,4096,5000"), "{info}");
    let db = Arc::new(Mutex::new(db));
    for i in 1..=100 {
        request(&db, i, i % 10 == 0).await;
    }
    assert_eq!(count(&mut *db.lock().await).await, 10);
    let barrier = Arc::new(Barrier::new(clients + 1));
    let mut jobs = Vec::new();
    for client in 0..clients {
        let db = db.clone();
        let start = barrier.clone();
        jobs.push(tokio::spawn(async move {
            let mut samples = Vec::with_capacity(n.div_ceil(clients));
            start.wait().await;
            for i in (client..n).step_by(clients) {
                let id = ((i * 257) % 1024 + 1) as i64;
                let write = (i * 37) % 100 < write_pct;
                let begin = Instant::now();
                request(&db, id, write).await;
                samples.push(begin.elapsed().as_nanos());
                tokio::task::yield_now().await;
            }
            samples
        }));
    }
    // For the lock test the parent acquires the write lock before giving the go-ahead.
    println!("{info}");
    io::stdout().flush().unwrap();
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "go");
    let (stop, rx) = oneshot::channel();
    let (ready, started) = oneshot::channel();
    let timer = tokio::spawn(heartbeat(rx, ready));
    started.await.unwrap();
    let mut samples = Vec::with_capacity(n);
    let start = Instant::now();
    barrier.wait().await;
    for job in jobs {
        samples.extend(job.await.unwrap());
    }
    let elapsed = start.elapsed();
    stop.send(()).unwrap();
    let late_us = timer.await.unwrap();
    assert_eq!(samples.len(), n);
    let writes = (0..n).filter(|i| i * 37 % 100 < write_pct).count();
    assert_eq!(count(&mut *db.lock().await).await, 10 + writes as i64);
    samples.sort_unstable();
    let p = |pct: usize| samples[(n * pct).div_ceil(100) - 1] as f64 / 1000.0;
    println!(
        "{:.1},{:.3},{:.3},{}",
        n as f64 / elapsed.as_secs_f64(),
        p(50),
        p(99),
        late_us
    );
}
