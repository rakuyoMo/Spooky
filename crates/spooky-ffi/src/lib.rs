//! Spooky 的 UniFFI 静态库桥接层。

uniffi::setup_scaffolding!();

pub mod callback;
pub mod configuration;
pub mod files;
pub mod foundation;
pub mod git;
pub mod process;
pub mod runtime;
pub mod ssh;
pub mod working_copy;

pub use callback::*;
pub use configuration::*;
pub use files::*;
pub use foundation::*;
pub use git::*;
pub use process::*;
pub use runtime::*;
pub use ssh::*;
pub use working_copy::*;
