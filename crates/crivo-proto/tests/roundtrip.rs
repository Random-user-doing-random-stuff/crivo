//! Round-trip properties: serialize -> parse gives back the same message,
//! and malformed input never panics.

mod common;

use common::Rng;
use crivo_proto::Message;

#[test]
fn generated_messages_round_trip() {
    let mut rng = Rng::new(0x5EED);
    for i in 0..20_000 {
        let m = common::message(&mut rng);
        let bytes = m.to_bytes().unwrap();
        assert_eq!(Message::parse(&bytes).as_ref(), Ok(&m), "message {i}");
    }
}

#[test]
fn serialization_is_stable() {
    // parse(to_bytes(m)) re-serializes to exactly the same bytes.
    let mut rng = Rng::new(42);
    for _ in 0..5_000 {
        let bytes = common::message(&mut rng).to_bytes().unwrap();
        let again = Message::parse(&bytes).unwrap().to_bytes().unwrap();
        assert_eq!(again, bytes);
    }
}

#[test]
fn mutated_messages_never_panic_and_round_trip_when_accepted() {
    let mut rng = Rng::new(7);
    let mut accepted = 0;
    for _ in 0..50_000 {
        let mut bytes = common::message(&mut rng).to_bytes().unwrap();
        common::mutate(&mut rng, &mut bytes);
        if let Ok(m) = Message::parse(&bytes) {
            accepted += 1;
            let reparsed = Message::parse(&m.to_bytes().unwrap()).unwrap();
            assert_eq!(reparsed, m);
        }
    }
    // Some mutations must survive parsing, or this test checks nothing.
    assert!(accepted > 1_000, "only {accepted} mutated messages parsed");
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng::new(99);
    for _ in 0..50_000 {
        let len = rng.below(600);
        let _ = Message::parse(&rng.bytes(len));
    }
}
