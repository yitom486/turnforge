#[path = "../../fixture.rs"]
mod fixture;
use turnforge::{Channel, Error, Harness, Key, Start, State};

fn main() {
    let phase = fixture::phase();
    let mut db = Harness::open("state.sqlite").unwrap();
    let key = Key::new("test", "account", Channel::Topic, "thread");
    let request = "request";
    let begin = |db: &mut Harness, id: &str| db.begin(&key, "runtime", id, fixture::input());
    if phase == "changed" {
        assert!(matches!(begin(&mut db, request), Err(Error::Conflict)));
        std::process::exit(11);
    }
    if let Some(pending) = db.pending(&key).unwrap() {
        assert!(pending.dispatched);
        assert_eq!(pending.request, request);
        assert!(matches!(begin(&mut db, request), Err(Error::Pending)));
        if phase == "restart" {
            std::process::exit(10)
        }
        assert_eq!(phase, "reconcile");
        if fixture::applied(request) {
            db.complete(&pending.ticket, "receipt-42").unwrap();
        } else {
            // Only the fixture can prove the worker stopped and no write occurred.
            db.abandon(&pending.ticket).unwrap();
            assert!(matches!(begin(&mut db, request), Err(Error::Abandoned)));
        }
    }
    let id = if db.status(&key, request).unwrap() == Some(State::Abandoned) {
        "approved-replacement"
    } else {
        request
    };
    let receipt = match begin(&mut db, id).unwrap() {
        Start::Ready { ticket, .. } => {
            db.bind(&ticket, "native-thread").unwrap();
            let output = fixture::send(id);
            db.complete(&ticket, &output).unwrap();
            output
        }
        Start::Replay { output } => output,
    };
    fixture::committed(&receipt);
}
