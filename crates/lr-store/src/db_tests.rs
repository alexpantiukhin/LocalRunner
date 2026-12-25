use crate::db::{read, Db};
use crate::schema;
use rusqlite::Connection;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

fn count(c: &Connection) -> i64 {
    c.query_row("SELECT count(*) FROM t", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn queries_inside_read_see_one_snapshot_even_when_another_connection_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let reader = Connection::open(&path).unwrap();
    reader
        .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t (a INTEGER);")
        .unwrap();
    let writer = Connection::open(&path).unwrap();
    let (first, second) = read(&reader, |c| {
        let first = count(c);
        writer.execute("INSERT INTO t VALUES (1)", []).unwrap();
        Ok((first, count(c)))
    })
    .unwrap_or_else(|_| panic!("read failed"));
    assert_eq!((first, second), (0, 0));
    assert_eq!(count(&reader), 1);
}

#[test]
fn without_read_a_second_query_sees_the_concurrent_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let reader = Connection::open(&path).unwrap();
    reader
        .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t (a INTEGER);")
        .unwrap();
    let writer = Connection::open(&path).unwrap();
    let first = count(&reader);
    writer.execute("INSERT INTO t VALUES (1)", []).unwrap();
    assert_eq!((first, count(&reader)), (0, 1));
}

async fn pending<F: Future>(f: &mut Pin<Box<F>>) -> bool {
    std::future::poll_fn(|cx| Poll::Ready(f.as_mut().poll(cx).is_pending())).await
}

#[tokio::test]
async fn released_resolves_only_after_the_last_store_call_let_the_connection_go() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    let db = Arc::new(Db::open(&path, &schema::HUB, true).unwrap());
    let mut released = Box::pin(db.released());
    let (started_tx, started) = tokio::sync::oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let caller = tokio::spawn({
        let db = db.clone();
        async move {
            db.run(move |_| {
                started_tx.send(()).unwrap();
                let _ = hold.recv();
                Ok(())
            })
            .await
        }
    });
    started.await.unwrap();
    assert!(pending(&mut released).await, "the store is still held");
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    drop(db);
    assert!(
        pending(&mut released).await,
        "the call of the aborted caller still holds the connection"
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(60), released)
        .await
        .expect("released");
    assert!(
        !dir.path().join("hub.db-wal").exists(),
        "the connection closed before released resolved"
    );
}
