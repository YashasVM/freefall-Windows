//! Shared core of the Powerdive and Linux clients.
//!
//! Everything here is OS-neutral and runs on any machine: the wire protocol,
//! the session, the command grammar and event planning, the safety and
//! privacy rules, and fake OS backends. The `powerdive-windows` and
//! `powerdive-linux` crates add the real capture, accessibility and input
//! backends behind the traits in [`backend`].

pub mod backend;
pub mod draw;
pub mod fakes;
pub mod lines;
pub mod media;
pub mod plan;
pub mod privacy;
pub mod protocol;
pub mod runner;
pub mod safety;
pub mod session;
pub mod transport;

pub use session::{Client, ClientConfig};
