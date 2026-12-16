//! Spooky 的 UniFFI 静态库桥接层。

uniffi::setup_scaffolding!();

pub mod callback;
pub mod foundation;
pub mod process;
pub mod runtime;
pub mod ssh;
pub mod working_copy;

pub use callback::*;
pub use foundation::*;
pub use process::*;
pub use runtime::*;
pub use ssh::*;
pub use working_copy::*;
