//! Hand-written DNS message parser and serializer, following RFC 1035.
//!
//! This crate does no I/O: it turns bytes into a [`Message`] and back.
//! Every input is treated as untrusted, so parsing returns an [`Error`]
//! instead of panicking, whatever the bytes are.

// Parsing untrusted network input must never panic. Tests may.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )
)]

mod header;
mod message;
mod name;
mod record;
mod wire;

pub use header::{Header, rcode};
pub use message::{Message, Question};
pub use name::Name;
pub use record::{RData, Record, class, rtype};

/// Everything that can go wrong while parsing or serializing a message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("message ended unexpectedly")]
    Truncated,
    #[error("label is longer than 63 bytes")]
    LabelTooLong,
    #[error("name is longer than 255 bytes")]
    NameTooLong,
    #[error("name contains an empty label")]
    EmptyLabel,
    #[error("unsupported label type {0:#04x}")]
    BadLabelType(u8),
    #[error("compression pointer does not point backwards")]
    BadPointer,
    #[error("record data length does not match its contents")]
    RdataLength,
    #[error("record data is longer than 65535 bytes")]
    RdataTooLong,
    #[error("TXT string is longer than 255 bytes")]
    TxtTooLong,
    #[error("section has more than 65535 entries")]
    TooManyEntries,
}
