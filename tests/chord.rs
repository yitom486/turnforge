#![cfg(feature = "chord")]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{
    broadcast::error::{RecvError, TryRecvError},
    oneshot,
};
use turnforge::{
    CancellationToken,
    chord::{Error, Host},
};

type Session = Host<u32, &'static str, u32, (u32, u32)>;

fn session(owner: u32) -> Session {
    Host::new(0, 2, move |request, _| async move { (owner, request) }).unwrap()
}

#[tokio::test]
async fn references_cannot_switch_sessions_even_with_identical_request_ids() {
    let a = session(1);
    let b = session(2);
    let a_ref = a.reference();
    let b_ref = b.reference();
    let mut events = a_ref.subscribe().unwrap();
    let mut other = b_ref.subscribe().unwrap();
    let mut state = b_ref.watch().unwrap();
    a.set_state(8);
    assert_eq!(a.emit("a"), 1);
    assert_eq!(events.recv().await, Ok("a"));
    assert_eq!(other.try_recv(), Err(TryRecvError::Empty));
    assert!(!state.has_changed().unwrap());
    assert_eq!(*state.borrow_and_update(), 0);
    let token = CancellationToken::default();
    assert_eq!(a_ref.call(3, &token).await, Ok((1, 3)));
    assert_eq!(b_ref.call(3, &token).await, Ok((2, 3)));
    drop(a);
    let replacement = session(1);
    assert_eq!(a_ref.call(3, &token).await, Err(Error::Closed));
    assert!(matches!(a_ref.watch(), Err(Error::Closed)));
    assert!(matches!(a_ref.subscribe(), Err(Error::Closed)));
    assert_eq!(events.recv().await, Err(RecvError::Closed));
    assert_eq!(replacement.reference().call(3, &token).await, Ok((1, 3)));
    assert!(!token.is_cancelled());
}

#[tokio::test]
async fn late_watchers_get_the_latest_snapshot_and_event_loss_is_visible() {
    let host = session(7);
    host.set_state(1);
    assert_eq!(host.emit("unobserved"), 0);
    let client = host.reference();
    let mut state = client.watch().unwrap();
    assert_eq!(*state.borrow_and_update(), 1);
    let mut fast = client.subscribe().unwrap();
    let mut slow = client.clone().subscribe().unwrap();
    assert_eq!(slow.try_recv(), Err(TryRecvError::Empty));
    for (i, event) in ["a", "b", "c"].into_iter().enumerate() {
        host.set_state(i as u32 + 2);
        assert_eq!(host.emit(event), 2);
        assert_eq!(fast.recv().await, Ok(event));
    }
    assert_eq!(slow.recv().await, Err(RecvError::Lagged(1)));
    assert_eq!(slow.recv().await, Ok("b"));
    state.changed().await.unwrap();
    assert_eq!(*state.borrow_and_update(), 4);
    drop(host);
    assert!(state.changed().await.is_err());
}

#[tokio::test]
async fn cancelled_before_dispatch_does_not_call_handler() {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let host = Host::<(), (), (), ()>::new((), 1, move |_, _| {
        seen.fetch_add(1, Ordering::Relaxed);
        async {}
    })
    .unwrap();
    let token = CancellationToken::default();
    token.cancel();
    assert_eq!(
        host.reference().call((), &token).await,
        Err(Error::Cancelled)
    );
    assert_eq!(count.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn cancellation_is_scoped_and_does_not_replace_a_late_reply() {
    let host = Host::<(), (), oneshot::Sender<()>, _>::new((), 1, |started, child| async move {
        let wake = Arc::new(tokio::sync::Notify::new());
        let signal = wake.clone();
        let _registration = child.register(move || signal.notify_one());
        started.send(()).unwrap();
        wake.notified().await;
        "confirmed"
    })
    .unwrap();
    let run = |cancel: CancellationToken| {
        let client = host.reference();
        let (started, ready) = oneshot::channel();
        let task = tokio::spawn(async move { client.call(started, &cancel).await });
        (ready, task)
    };
    let first = CancellationToken::default();
    let second = CancellationToken::default();
    let (a_ready, a) = run(first.clone());
    let (b_ready, b) = run(second.clone());
    a_ready.await.unwrap();
    b_ready.await.unwrap();
    first.cancel();
    assert_eq!(a.await.unwrap(), Ok("confirmed"));
    assert!(!b.is_finished());
    drop(host);
    assert_eq!(b.await.unwrap(), Ok("confirmed"));
    assert!(!second.is_cancelled());
}

#[test]
fn reject_invalid_capacity_without_panicking() {
    for capacity in [0, usize::MAX] {
        assert!(matches!(
            Session::new(0, capacity, |_, _| async { (0, 0) }),
            Err(Error::InvalidCapacity)
        ));
    }
}

#[tokio::test]
async fn dropping_one_call_cancels_only_its_in_flight_work() {
    let host = Host::<(), (), oneshot::Sender<CancellationToken>, ()>::new(
        (),
        1,
        |started, child| async move {
            assert!(started.send(child).is_ok());
            std::future::pending().await
        },
    )
    .unwrap();
    let parent = CancellationToken::default();
    let start = || {
        let client = host.reference();
        let cancel = parent.clone();
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(async move { client.call(tx, &cancel).await });
        (task, rx)
    };
    let (first, a) = start();
    let (second, b) = start();
    let (a, b) = (a.await.unwrap(), b.await.unwrap());
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    assert!(a.is_cancelled());
    assert!(!b.is_cancelled());
    assert!(!parent.is_cancelled());
    drop(host);
    assert!(b.is_cancelled());
    second.abort();
    assert!(second.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn completed_calls_release_cancellation_links_without_cancelling_the_reply() {
    let host = Host::<(), (), (), _>::new((), 1, |(), child| async move { child }).unwrap();
    let parent = CancellationToken::default();
    let child = host.reference().call((), &parent).await.unwrap();
    drop(host);
    parent.cancel();
    assert!(!child.is_cancelled());
}

#[tokio::test]
async fn read_only_views_keep_final_state_without_keeping_authority_alive() {
    let host = session(1);
    let mut first = host.observer();
    let mut second = first.clone();
    let mut slow = first.subscribe().unwrap();
    let reference = host.reference();
    for i in 1..=3 {
        host.set_state(i);
        host.emit("tick");
    }
    assert_eq!(slow.recv().await, Err(RecvError::Lagged(1)));
    assert_eq!(first.snapshot(), 3);
    assert_eq!(first.changed().await, Ok(3));
    drop(host);
    assert_eq!(second.changed().await, Ok(3));
    assert_eq!(second.changed().await, Err(Error::Closed));
    assert_eq!(first.snapshot(), 3);
    assert!(matches!(first.subscribe(), Err(Error::Closed)));
    assert_eq!(
        reference.call(0, &CancellationToken::default()).await,
        Err(Error::Closed)
    );
}
