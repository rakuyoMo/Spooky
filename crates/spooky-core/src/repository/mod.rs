//! 本机仓库识别、Git 版本校验、嵌套仓库发现与仓库概况只读服务。

#![allow(clippy::result_large_err)]

pub mod local;
pub mod nested;
pub mod summary;

#[cfg(test)]
mod tests;

pub use local::{
    GitVersion, LocalRepository, ProbedGitProgram, RepositoryOpenError, absolute_git_dir,
    is_local_absolute_path, local_git_version, open_local_repository, probe_git_program,
};
pub use nested::{NestedRepository, NestedRepositoryError, list_nested_repositories};
pub use summary::{
    RepositorySummary, RepositorySummaryCommit, RepositorySummaryError, RepositorySummaryIdentity,
    parse_summary_commit, parse_summary_identity, repository_description, repository_summary,
    set_repository_description,
};
