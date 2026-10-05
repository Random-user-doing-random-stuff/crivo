//! Parses arbitrary bytes. Any panic is a bug. When parsing succeeds, the
//! message must serialize and parse back to the same value.
//!
//! The `expect`s are the oracle here: a failure is a finding, not an error
//! to handle.

#![no_main]

use crivo_proto::Message;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(msg) = Message::parse(data) {
        let bytes = msg.to_bytes().expect("a parsed message must serialize");
        let again = Message::parse(&bytes).expect("our own output must parse");
        assert_eq!(msg, again);
    }
});
