//! Core of the Open Nexys toolchain.
//!
//! This crate knows nothing about terminals or windows: it models a project
//! (VHDL sources + a UCF file targeting the Nexys 2), performs fast sanity
//! checks before handing the design to a toolchain, and drives a pluggable
//! [`backend::Backend`] that turns the design into a `.bit` file.

pub mod adept;
pub mod backend;
pub mod board;
pub mod check;
pub mod device;
pub mod diagnostics;
pub mod emulate;
pub mod examples;
pub mod flash;
pub mod ip;
pub mod layout;
pub mod pinplan;
pub mod program;
pub mod project;
pub mod rtl;
pub mod runner;
pub mod sim;
pub mod ucf;
pub mod update;
pub mod usbjtag;
pub mod util;
pub mod verilog;
pub mod vhdl;
pub mod wave;
pub mod windriver;

pub use backend::{Backend, BackendKind, BuildError, BuildEvent, BuildOutcome, BuildRequest};
pub use device::Device;
pub use diagnostics::{Diagnostic, Severity};
pub use project::Project;
pub use runner::CancelToken;
pub mod bitfile;
