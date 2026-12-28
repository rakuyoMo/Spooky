//! 应用根容器基础、跨平台端口桥接与全局配置 / 书签 / 档案 / 主题 / 工具栏 / 活动引擎。

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::git::GitRuntime;
use crate::hosting::HostingRuntime;
use crate::references::worktrees::Worktree;
use crate::runtime::CancelToken;
use crate::ssh::SshRuntime;

pub mod activity;
pub mod auto_fetch;
pub mod bookmarks;
pub mod branches_review;
pub mod command_plan;
pub mod credentials;
pub mod diff_selection;
pub mod extension_states;
pub mod file_persistence;
pub mod file_views_state;
pub mod history_aux;
pub mod history_state;
pub mod history_suggestions;
pub mod host_aliases;
pub mod hosting_accounts;
pub mod mount_state;
pub mod operation;
pub mod ports;
pub mod profiles;
pub mod pull_requests;
pub mod repository_handle;
pub mod revision_comparison;
pub mod session_availability;
pub mod session_commit;
pub mod session_connection;
pub mod session_refresh;
pub mod settings;
pub mod staging;
pub mod storage;
pub mod themes;
pub mod toolbar;
pub mod undo;
pub mod wire;
pub mod write_queue;

#[cfg(test)]
mod baseline_and_state_tests;

#[cfg(test)]
mod branches_review_tests;

#[cfg(test)]
mod extension_states_tests;

#[cfg(test)]
mod file_views_state_tests;

#[cfg(test)]
mod history_state_tests;

#[cfg(test)]
mod history_states_tests;

#[cfg(test)]
mod host_alias_and_account_clear_tests;

#[cfg(test)]
mod hosting_accounts_consistency_tests;

#[cfg(test)]
mod hosting_accounts_rollback_tests;

#[cfg(test)]
mod pull_requests_tests;

#[cfg(test)]
mod session_part2_tests;

#[cfg(test)]
mod session_tests;

#[cfg(test)]
mod tests;

use activity::ActivityEngine;
use bookmarks::{BookmarkEngine, BookmarkWorktreesEngine, WorktreeFinishCallback, WorktreeReader};
use credentials::AccountGitCredentialsEngine;
use host_aliases::HostAliasRecordsEngine;
use hosting_accounts::{ClockFn, DefaultOAuthRenewer, HostingAccountsEngine, OAuthRenewer};
use ports::{
    EngineEventBus, InMemoryPersistence, InMemorySecretStore, PersistencePort, SecretStorePort,
};
use profiles::UserProfilesEngine;
use repository_handle::RepositoryEngineHandle;
use settings::EngineSettingsStore;
use themes::{CopyNameFormatter, TextTheme, ThemeEngine};
use toolbar::CustomToolbarButtonEngine;
use undo::{RepositoryUndoEngine, UndoHistoryRegistry};
use wire::EngineRepositoryLocation;
use write_queue::WriteQueueEngine;

/// 构建 `CoreEngine` 时的可选定制参数。
#[derive(Default)]
pub struct CoreEngineOptions {
    /// 从宿主环境读取的额外主题预设（如 macOS 上的 Xcode 主题）。
    pub additional_theme_presets: Vec<TextTheme>,

    /// 自定义主题或副本命名格式化函数。
    pub copy_name_format: Option<CopyNameFormatter>,

    /// 工作树读取结束（成功、失败或取消）时的收尾回调。
    pub worktree_on_finish: Option<WorktreeFinishCallback>,

    /// 显式覆盖主题目录；为空时默认使用 `applicationSupportDirectory/Themes`。
    pub themes_directory: Option<PathBuf>,

    /// 显式覆盖 Remote 活动归档目录；为空时不启用磁盘归档（纯内存模式）。
    pub activity_directory: Option<PathBuf>,

    /// 显式覆盖读取基准归档目录；为空时不启用磁盘归档（纯内存模式）。
    pub baselines_directory: Option<PathBuf>,

    /// 注入托管 HTTP 运行时；为空时默认构建跨平台 `HostingRuntime::new()`。
    pub hosting_runtime: Option<Arc<HostingRuntime>>,

    /// GitHub OAuth App Client ID（供默认续期器使用）。
    pub github_client_id: Option<String>,

    /// 自定义 OAuth 令牌续期器；为空时使用默认 GitHub / GitLab 续期实现。
    pub oauth_renewer: Option<Arc<dyn OAuthRenewer>>,

    /// 自定义时钟函数；为空时使用系统当前时间。
    pub clock: Option<ClockFn>,
}

/// 空工作树读取器：未提供实际读取器时默认返回空列表。
struct NoopWorktreeReader;

