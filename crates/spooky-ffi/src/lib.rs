//! Spooky 的 UniFFI 静态库桥接层。

uniffi::setup_scaffolding!();

pub mod callback;
pub mod configuration;
pub mod export;
pub mod file_views;
pub mod files;
pub mod foundation;
pub mod git;
pub mod history;
pub mod lfs;
pub mod process;
pub mod references;
pub mod rewrite;
pub mod runtime;
pub mod ssh;
pub mod stash;
pub mod submodules;
pub mod svn;
pub mod sync;
pub mod undo;
pub mod working_copy;

pub use callback::*;
pub use configuration::*;
pub use export::*;
pub use file_views::*;
pub use files::*;
pub use foundation::*;
pub use git::*;
pub use history::*;
pub use lfs::*;
pub use process::*;
pub use references::*;
pub use rewrite::*;
pub use runtime::*;
pub use ssh::*;
pub use stash::*;
pub use submodules::*;
pub use svn::*;
pub use sync::*;
pub use undo::*;
pub use working_copy::*;
