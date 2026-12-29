//! A call that is started and then left alone (its future is kept and not polled) must not hold the
//! line for the store's one connection.
//!
//! An agent does exactly that: a tool that starts while the model is still writing runs in the
//! turn's own future, which stops polling it while the turn itself is written.
#![allow(clippy::unwrap_used, clippy::expect_used)] // a test asserts by unwrapping

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use adam_core::{RunId, Store};
use adam_store_sqlite::SqliteStore;
use uuid::Uuid;

/// Poll `future` one time, as a `select!` that then takes another branch does. The answer can be there already: the
/// connection's work runs on a thread of its own. Such a future is not polled again.
fn poll_once<F: Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
    let mut context = Context::from_waker(Waker::noop());
    future.poll(&mut context)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_nobody_polls_does_not_stop_the_calls_after_it() {
    let store = SqliteStore::open(":memory:").unwrap();
    store.migrate().await.unwrap();
    let id = RunId::from(Uuid::new_v4());

    for _ in 0..50 {
        let mut first = pin!(store.load_run(id));
        let mut left_alone = pin!(store.load_run(id));
        let answered = poll_once(first.as_mut());
        let _ = poll_once(left_alone.as_mut());

        match answered {
            Poll::Ready(run) => run.unwrap(),
            Poll::Pending => first.await.unwrap(),
        };
        tokio::time::timeout(Duration::from_secs(10), store.load_run(id))
            .await
            .expect("the call left alone holds the connection's line")
            .unwrap();
    }
}
