//! 本机仓库识别、Git 版本校验与仓库概况只读服务。

#![allow(clippy::result_large_err)]

pub mod local;
pub mod summary;

#[cfg(test)]
mod tests;

pub use local::{
    GitVersion, LocalRepository, RepositoryOpenError, is_local_absolute_path, open_local_repository,
};
pub use summary::{
    RepositorySummary, RepositorySummaryCommit, RepositorySummaryError, RepositorySummaryIdentity,
    parse_summary_commit, parse_summary_identity, repository_description, repository_summary,
    set_repository_description,
};