impl WorktreeReader for NoopWorktreeReader {
    fn list_worktrees(
        &self,
        _location: EngineRepositoryLocation,
        _allows_interaction: bool,
        _cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Worktree>, String>> + Send>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// 无头核心应用根容器：集中装配端口、事件总线与各跨窗口全局引擎。
pub struct CoreEngine {
    /// 宿主或内存持久化端口。
    pub persistence: Arc<dyn PersistencePort>,

    /// 宿主或内存凭据存储端口。
    pub secrets: Arc<dyn SecretStorePort>,

    /// 无锁重入安全的全局事件总线。
    pub event_bus: Arc<EngineEventBus>,

    /// 核心运行配置存储。
    pub settings: Arc<EngineSettingsStore>,

    /// 仓库书签引擎。
    pub bookmarks: Arc<BookmarkEngine>,

    /// 仓库管理列表的工作树协调引擎。
    pub worktrees: Arc<BookmarkWorktreesEngine>,

    /// 用户提交身份档案引擎。
    pub profiles: Arc<UserProfilesEngine>,

    /// 文本区主题存储引擎。
    pub themes: Arc<ThemeEngine>,

    /// 工具栏自定义按钮引擎。
    pub toolbar_buttons: Arc<CustomToolbarButtonEngine>,

    /// 跨窗口活动记录与增减计数基准引擎。
    pub activities: Arc<ActivityEngine>,

    /// 托管服务账号与 OAuth 串行续期引擎。
    pub hosting_accounts: Arc<HostingAccountsEngine>,

    /// 托管账号 Git 凭据匹配与作用域同步引擎。
    pub credentials: Arc<AccountGitCredentialsEngine>,

    /// 跨窗口共享的仓库写队列引擎。
    pub write_queue: Arc<WriteQueueEngine>,

    /// 跨关窗按仓库保留的撤销历史注册表。
    pub undo_histories: Arc<UndoHistoryRegistry>,

    /// 当前活跃的单窗口仓库引擎句柄表。
    handles: Arc<Mutex<HashMap<String, Arc<RepositoryEngineHandle>>>>,
}

impl CoreEngine {
    /// 使用指定端口与工作树读取器构建默认配置的核心引擎容器。
    pub fn new(
        persistence: Arc<dyn PersistencePort>,
        secrets: Arc<dyn SecretStorePort>,
        worktree_reader: Arc<dyn WorktreeReader>,
    ) -> Self {
        Self::with_options(
            persistence,
            secrets,
            worktree_reader,
            CoreEngineOptions::default(),
        )
    }

    /// 使用纯内存端口构建核心引擎容器，便于无头单元测试与基准验证。
    pub fn in_memory() -> Self {
        Self::new(
            Arc::new(InMemoryPersistence::default()),
            Arc::new(InMemorySecretStore::new()),
            Arc::new(NoopWorktreeReader),
        )
    }

    /// 使用自定义装配选项构建核心引擎容器。
    pub fn with_options(
        persistence: Arc<dyn PersistencePort>,
        secrets: Arc<dyn SecretStorePort>,
        worktree_reader: Arc<dyn WorktreeReader>,
        options: CoreEngineOptions,
    ) -> Self {
        let support_dir = persistence.application_support_directory();
        let themes_dir = options
            .themes_directory
            .unwrap_or_else(|| support_dir.join("Themes"));

        let hosting_runtime = options.hosting_runtime.unwrap_or_else(|| {
            Arc::new(HostingRuntime::new().expect("default hosting runtime unavailable"))
        });

        let event_bus = Arc::new(EngineEventBus::new());
        let settings = Arc::new(EngineSettingsStore::new(
            Arc::clone(&persistence),
            Some(Arc::clone(&event_bus)),
        ));
        let bookmarks = Arc::new(BookmarkEngine::new(
            Arc::clone(&persistence),
            Some(Arc::clone(&event_bus)),
        ));
        let worktrees = Arc::new(BookmarkWorktreesEngine::new(
            Arc::clone(&persistence),
            worktree_reader,
            Some(Arc::clone(&event_bus)),
            options.worktree_on_finish,
        ));
        let profiles = Arc::new(UserProfilesEngine::new(
            Arc::clone(&persistence),
            Some(Arc::clone(&event_bus)),
        ));
        let themes = Arc::new(ThemeEngine::new(
            themes_dir,
            Arc::clone(&persistence),
            options.additional_theme_presets,
            options.copy_name_format,
            Some(Arc::clone(&event_bus)),
        ));
        let toolbar_buttons = Arc::new(CustomToolbarButtonEngine::new(
            Arc::clone(&persistence),
            Some(Arc::clone(&event_bus)),
        ));
        let activities = Arc::new(ActivityEngine::new(
            options.activity_directory,
            options.baselines_directory,
            Some(Arc::clone(&event_bus)),
        ));

        let renewer = options.oauth_renewer.unwrap_or_else(|| {
            Arc::new(DefaultOAuthRenewer::new(
                Arc::clone(&hosting_runtime),
                options.github_client_id,
            ))
        });

        let hosting_accounts = match options.clock {
            Some(clock) => Arc::new(HostingAccountsEngine::with_dependencies(
                Arc::clone(&persistence),
                Arc::clone(&secrets),
                hosting_runtime,
                renewer,
                clock,
                Some(Arc::clone(&event_bus)),
            )),

            None => Arc::new(HostingAccountsEngine::with_dependencies(
                Arc::clone(&persistence),
                Arc::clone(&secrets),
                hosting_runtime,
                renewer,
                Arc::new(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|duration| duration.as_secs_f64())
                        .unwrap_or(0.0)
                }),
                Some(Arc::clone(&event_bus)),
            )),
        };

        let credentials = Arc::new(AccountGitCredentialsEngine::new(
            Arc::clone(&hosting_accounts),
            Arc::clone(&persistence),
            Some(Arc::clone(&event_bus)),
        ));

        // 账号列表每次持久化变化时同步刷新 Git / SSH 凭据作用域，不触碰 `hostingAssociations` 冲突队列。
        let credentials_for_cb = Arc::downgrade(&credentials);
        hosting_accounts.set_on_changed(Arc::new(move || {
            if let Some(creds) = credentials_for_cb.upgrade() {
                creds.reload_scopes_only();
            }
        }));

        let write_queue = Arc::new(WriteQueueEngine::new());
        let undo_histories = Arc::new(UndoHistoryRegistry::new());
        let handles = Arc::new(Mutex::new(HashMap::new()));

        Self {
            persistence,
            secrets,
            event_bus,
            settings,
            bookmarks,
            worktrees,
            profiles,
            themes,
            toolbar_buttons,
            activities,
            hosting_accounts,
            credentials,
            write_queue,
            undo_histories,
            handles,
        }
    }

