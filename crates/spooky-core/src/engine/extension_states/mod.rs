//! 扩展视图状态机：储藏、引用日志、子模块、工作树与嵌套仓库无头引擎。

pub mod nested_repository_state;
pub mod reflog_state;
pub mod stash_state;
pub mod submodule_state;
pub mod worktree_state;

pub use nested_repository_state::{
    NestedRepositoryRefreshOutcome, NestedRepositoryRefreshTicket, NestedRepositoryStateEngine,
    NestedRepositoryStateSnapshot, PreparedNestedRepositoryRefresh,
};
pub use reflog_state::{
    CompactReflogStore, PreparedReflogPage, REFLOG_PAGE_SIZE, ReflogNextPageOutcome,
    ReflogPageOutcome, ReflogPageTicket, ReflogStateEngine, ReflogStateSnapshot,
};
pub use stash_state::{
    PreparedStashChanges, PreparedStashDiff, PreparedStashRefresh, StashChangesOutcome,
    StashChangesTicket, StashDiffFailOutcome, StashDiffOutcome, StashDiffTicket,
    StashRefreshOutcome, StashRefreshTicket, StashSelectionId, StashStateEngine,
    StashStateSnapshot, stash_selection_after_refresh,
};
pub use submodule_state::{
    PreparedSubmoduleRefresh, SubmoduleRefreshOutcome, SubmoduleRefreshTicket,
    SubmoduleStateEngine, SubmoduleStateSnapshot,
};
pub use worktree_state::{
    PreparedWorktreeRefresh, WorktreeRefreshOutcome, WorktreeRefreshTicket, WorktreeStateEngine,
    WorktreeStateSnapshot, worktrees_others_of,
};

/// 轻量标量状态变更回调（参数为最新修订号与当前条目数量）。
pub type ExtensionStateEventSink = std::sync::Arc<dyn Fn(u64, usize) + Send + Sync>;
