//! Platform probing and metric collectors. OS-specific code sits behind `cfg(target_os)`.

pub mod checks;
pub mod env;
pub mod platform;
pub mod preflight;
pub mod sensors;
pub mod tree;

use std::io;

use tb_core::Sample;

/// A source of measurements. Each collector fills in the fields it knows about.
pub trait Collector {
    fn collect(&mut self, sample: &mut Sample) -> io::Result<()>;
}
