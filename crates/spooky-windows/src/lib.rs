//! Spooky 的 Windows 宿主机平台适配层，实现无头核心引擎定义的全部平台端口契约。

pub mod credentials;
pub mod environment;
pub mod external_tools;
pub mod filesystem;
pub mod interaction;
pub mod mount;
pub mod script_runner;
pub mod terminal;
pub mod trash;
