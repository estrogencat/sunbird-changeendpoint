//! One object at a time, from Fluxer's shape to Phoenix's and back.
//!
//! Functions named `*_up` go to Fluxer, all others to Phoenix. What Phoenix
//! refuses is a wrong type, never a missing field, so a value that doesn't fit
//! is left out.

pub mod channel;
pub mod guild;
pub mod link;
pub mod message;
pub mod people;
pub mod thread;
pub mod user;
