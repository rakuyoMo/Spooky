//! Spooky 的 UniFFI 静态库桥接层。

uniffi::setup_scaffolding!();

pub mod working_copy;

pub use working_copy::*;
