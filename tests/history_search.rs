#![cfg(feature = "sqlite")]

use rusqlite::Connection;
use turnforge::{Channel, Error, Harness, Key, Start};

fn old_store(path: &std::path::Path) -> Connection {
    let db = Connection::open(path).unwrap();
    for sql in [
        include_str!("../src/migrations/001.sql"),
        include_str!("../src/migrations/002.sql"),
        include_str!("../src/migrations/003.sql"),
        include_str!("../src/migrations/004.sql"),
        include_str!("../src/migrations/005.sql"),
        include_str!("../src/migrations/006.sql"),
        include_str!("../src/migrations/007.sql"),
        include_str!("../src/migrations/008.sql"),
        include_str!("../src/migrations/009.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
    db
}

#[test]
fn migrates_legacy_text_and_tracks_only_completed_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.sqlite");
    let db = old_store(&path);
    db.execute_batch(r#"
        INSERT INTO sessions(id,workspace,principal,channel,name,runtime) VALUES
        (1,'project','local','topic','legacy','agent'),(2,'other','local','topic','b','agent'),
        (3,'project','other','topic','c','agent'),(4,'project','local','main','d','agent');
        INSERT INTO turns(session,request,input,phase,output) VALUES
        (1,'first','hello','done','ok'),(1,'lost','查找关键词','abandoned',NULL),
        (1,'second','问候','done','查找关键词 a"b OR C%_'),
        (1,'third','查找关键词','done','另一个'),
        (2,'s','查找关键词','done','ok'),(3,'s','查找关键词','done','ok'),(4,'s','查找关键词','done','ok');
    "#).unwrap();
    let mut h = Harness::open(&path).unwrap();
    let search = |h: &Harness, q: &str| {
        h.search_history("project", "local", Channel::Topic, q)
            .unwrap()
    };
    for q in ["找关键词", "查", "关键", "a\"B OR c%_", "%_", "OR", "OR C"] {
        let hits = search(&h, q);
        assert_eq!(hits.len(), 1, "{q}");
        assert_eq!(hits[0].name, "legacy");
        assert_eq!(hits[0].ordinal, 2);
    }
    assert!(search(&h, "hello OR ok").is_empty());
    assert!(matches!(
        h.search_history("project", "local", Channel::Topic, ""),
        Err(Error::Invalid)
    ));
    let key = Key::new("project", "local", Channel::Topic, "legacy");
    assert_eq!(h.history(&key).unwrap().len(), 3);
    let Start::Ready { ticket, .. } = h.begin(&key, "agent", "new", "待处理请求").unwrap()
    else {
        panic!()
    };
    h.bind(&ticket, "thread").unwrap();
    assert!(search(&h, "待处理").is_empty());
    h.complete(&ticket, "回复已送达").unwrap();
    assert_eq!(search(&h, "待处理")[0].ordinal, 4);
    assert_eq!(search(&h, "已送达")[0].ordinal, 4);
    db.execute_batch("UPDATE turns SET output='替换内容' WHERE request='new'")
        .unwrap();
    assert!(search(&h, "已送达").is_empty());
    assert_eq!(search(&h, "替换内容").len(), 1);
    db.execute_batch("DELETE FROM turns WHERE request='new'")
        .unwrap();
    assert!(search(&h, "待处理").is_empty());
    db.execute_batch("INSERT INTO turn_fts(turn_fts,rank) VALUES('integrity-check',1)")
        .unwrap();
}

#[test]
fn scoped_lookup_across_five_hundred_conversations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    old_store(&path)
        .execute_batch(
            "
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<500)
        INSERT INTO sessions(id,workspace,principal,channel,name,runtime)
        SELECT i,'p','local','topic','topic-'||i,'agent' FROM n;
        WITH RECURSIVE n(j) AS (VALUES(1) UNION ALL SELECT j+1 FROM n WHERE j<10)
        INSERT INTO turns(session,request,input,phase,output)
        SELECT s.id,'r'||j,'检查文件及工作区 '||s.id,'done',
         CASE WHEN j=7 AND s.id%10=0 THEN '只在第五十组出现的搜索词'
              ELSE '常规回复 内容测试 Rust fn main() {}' END
        FROM sessions s CROSS JOIN n;
    ",
        )
        .unwrap();
    let h = Harness::open(&path).unwrap();
    for (query, count) in [("搜索词", 50), ("检查文件", 500), ("搜索", 50)] {
        let mut times = Vec::new();
        for _ in 0..40 {
            let start = std::time::Instant::now();
            let hits = h
                .search_history("p", "local", Channel::Topic, query)
                .unwrap();
            times.push(start.elapsed());
            assert_eq!(hits.len(), count);
            assert!(
                hits.iter()
                    .all(|h| h.ordinal == if count == 50 { 7 } else { 1 })
            );
        }
        times.sort();
        eprintln!("{query} P50 {:?} P95 {:?}", times[19], times[37]);
    }
}

#[test]
fn timeline_insert_failure_rolls_back_receipt_and_fts() {
    use turnforge::{TurnPart, TurnParts};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollback.sqlite");
    let key = Key::new("project", "local", Channel::Topic, "one");
    let mut h = Harness::open(&path).unwrap();
    let Start::Ready { ticket, .. } = h.begin(&key, "agent", "q", "rollback").unwrap() else {
        panic!()
    };
    h.bind(&ticket, "thread").unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER simulate_error BEFORE INSERT ON turn_parts BEGIN SELECT RAISE(ABORT,'failure'); END;").unwrap();
    let parts = TurnParts {
        items: vec![TurnPart::Summary {
            text: "summary".into(),
        }],
        ..Default::default()
    };
    assert!(h.complete_with_parts(&ticket, "result", &parts).is_err());
    assert!(h.history(&key).unwrap().is_empty());
    assert!(
        h.search_history("project", "local", Channel::Topic, "rollback")
            .unwrap()
            .is_empty()
    );
    assert!(h.pending(&key).unwrap().unwrap().dispatched);
    db.execute_batch("DROP TRIGGER simulate_error").unwrap();
    h.complete_with_parts(&ticket, "result", &parts).unwrap();
    assert_eq!(h.turn_parts(&key, &["q"]).unwrap()["q"], parts);
}
