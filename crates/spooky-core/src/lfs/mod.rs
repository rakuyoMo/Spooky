//! 跨平台 Git LFS 服务与指针解析核心模块。

#![allow(clippy::result_large_err)]

pub mod pointer;
pub mod service;

#[cfg(test)]
mod tests;

pub use pointer::{
    DiffLfsPointers, LFS_MAX_BYTE_COUNT, LFS_VERSION_LINE, LfsPointer, is_valid_lfs_oid,
    parse_diff_lfs_pointers, parse_lfs_pointer, parse_lfs_pointer_lines,
};
pub use service::{
    FILTER_PATTERN, LfsServiceError, LfsStatus, MINIMUM_VERSION, fetch, first_line, install,
    is_enabled, is_installed_locally, is_supported_version, pull, push, status, track, track_files,
    undo_install, untrack, update,
};