    /// 创建并登记一个单窗口仓库无头引擎句柄。
    pub fn open_repository_handle(&self) -> Arc<RepositoryEngineHandle> {
        let handle = RepositoryEngineHandle::create(
            Arc::clone(&self.write_queue),
            Arc::clone(&self.undo_histories),
            Arc::clone(&self.event_bus),
            Arc::clone(&self.settings),
            Arc::clone(&self.persistence),
            Arc::clone(&self.hosting_accounts),
            Arc::downgrade(&self.handles),
        );

        self.handles
            .lock()
            .expect("core handles lock poisoned")
            .insert(handle.id().to_owned(), Arc::clone(&handle));

        handle
    }

    /// 获取或创建指定仓库的跨关窗撤销栈引擎句柄。
    pub fn undo_history(&self, location: &EngineRepositoryLocation) -> Arc<RepositoryUndoEngine> {
        self.undo_histories.for_repository(location)
    }

    /// 绑定底层 `GitRuntime` 与 `SshRuntime`，立即下发并持续同步托管 HTTPS 凭据作用域。
    pub fn bind_credential_runtimes(
        &self,
        git_runtime: Option<Arc<GitRuntime>>,
        ssh_runtime: Option<Arc<SshRuntime>>,
    ) {
        self.credentials.bind_runtimes(git_runtime, ssh_runtime);
    }

    /// 主机别名改名时跨书签树、持久化字典与安全凭据一并迁移到新别名，返回结构化迁移结果。
    pub fn rename_host_alias(
        &self,
        old_alias: &str,
        new_alias: &str,
    ) -> host_aliases::HostAliasMigrationOutcome {
        HostAliasRecordsEngine::rename(
            old_alias,
            new_alias,
            self.bookmarks.as_ref(),
            self.persistence.as_ref(),
            self.secrets.as_ref(),
        )
    }

    /// 显式关闭核心引擎：依次关闭活跃仓库句柄、写队列、撤销注册表、工作树读取与全局事件总线。
    pub fn close(&self) {
        let active_handles: Vec<Arc<RepositoryEngineHandle>> = {
            let mut guard = self.handles.lock().expect("core handles lock poisoned");
            guard.drain().map(|(_, handle)| handle).collect()
        };

        for handle in active_handles {
            handle.close();
        }

        self.write_queue.close();
        self.undo_histories.close();
        self.worktrees.reset();
        self.event_bus.close();
    }
}
