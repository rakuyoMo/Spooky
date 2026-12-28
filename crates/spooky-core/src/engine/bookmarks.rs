//! 仓库书签树、最近打开记录、旧版迁移、打开自动加入规则与列表工作树协调引擎。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::references::worktrees::Worktree;
use crate::runtime::{self, CancelToken};

use super::file_persistence::StorageBucket;
use super::host_aliases::HostAliasBookmarkTarget;
use super::ports::{
    ActiveEngineWriteGuard, CoreEngineEvent, DataLoadState, DataMutationDecision, DataUpdateStatus,
    EngineEventBus, PendingBookmarkOp, PersistenceDisposition, PersistencePort, RawDataEntry,
    SettlementObserver, StructuredCollectionOp, StructuredMutationDecision,
};
use super::wire::{
    EngineRepositoryLocation, generate_uuid_v4_upper, natural_cmp, serde_opt_apple_date,
    uuid_eq_ignore_ascii_case,
};

/// 仓库管理里的一项书签：本机或服务器仓库，或者装着其它书签的文件夹。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bookmark {
    /// 书签的稳定标识，改名与移动后不变。
    pub id: String,

    /// 用户可修改的名称；服务器仓库显示时另加主机前缀。
    pub name: String,

    /// 仓库位置；文件夹没有位置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<EngineRepositoryLocation>,

    /// 文件夹里的子书签，按手动调整顺序排列；仓库没有子项。
    #[serde(default)]
    pub children: Vec<Bookmark>,

    /// 最近一次在窗口中打开的时间（Unix 秒）；JSON 中按 Apple `Date` 写入。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_opt_apple_date"
    )]
    pub last_opened: Option<f64>,
}

impl Bookmark {
    /// 创建一个仓库书签，名称默认取工作区目录名。
    pub fn repository(location: EngineRepositoryLocation) -> Self {
        let name = location.leaf_name().to_owned();

        Self {
            id: generate_uuid_v4_upper(),
            name,
            location: Some(location),
            children: Vec::new(),
            last_opened: None,
        }
    }

    /// 创建一个空文件夹书签。
    pub fn folder(name: impl Into<String>) -> Self {
        Self {
            id: generate_uuid_v4_upper(),
            name: name.into(),
            location: None,
            children: Vec::new(),
            last_opened: None,
        }
    }

    /// 是否为文件夹。
    pub fn is_folder(&self) -> bool {
        self.location.is_none()
    }

    /// 列表、详情与菜单显示名称：服务器仓库带主机前缀，避免与本机同名仓库混淆。
    pub fn display_name(&self) -> String {
        match self.location.as_ref().and_then(|loc| loc.host()) {
            Some(host) => format!("{host}:{}", self.name),
            None => self.name.clone(),
        }
    }

    /// 列表与详情头部图标符号名。
    pub fn symbol_name(&self) -> &'static str {
        if self.location.as_ref().and_then(|loc| loc.host()).is_some() {
            "server.rack"
        } else {
            "folder"
        }
    }

    /// 判断本机仓库目录是否已不存在，由宿主传入存在性检查函数。
    pub fn is_local_directory_gone(&self, file_exists: impl Fn(&str) -> bool) -> bool {
        let Some(location) = &self.location else {
            return false;
        };

        if location.host().is_some() {
            return false;
        }

        !file_exists(location.path())
    }
}

/// 书签树变更操作的失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BookmarkMutationError {
    /// 书签分桶或 JSON 载荷损坏，已保护原文件且未修改内存状态。
    CorruptedData,

    /// 目标文件夹不存在、不是文件夹、形成环或超出最大嵌套深度。
    InvalidTarget,

    /// 检测到不可自动合并的并发冲突。
    Conflict,

    /// 持久化写入或序列化失败。
    WriteFailed,
}

impl fmt::Display for BookmarkMutationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CorruptedData => formatter.write_str("corrupted bookmarks data"),
            Self::InvalidTarget => formatter.write_str("invalid bookmark target"),
            Self::Conflict => formatter.write_str("bookmark replay conflict"),
            Self::WriteFailed => formatter.write_str("failed to persist bookmarks"),
        }
    }
}

impl std::error::Error for BookmarkMutationError {}

/// 用户确认删除时捕获的书签删除目标快照及其所在父文件夹标识。
#[derive(Debug, Clone, PartialEq)]
pub struct BookmarkDeleteTarget {
    /// 用户确认删除时的书签子树快照。
    pub bookmark: Bookmark,

    /// 用户确认删除时该书签所在的父文件夹 ID（顶层为 `None`）。
    pub parent_id: Option<String>,
}

/// 书签新增操作（仓库书签或文件夹）的成功结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkWriteOutcome {
    /// 新建或复用已有书签的稳定标识。
    pub id: String,

    /// 本次变更的持久化处置结果。
    pub disposition: PersistenceDisposition,
}

/// 书签引擎当前状态的原子快照。
#[derive(Debug, Clone, PartialEq)]
pub struct BookmarkSnapshot {
    /// 顶层书签列表。
    pub items: Vec<Bookmark>,

    /// 最近一次清空最近打开列表的时间（Unix 秒）。
    pub recents_cleared: Option<f64>,

    /// 当前被标记为失效的仓库位置列表。
    pub missing: Vec<EngineRepositoryLocation>,

    /// 当前被标记为目录不存在的仓库位置列表。
    pub directory_gone: Vec<EngineRepositoryLocation>,
}

/// 书签引擎内部可变状态。
struct BookmarkState {
    /// 顶层书签列表。
    items: Vec<Bookmark>,

    /// 最近一次清空最近打开列表的时间（Unix 秒）。
    recents_cleared: Option<f64>,

    /// 最近一次检查或打开失败的仓库位置集合。
    missing: HashSet<EngineRepositoryLocation>,

    /// 确认目录已不存在的仓库位置集合（`missing` 的子集）。
    directory_gone: HashSet<EngineRepositoryLocation>,

    /// 单调递增的状态修订号，供跨 FFI 宿主判断是否需要拉取新快照。
    revision: u64,
}

/// 跨窗口共享的无头仓库书签引擎：管理本机与服务器书签树、文件夹、最近打开时间与失效标记。
pub struct BookmarkEngine {
    /// 持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 受互斥锁保护的书签树状态。
    state: Arc<Mutex<BookmarkState>>,

    /// 持久化分桶结算观察者强引用句柄，引擎销毁时自动失效。
    _settlement_observer: Arc<SettlementObserver>,
}

impl BookmarkEngine {
    /// 书签树在持久化存储里的键。
    pub const KEY: &'static str = "repositoryBookmarks";

    /// 最近一次清空最近打开列表的时间在持久化存储里的键。
    pub const RECENTS_CLEARED_KEY: &'static str = "recentlyOpenedClearedDate";

    /// 旧版本最近记录的键：位置列表。
    const LEGACY_KEY: &'static str = "recentRepositories";

    /// 更早版本最近记录的键：本机路径列表。
    const LEGACY_PATHS_KEY: &'static str = "recentRepositoryPaths";

    /// 书签树允许的最大文件夹嵌套深度，确保序列化与反序列化栈深度安全且一致。
    pub const MAX_FOLDER_DEPTH: usize = 200;

    /// 书签 JSON 解码允许的最大容器嵌套深度（容纳 `MAX_FOLDER_DEPTH` 层文件夹及叶节点位置对象）。
    pub(crate) const MAX_BOOKMARK_JSON_DEPTH: usize = 512;

    /// 读取保存的书签；仅当 `Self::KEY` 真正缺失时才尝试迁移旧版最近记录，旧数据损坏时保护原记录不覆盖不删旧键。
    pub fn new(
        persistence: Arc<dyn PersistencePort>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let recents_cleared = persistence.date(Self::RECENTS_CLEARED_KEY);

        let items = match persistence.data_load_state(Self::KEY) {
            DataLoadState::Bytes(data) => decode_bookmarks_json(&data).unwrap_or_default(),

            DataLoadState::Unusable => Vec::new(),

            DataLoadState::Missing => Self::migrate_legacy_bookmarks(persistence.as_ref()),
        };

        let state = Arc::new(Mutex::new(BookmarkState {
            items,
            recents_cleared,
            missing: HashSet::new(),
            directory_gone: HashSet::new(),
            revision: 0,
        }));

        let observer_state = Arc::clone(&state);
        let observer_persistence = Arc::clone(&persistence);
        let observer_bus = event_bus.clone();
        let observer: Arc<SettlementObserver> = Arc::new(move |settled_buckets| {
            if !settled_buckets.contains(&StorageBucket::Bookmarks)
                || ActiveEngineWriteGuard::is_active(&observer_state)
                || observer_persistence.has_pending_conflict(Self::KEY)
            {
                return;
            }

            let next_recents_cleared = observer_persistence.date(Self::RECENTS_CLEARED_KEY);
            let decoded_items = match observer_persistence.data_load_state(Self::KEY) {
                DataLoadState::Missing => Some(Vec::new()),
                DataLoadState::Bytes(data) => decode_bookmarks_json(&data),
                DataLoadState::Unusable => None,
            };

            let event = {
                let mut guard = observer_state.lock().expect("bookmark lock poisoned");
                let next_items = decoded_items.unwrap_or_else(|| guard.items.clone());

                let mut repos = Vec::new();
                collect_repositories(&next_items, &mut repos);
                let locations: HashSet<EngineRepositoryLocation> = repos
                    .into_iter()
                    .filter_map(|bookmark| bookmark.location)
                    .collect();

                let missing_before = guard.missing.len();
                let gone_before = guard.directory_gone.len();

                guard.missing.retain(|loc| locations.contains(loc));
                guard.directory_gone.retain(|loc| locations.contains(loc));

                let changed = guard.items != next_items
                    || guard.recents_cleared != next_recents_cleared
                    || guard.missing.len() != missing_before
                    || guard.directory_gone.len() != gone_before;

                guard.items = next_items;
                guard.recents_cleared = next_recents_cleared;

                if changed {
                    guard.revision = guard.revision.wrapping_add(1);
                    Some(CoreEngineEvent::BookmarksUpdated {
                        count: guard.items.len(),
                        missing_count: guard.missing.len(),
                    })
                } else {
                    None
                }
            };

            if let (Some(bus), Some(evt)) = (&observer_bus, event) {
                bus.emit(evt);
            }
        });

        persistence.register_settlement_observer(Arc::downgrade(&observer));

        Self {
            persistence,
            event_bus,
            state,
            _settlement_observer: observer,
        }
    }

    /// 仅在 `Self::KEY` 缺失时检查并迁移旧版本最近仓库记录；任一解码失败或写入受阻时均不删旧键。
    fn migrate_legacy_bookmarks(persistence: &dyn PersistencePort) -> Vec<Bookmark> {
        let (migrated, has_legacy) = if let Some(data) = persistence.data(Self::LEGACY_KEY) {
            let Ok(saved) = serde_json::from_slice::<Vec<EngineRepositoryLocation>>(&data) else {
                // `LEGACY_KEY` 存在原始字节但解码失败时，绝不删除 `LEGACY_KEY` 也不覆盖 `Self::KEY`。
                return Vec::new();
            };

            (saved.into_iter().map(Bookmark::repository).collect(), true)
        } else if let Some(paths) = persistence.string_array(Self::LEGACY_PATHS_KEY) {
            (
                paths
                    .into_iter()
                    .map(|path| Bookmark::repository(EngineRepositoryLocation::local(path)))
                    .collect(),
                true,
            )
        } else {
            (Vec::new(), false)
        };

        if !has_legacy {
            return Vec::new();
        }

        let Ok(encoded) = serde_json::to_vec(&migrated) else {
            return migrated;
        };

        let mut final_items = migrated;

        let status = persistence.try_update_data(Self::KEY, false, &mut |entry| match entry {
            RawDataEntry::Missing => DataMutationDecision::Write(encoded.clone()),

            RawDataEntry::Bytes(concurrent_bytes) => {
                if let Some(decoded) = decode_bookmarks_json(concurrent_bytes) {
                    final_items = decoded;
                    DataMutationDecision::Unchanged
                } else {
                    DataMutationDecision::ProtectCorrupted
                }
            }

            RawDataEntry::Unusable => DataMutationDecision::ProtectCorrupted,
        });

        if matches!(
            status,
            DataUpdateStatus::Persisted | DataUpdateStatus::Unchanged
        ) {
            persistence.remove_object(Self::LEGACY_KEY);
            persistence.remove_object(Self::LEGACY_PATHS_KEY);
        }

        final_items
    }

    /// 返回当前状态的单调修订号，每次书签树、最近清空时间或失效标记变化时递增。
    pub fn revision(&self) -> u64 {
        self.state.lock().expect("bookmark lock poisoned").revision
    }

    /// 返回当前顶层书签列表拷贝。
    pub fn items(&self) -> Vec<Bookmark> {
        self.state
            .lock()
            .expect("bookmark lock poisoned")
            .items
            .clone()
    }

    /// 原子读取书签树、最近清空时间与失效集合快照。
    pub fn snapshot(&self) -> BookmarkSnapshot {
        let guard = self.state.lock().expect("bookmark lock poisoned");

        BookmarkSnapshot {
            items: guard.items.clone(),
            recents_cleared: guard.recents_cleared,
            missing: guard.missing.iter().cloned().collect(),
            directory_gone: guard.directory_gone.iter().cloned().collect(),
        }
    }

    /// 按树的先序排列返回全部仓库书签。
    pub fn repositories(&self) -> Vec<Bookmark> {
        let guard = self.state.lock().expect("bookmark lock poisoned");
        let mut out = Vec::new();
        collect_repositories(&guard.items, &mut out);
        out
    }

    /// 返回上次清空最近打开列表之后打开过的仓库书签，最近打开的在前。
    pub fn recently_opened(&self) -> Vec<Bookmark> {
        let guard = self.state.lock().expect("bookmark lock poisoned");
        let mut repos = Vec::new();
        collect_repositories(&guard.items, &mut repos);

        let cleared = guard.recents_cleared;
        let mut filtered: Vec<Bookmark> = repos
            .into_iter()
            .filter(|bookmark| match (bookmark.last_opened, cleared) {
                (Some(opened), Some(cleared_at)) => opened > cleared_at,
                (Some(_), None) => true,
                (None, _) => false,
            })
            .collect();

        filtered.sort_by(|left, right| {
            let left_time = left.last_opened.unwrap_or(f64::NEG_INFINITY);
            let right_time = right.last_opened.unwrap_or(f64::NEG_INFINITY);
            right_time.total_cmp(&left_time)
        });

        filtered
    }

    /// 返回最近一次清空最近打开列表的时间（Unix 秒）。
    pub fn recents_cleared(&self) -> Option<f64> {
        self.state
            .lock()
            .expect("bookmark lock poisoned")
            .recents_cleared
    }

    /// 从持久化端口重新加载书签树与最近打开清空时刻；磁盘载荷完好时同步解除已上报的挂起冲突，损坏或不可用时保持现有列表不变，变化时广播更新事件并返回是否发生变化。
    pub fn reload(&self) -> bool {
        let next_recents_cleared = self.persistence.date(Self::RECENTS_CLEARED_KEY);
        let load_state = self.persistence.data_load_state(Self::KEY);

        let decoded_items = match load_state {
            DataLoadState::Missing => Some(Vec::new()),
            DataLoadState::Bytes(data) => decode_bookmarks_json(&data),
            DataLoadState::Unusable => None,
        };

        if decoded_items.is_some() && self.persistence.has_pending_conflict(Self::KEY) {
            self.persistence.clear_pending_for_key(Self::KEY);
        }

        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let next_items = decoded_items.unwrap_or_else(|| guard.items.clone());

            let mut repos = Vec::new();
            collect_repositories(&next_items, &mut repos);
            let locations: HashSet<EngineRepositoryLocation> = repos
                .into_iter()
                .filter_map(|bookmark| bookmark.location)
                .collect();

            let missing_before = guard.missing.len();
            let gone_before = guard.directory_gone.len();

            guard.missing.retain(|loc| locations.contains(loc));
            guard.directory_gone.retain(|loc| locations.contains(loc));

            let changed = guard.items != next_items
                || guard.recents_cleared != next_recents_cleared
                || guard.missing.len() != missing_before
                || guard.directory_gone.len() != gone_before;

            guard.items = next_items;
            guard.recents_cleared = next_recents_cleared;

            if changed {
                guard.revision = guard.revision.wrapping_add(1);
                Some(CoreEngineEvent::BookmarksUpdated {
                    count: guard.items.len(),
                    missing_count: guard.missing.len(),
                })
            } else {
                None
            }
        };

        if let Some(event) = event {
            self.emit(event);
            true
        } else {
            false
        }
    }

    /// 返回指定标识的书签（包含文件夹内部）。
    pub fn bookmark(&self, id: &str) -> Option<Bookmark> {
        let guard = self.state.lock().expect("bookmark lock poisoned");
        find_bookmark(&guard.items, id).cloned()
    }

    /// 返回指向指定仓库位置的书签。
    pub fn bookmark_for_location(&self, location: &EngineRepositoryLocation) -> Option<Bookmark> {
        let guard = self.state.lock().expect("bookmark lock poisoned");
        find_bookmark_by_location(&guard.items, location).cloned()
    }

    /// 返回书签所在的文件夹标识；位于最外层或找不到时返回 `None`。
    pub fn parent_of(&self, id: &str) -> Option<String> {
        let guard = self.state.lock().expect("bookmark lock poisoned");
        find_parent(&guard.items, id, None).flatten()
    }

    /// 判断仓库是否已被标记为失效。
    pub fn is_missing(&self, location: &EngineRepositoryLocation) -> bool {
        self.state
            .lock()
            .expect("bookmark lock poisoned")
            .missing
            .contains(location)
    }

    /// 判断仓库是否已被标记为目录不存在。
    pub fn is_directory_gone(&self, location: &EngineRepositoryLocation) -> bool {
        self.state
            .lock()
            .expect("bookmark lock poisoned")
            .directory_gone
            .contains(location)
    }

    /// 清空最近打开列表：按单调不倒退语义记下清空时刻并写入存储，保留书签与各书签打开时间，并返回本次持久化处置结果。
    pub fn clear_recently_opened(&self, at_unix_secs: Option<f64>) -> PersistenceDisposition {
        let timestamp = at_unix_secs.unwrap_or_else(current_unix_secs);

        if !timestamp.is_finite() {
            return PersistenceDisposition::Unchanged;
        }

        // 先在状态锁之外写入持久化，确保同分桶顺带冲刷触发 `SettlementObserver` 时可无锁同步书签树。
        let disposition = self
            .persistence
            .set_monotonic_max_date_with_disposition(Self::RECENTS_CLEARED_KEY, timestamp);
        let persisted_date = self.persistence.date(Self::RECENTS_CLEARED_KEY);

        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let effective = if disposition == PersistenceDisposition::Unchanged {
                persisted_date
                    .into_iter()
                    .chain(guard.recents_cleared)
                    .filter(|value| value.is_finite())
                    .reduce(f64::max)
            } else {
                persisted_date
                    .into_iter()
                    .chain(guard.recents_cleared)
                    .chain(std::iter::once(timestamp))
                    .filter(|value| value.is_finite())
                    .reduce(f64::max)
            };

            let changed = guard.recents_cleared != effective;
            guard.recents_cleared = effective;

            if changed {
                guard.revision = guard.revision.wrapping_add(1);
            }

            if changed || disposition != PersistenceDisposition::Unchanged {
                Some(CoreEngineEvent::BookmarksUpdated {
                    count: guard.items.len(),
                    missing_count: guard.missing.len(),
                })
            } else {
                None
            }
        };

        if let Some(event) = event {
            self.emit(event);
        }

        disposition
    }

    /// 标记打开或检查失败的仓库，书签仍保留供重试。
    pub fn mark_missing(&self, location: &EngineRepositoryLocation, directory_gone: bool) {
        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            if find_bookmark_by_location(&guard.items, location).is_none() {
                return;
            }

            guard.missing.insert(location.clone());

            if directory_gone {
                guard.directory_gone.insert(location.clone());
            } else {
                guard.directory_gone.remove(location);
            }

            guard.revision = guard.revision.wrapping_add(1);

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
    }

    /// 仓库重新可用时移除失效标记。
    pub fn mark_available(&self, location: &EngineRepositoryLocation) {
        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");
            guard.missing.remove(location);
            guard.directory_gone.remove(location);
            guard.revision = guard.revision.wrapping_add(1);

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
    }

    /// 加入一个仓库书签；同一位置已有书签时不重复加入，直接返回已有标识与 `Unchanged`；
    /// 磁盘载荷损坏时返回 `Err(BookmarkMutationError::CorruptedData)` 且不改内存、不发事件。
    pub fn add(
        &self,
        location: EngineRepositoryLocation,
        into_folder: Option<&str>,
        at_index: Option<usize>,
    ) -> Result<BookmarkWriteOutcome, BookmarkMutationError> {
        let (id, disposition) = self.execute_structured_mutation(
            false,
            |_| {},
            |items| {
                if let Some(existing) = find_bookmark_by_location(items, &location) {
                    return Ok((existing.id.clone(), Vec::new()));
                }

                let bookmark = Bookmark::repository(location);
                Self::validate_insert_target(items, &bookmark, into_folder)?;

                let id = bookmark.id.clone();

                update_children_of(items, into_folder, |children| {
                    let index = at_index.unwrap_or(children.len()).min(children.len());
                    children.insert(index, bookmark.clone());
                });

                Ok((
                    id,
                    vec![StructuredCollectionOp::Bookmark(PendingBookmarkOp::Add {
                        bookmark,
                        into_folder: into_folder.map(str::to_owned),
                        at_index,
                    })],
                ))
            },
        )?;

        Ok(BookmarkWriteOutcome { id, disposition })
    }

    /// 新建文件夹并返回其标识与持久化处置结果；磁盘载荷损坏时返回 `Err(BookmarkMutationError::CorruptedData)` 且不改内存、不发事件。
    pub fn add_folder(
        &self,
        name: &str,
        into_folder: Option<&str>,
        at_index: Option<usize>,
    ) -> Result<BookmarkWriteOutcome, BookmarkMutationError> {
        let (id, disposition) = self.execute_structured_mutation(
            false,
            |_| {},
            |items| {
                let bookmark = Bookmark::folder(name);
                Self::validate_insert_target(items, &bookmark, into_folder)?;

                let id = bookmark.id.clone();

                update_children_of(items, into_folder, |children| {
                    let index = at_index.unwrap_or(children.len()).min(children.len());
                    children.insert(index, bookmark.clone());
                });

                Ok((
                    id,
                    vec![StructuredCollectionOp::Bookmark(PendingBookmarkOp::Add {
                        bookmark,
                        into_folder: into_folder.map(str::to_owned),
                        at_index,
                    })],
                ))
            },
        )?;

        Ok(BookmarkWriteOutcome { id, disposition })
    }

    /// 记下仓库在窗口中打开的时间并移除失效标记；按单调语义保留较新打开时间，尚无书签的仓库追加到最外层末尾。
    pub fn record_opened(
        &self,
        location: EngineRepositoryLocation,
        at_unix_secs: Option<f64>,
    ) -> Result<PersistenceDisposition, BookmarkMutationError> {
        let opened_at = at_unix_secs.unwrap_or_else(current_unix_secs);

        if !opened_at.is_finite() {
            return Ok(PersistenceDisposition::Unchanged);
        }

        let location_for_clear = location.clone();

        let ((), disposition) = self.execute_structured_mutation(
            true,
            |guard| {
                guard.missing.remove(&location_for_clear);
                guard.directory_gone.remove(&location_for_clear);
            },
            |items| {
                if let Some(existing) = find_bookmark_by_location(items, &location) {
                    // 目标书签已有相等或更新的打开时间：保持原时间不倒退，避免无意义写盘。
                    if existing
                        .last_opened
                        .is_some_and(|current| current >= opened_at)
                    {
                        return Ok(((), Vec::new()));
                    }

                    let existing_id = existing.id.clone();

                    update_bookmark(items, &existing_id, |bookmark| {
                        bookmark.last_opened = Some(opened_at);
                    });

                    return Ok((
                        (),
                        vec![StructuredCollectionOp::Bookmark(
                            PendingBookmarkOp::RecordOpened {
                                location: location.clone(),
                                opened_at,
                                target_id: Some(existing_id),
                                fallback_new_bookmark: Bookmark::repository(location.clone()),
                            },
                        )],
                    ));
                }

                let mut bookmark = Bookmark::repository(location.clone());
                bookmark.last_opened = Some(opened_at);
                items.push(bookmark.clone());

                Ok((
                    (),
                    vec![StructuredCollectionOp::Bookmark(
                        PendingBookmarkOp::RecordOpened {
                            location: location.clone(),
                            opened_at,
                            target_id: None,
                            fallback_new_bookmark: bookmark,
                        },
                    )],
                ))
            },
        )?;

        Ok(disposition)
    }

    /// 书签位置经确认重定向到新位置时更新书签；入锁前捕获本实例观察到的书签标识与名称基准，若磁盘已被并发改名、移位或替换则返回 `Conflict`。
    pub fn relocate(
        &self,
        location: &EngineRepositoryLocation,
        to_canonical: &EngineRepositoryLocation,
    ) -> Result<PersistenceDisposition, BookmarkMutationError> {
        if location == to_canonical {
            return Ok(PersistenceDisposition::Unchanged);
        }

        let observed = {
            let guard = self.state.lock().expect("bookmark lock poisoned");
            find_bookmark_by_location(&guard.items, location)
                .map(|bookmark| (bookmark.id.clone(), bookmark.name.clone()))
        };

        let ((), disposition) = self.execute_structured_mutation(
            false,
            |_| {},
            |items| {
                let Some((expected_id, expected_name)) = observed else {
                    if find_bookmark_by_location(items, location).is_some() {
                        return Err(BookmarkMutationError::Conflict);
                    }

                    return Ok(((), Vec::new()));
                };

                let Some(actual) = find_bookmark(items, &expected_id) else {
                    return Err(BookmarkMutationError::Conflict);
                };

                if actual.location.as_ref() == Some(to_canonical) {
                    return Ok(((), Vec::new()));
                }

                if actual.location.as_ref() != Some(location) || actual.name != expected_name {
                    return Err(BookmarkMutationError::Conflict);
                }

                if find_bookmark_by_location(items, to_canonical).is_some() {
                    return Ok(((), Vec::new()));
                }

                let default_name = location.leaf_name().to_owned();
                let canonical_name = to_canonical.leaf_name().to_owned();

                update_bookmark(items, &expected_id, |bookmark| {
                    bookmark.location = Some(to_canonical.clone());

                    // 用户未改过的默认名称随新位置更新。
                    if bookmark.name == default_name {
                        bookmark.name = canonical_name.clone();
                    }
                });

                Ok((
                    (),
                    vec![StructuredCollectionOp::Bookmark(
                        PendingBookmarkOp::Relocate {
                            id: expected_id,
                            base_location: location.clone(),
                            to_canonical: to_canonical.clone(),
                            base_name: expected_name,
                        },
                    )],
                ))
            },
        )?;

        Ok(disposition)
    }

    /// 捕获发起主机别名迁移时刻，属于 `old_alias` 的全部仓库书签身份与路径基准；
    /// 若目标位置 `new_alias:<path>` 已被另一条书签占用，则在基准中显式标记跳过以避免覆盖目标书签。
    pub(crate) fn snapshot_host_alias_targets(
        &self,
        old_alias: &str,
        new_alias: &str,
    ) -> Vec<HostAliasBookmarkTarget> {
        let items = match self.persistence.data_load_state(Self::KEY) {
            DataLoadState::Bytes(bytes) => {
                decode_bookmarks_json(&bytes).unwrap_or_else(|| self.items())
            }

            DataLoadState::Missing => Vec::new(),

            DataLoadState::Unusable => self.items(),
        };

        let mut repos = Vec::new();
        collect_repositories(&items, &mut repos);

        let mut targets = Vec::new();

        for repo in repos {
            let Some(location) = repo.location else {
                continue;
            };

            if location.host() != Some(old_alias) {
                continue;
            }

            let destination = EngineRepositoryLocation::remote(new_alias, location.path());
            let skipped_destination_occupied = find_bookmark_by_location(&items, &destination)
                .is_some_and(|existing| !uuid_eq_ignore_ascii_case(&existing.id, &repo.id));

            targets.push(HostAliasBookmarkTarget {
                id: repo.id,
                path: location.path().to_owned(),
                base_name: repo.name,
                skipped_destination_occupied,
            });
        }

        targets
    }

    /// 按冻结的书签目标基准原子直落盘执行主机别名书签重定位（绝不入普通待写队列，由持久化迁移锚点独立承载重试与取消）：
    /// - 目标 `id` 被删除（即使已按同路径重建为新 `id`）或被改写至其它位置时返回 `Conflict`；
    /// - 非跳过目标的新位置被其他书签新占用时返回 `Conflict`，绝不覆盖目标已有书签；
    /// - 无法获取目录锁、分桶处于待决策清理态或写盘失败时，不改写内存也不入普通队列，直接返回 `WriteFailed`；
    /// - 全部非跳过目标已位于 `new_alias` 时幂等返回 `Ok((true, Unchanged))` 表示磁盘已有变更。
    pub(crate) fn relocate_host_alias_targets(
        &self,
        old_alias: &str,
        new_alias: &str,
        targets: &[HostAliasBookmarkTarget],
    ) -> Result<(bool, PersistenceDisposition), BookmarkMutationError> {
        if old_alias.is_empty()
            || new_alias.is_empty()
            || old_alias == new_alias
            || targets.is_empty()
        {
            return Ok((false, PersistenceDisposition::Unchanged));
        }

        let (already_relocated_any, disposition) = self.execute_structured_mutation_with_options(
            false,
            true,
            |_| {},
            |items| {
                let mut ops = Vec::new();
                let mut already_relocated = false;

                for target in targets {
                    if target.skipped_destination_occupied {
                        continue;
                    }

                    let old_location = EngineRepositoryLocation::remote(old_alias, &target.path);
                    let new_location = EngineRepositoryLocation::remote(new_alias, &target.path);

                    let Some(existing) = find_bookmark(items, &target.id) else {
                        return Err(BookmarkMutationError::Conflict);
                    };

                    if existing.location.as_ref() == Some(&new_location) {
                        already_relocated = true;
                        continue;
                    }

                    if existing.location.as_ref() != Some(&old_location) {
                        return Err(BookmarkMutationError::Conflict);
                    }

                    if find_bookmark_by_location(items, &new_location)
                        .is_some_and(|other| !uuid_eq_ignore_ascii_case(&other.id, &target.id))
                    {
                        return Err(BookmarkMutationError::Conflict);
                    }

                    let default_name = old_location.leaf_name().to_owned();
                    let canonical_name = new_location.leaf_name().to_owned();
                    let base_name = target.base_name.clone();

                    update_bookmark(items, &target.id, |bookmark| {
                        bookmark.location = Some(new_location.clone());

                        if bookmark.name == default_name {
                            bookmark.name = canonical_name.clone();
                        }
                    });

                    ops.push(StructuredCollectionOp::Bookmark(
                        PendingBookmarkOp::Relocate {
                            id: target.id.clone(),
                            base_location: old_location,
                            to_canonical: new_location,
                            base_name,
                        },
                    ));
                }

                Ok((already_relocated, ops))
            },
        )?;

        let moved_or_already_at_dest =
            disposition == PersistenceDisposition::Persisted || already_relocated_any;
        Ok((moved_or_already_at_dest, disposition))
    }

    /// 在凭据迁移前于存储锁内重读已持久化书签，逐项核对全部非跳过目标仍以原 `id` 持久化在 `new_alias:<path>`。
    pub(crate) fn verify_host_alias_targets_persisted(
        &self,
        new_alias: &str,
        targets: &[HostAliasBookmarkTarget],
    ) -> Result<(), BookmarkMutationError> {
        let active_targets: Vec<&HostAliasBookmarkTarget> = targets
            .iter()
            .filter(|target| !target.skipped_destination_occupied)
            .collect();

        if active_targets.is_empty() {
            return Ok(());
        }

        let mut verification_error: Option<BookmarkMutationError> = None;

        let status = self.persistence.try_update_structured_data_with_options(
            Self::KEY,
            false,
            &mut |entry| {
                let items = match entry {
                    RawDataEntry::Missing => {
                        verification_error = Some(BookmarkMutationError::Conflict);
                        return StructuredMutationDecision::Unchanged;
                    }

                    RawDataEntry::Unusable => {
                        verification_error = Some(BookmarkMutationError::CorruptedData);
                        return StructuredMutationDecision::ProtectCorrupted;
                    }

                    RawDataEntry::Bytes(bytes) => match decode_bookmarks_json(bytes) {
                        Some(decoded) => decoded,

                        None => {
                            verification_error = Some(BookmarkMutationError::CorruptedData);
                            return StructuredMutationDecision::ProtectCorrupted;
                        }
                    },
                };

                for target in &active_targets {
                    let expected = EngineRepositoryLocation::remote(new_alias, &target.path);

                    let matched = find_bookmark(&items, &target.id)
                        .is_some_and(|bookmark| bookmark.location.as_ref() == Some(&expected));

                    if !matched {
                        verification_error = Some(BookmarkMutationError::Conflict);
                        return StructuredMutationDecision::Unchanged;
                    }
                }

                StructuredMutationDecision::Unchanged
            },
        );

        if let Some(err) = verification_error {
            return Err(err);
        }

        match status {
            DataUpdateStatus::Persisted | DataUpdateStatus::Unchanged => Ok(()),
            DataUpdateStatus::Conflict => Err(BookmarkMutationError::Conflict),
            DataUpdateStatus::Protected => Err(BookmarkMutationError::CorruptedData),
            DataUpdateStatus::WriteFailed => Err(BookmarkMutationError::WriteFailed),
        }
    }

    /// 基于显式冻结的原名称基准重命名书签或文件夹；磁盘名称已被并发修改或书签已删时同步最新树并返回 `Conflict`。
    pub fn rename_from(
        &self,
        id: &str,
        expected_name: &str,
        to_name: &str,
    ) -> Result<PersistenceDisposition, BookmarkMutationError> {
        let trimmed = to_name.trim();

        if trimmed.is_empty() {
            return Ok(PersistenceDisposition::Unchanged);
        }

        self.rename_with_base(id, Some(expected_name.to_owned()), trimmed)
    }

    /// 改名；去掉首尾空白后为空时不做改动并返回 `Ok(Unchanged)`；入锁前捕获本实例观察到的原名称基准，阻断未见并发改名覆盖。
    pub fn rename(
        &self,
        id: &str,
        to_name: &str,
    ) -> Result<PersistenceDisposition, BookmarkMutationError> {
        let trimmed = to_name.trim();

        if trimmed.is_empty() {
            return Ok(PersistenceDisposition::Unchanged);
        }

        let expected_name = {
            let guard = self.state.lock().expect("bookmark lock poisoned");
            find_bookmark(&guard.items, id).map(|bookmark| bookmark.name.clone())
        };

        self.rename_with_base(id, expected_name, trimmed)
    }

    /// 在写锁内按原名称基准核对并执行书签改名，与离线重放 `PendingBookmarkOp::Rename` 保持同构冲突语义。
    fn rename_with_base(
        &self,
        id: &str,
        expected_name: Option<String>,
        trimmed: &str,
    ) -> Result<PersistenceDisposition, BookmarkMutationError> {
        let ((), disposition) = self.execute_structured_mutation(
            false,
            |_| {},
            |items| match (&expected_name, find_bookmark(items, id)) {
                (Some(_), None) | (None, Some(_)) => Err(BookmarkMutationError::Conflict),

                (None, None) => Ok(((), Vec::new())),

                (Some(base_name), Some(existing)) => {
                    if trimmed == base_name {
                        if existing.name == *base_name {
                            return Ok(((), Vec::new()));
                        }

                        return Err(BookmarkMutationError::Conflict);
                    }

                    if existing.name == trimmed {
                        return Ok(((), Vec::new()));
                    }

                    if existing.name != *base_name {
                        return Err(BookmarkMutationError::Conflict);
                    }

                    let recorded_base = base_name.clone();

                    update_bookmark(items, id, |bookmark| {
                        bookmark.name = trimmed.to_owned();
                    });

                    Ok((
                        (),
                        vec![StructuredCollectionOp::Bookmark(
                            PendingBookmarkOp::Rename {
                                id: id.to_owned(),
                                base_name: recorded_base,
                                to_name: trimmed.to_owned(),
                            },
                        )],
                    ))
                }
            },
        )?;

        Ok(disposition)
    }

    /// 判断能否把指定书签移进目标文件夹：目标须为现有文件夹，且不能移进自身或子文件夹。
    pub fn can_move(&self, ids: &[String], into_folder: Option<&str>) -> bool {
        let guard = self.state.lock().expect("bookmark lock poisoned");
        Self::can_move_in(&guard.items, ids, into_folder)
    }

    /// 移动书签并保持原有先后顺序，入锁前捕获各目标观察父节点并在写锁内全量核对，任一目标被并发移位或删除时整批返回 `Conflict`。
    pub fn move_bookmarks(
        &self,
        ids: &[String],
        into_folder: Option<&str>,
        at_index: Option<usize>,
    ) -> Result<PersistenceDisposition, BookmarkMutationError> {
        if ids.is_empty() {
            return Ok(PersistenceDisposition::Unchanged);
        }

        let (expected_parents, absent_in_memory, folder_existed_in_memory) = {
            let guard = self.state.lock().expect("bookmark lock poisoned");
            let mut parents = Vec::with_capacity(ids.len());
            let mut absent = Vec::new();

            for id in ids {
                if let Some(parent) = find_parent(&guard.items, id, None) {
                    parents.push((id.clone(), parent));
                } else {
                    absent.push(id.clone());
                }
            }

            let folder_existed = into_folder
                .is_some_and(|folder_id| find_bookmark(&guard.items, folder_id).is_some());

            (parents, absent, folder_existed)
        };

        let ((), disposition) = self.execute_structured_mutation(
            false,
            |_| {},
            |items| {
                if absent_in_memory
                    .iter()
                    .any(|missing_id| find_bookmark(items, missing_id).is_some())
                {
                    return Err(BookmarkMutationError::Conflict);
                }

                if !absent_in_memory.is_empty() {
                    return Err(BookmarkMutationError::InvalidTarget);
                }

                for (id, expected_parent) in &expected_parents {
                    let Some(actual_parent) = find_parent(items, id, None) else {
                        return Err(BookmarkMutationError::Conflict);
                    };

                    if actual_parent != *expected_parent {
                        return Err(BookmarkMutationError::Conflict);
                    }
                }

                if folder_existed_in_memory
                    && into_folder
                        .is_some_and(|folder_id| find_bookmark(items, folder_id).is_none())
                {
                    return Err(BookmarkMutationError::Conflict);
                }

                if !Self::can_move_in(items, ids, into_folder) {
                    return Err(BookmarkMutationError::InvalidTarget);
                }

                let moving: HashSet<&str> = ids.iter().map(String::as_str).collect();
                let siblings = children_of(items, into_folder);
                let target = at_index.unwrap_or(siblings.len()).min(siblings.len());

                // 插入位置前面被移走的同级书签要扣掉，否则会往后错位。
                let shift = siblings[..target]
                    .iter()
                    .filter(|item| moving.contains(item.id.as_str()))
                    .count();

                let removed = remove_bookmarks(items, &moving);

                update_children_of(items, into_folder, |children| {
                    let insert_at = target.saturating_sub(shift).min(children.len());
                    children.splice(insert_at..insert_at, removed);
                });

                Ok((
                    (),
                    vec![StructuredCollectionOp::Bookmark(PendingBookmarkOp::Move {
                        ids: ids.to_vec(),
                        base_parents: expected_parents,
                        into_folder: into_folder.map(str::to_owned),
                        at_index,
                    })],
                ))
            },
        )?;

        Ok(disposition)
    }

    /// 按用户确认删除时捕获的书签子树与父文件夹快照执行原子删除。
    ///
    /// - 任一目标在磁盘最新树上不存在、被移位或子树结构发生变化时，整批拒绝并同步最新树到内存后返回 `Conflict`。
    /// - `require_persisted` 为 `true` 时，若目录锁或落盘失败，不改内存也不入队，直接返回 `WriteFailed`。
    pub fn delete_targets(
        &self,
        targets: &[BookmarkDeleteTarget],
        require_persisted: bool,
    ) -> Result<PersistenceDisposition, BookmarkMutationError> {
        if targets.is_empty() {
            return Ok(PersistenceDisposition::Unchanged);
        }

        let normalized = normalize_delete_targets(targets)?;

        let ((), disposition) = self.execute_structured_mutation_with_options(
            false,
            require_persisted,
            |_| {},
            |items| {
                // 先全量核对全部归并后的目标，确保任一目标过期时整批原子拒绝、不发生部分删除。
                for target in &normalized {
                    let Some(actual) = find_bookmark(items, &target.bookmark.id) else {
                        return Err(BookmarkMutationError::Conflict);
                    };

                    let actual_parent = find_parent(items, &target.bookmark.id, None).flatten();

                    if actual_parent != target.parent_id
                        || !bookmark_subtree_matches(actual, &target.bookmark)
                    {
                        return Err(BookmarkMutationError::Conflict);
                    }
                }

                let id_set: HashSet<&str> = normalized
                    .iter()
                    .map(|target| target.bookmark.id.as_str())
                    .collect();

                let _ = remove_bookmarks(items, &id_set);

                Ok((
                    (),
                    vec![StructuredCollectionOp::Bookmark(
                        PendingBookmarkOp::Delete {
                            targets: normalized,
                        },
                    )],
                ))
            },
        )?;

        Ok(disposition)
    }

    /// 删除书签；基于当前内存快照构造删除目标并在持久化写锁内核对最新磁盘树，防止静默删掉并发新增子项或修改。
    pub fn delete(&self, ids: &[String]) -> Result<PersistenceDisposition, BookmarkMutationError> {
        if ids.is_empty() {
            return Ok(PersistenceDisposition::Unchanged);
        }

        let (result, event) = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");
            let mut seen = HashSet::new();
            let mut known_targets = Vec::new();
            let mut absent_in_memory = Vec::new();

            for id in ids {
                if !seen.insert(id.as_str()) {
                    continue;
                }

                if let Some(existing) = find_bookmark(&guard.items, id) {
                    let parent_id = find_parent(&guard.items, id, None).flatten();

                    known_targets.push(BookmarkDeleteTarget {
                        bookmark: existing.clone(),
                        parent_id,
                    });
                } else {
                    absent_in_memory.push(id.clone());
                }
            }

            let normalized = normalize_delete_targets(&known_targets)?;

            let (result, snapshot_changed) =
                self.update_items_structured_locked(&mut guard, false, move |items| {
                    // 若本实例内存未见的标识在最新磁盘树中已出现，说明存在并发新建冲突。
                    if absent_in_memory
                        .iter()
                        .any(|missing_id| find_bookmark(items, missing_id).is_some())
                    {
                        return Err(BookmarkMutationError::Conflict);
                    }

                    if normalized.is_empty() {
                        return Ok(((), Vec::new()));
                    }

                    for target in &normalized {
                        let Some(actual) = find_bookmark(items, &target.bookmark.id) else {
                            return Err(BookmarkMutationError::Conflict);
                        };

                        let actual_parent = find_parent(items, &target.bookmark.id, None).flatten();

                        if actual_parent != target.parent_id
                            || !bookmark_subtree_matches(actual, &target.bookmark)
                        {
                            return Err(BookmarkMutationError::Conflict);
                        }
                    }

                    let id_set: HashSet<&str> = normalized
                        .iter()
                        .map(|target| target.bookmark.id.as_str())
                        .collect();

                    let _ = remove_bookmarks(items, &id_set);

                    Ok((
                        (),
                        vec![StructuredCollectionOp::Bookmark(
                            PendingBookmarkOp::Delete {
                                targets: normalized,
                            },
                        )],
                    ))
                });

            let event = match &result {
                Ok((_, disposition)) => (snapshot_changed
                    || *disposition != PersistenceDisposition::Unchanged)
                    .then_some(CoreEngineEvent::BookmarksUpdated {
                        count: guard.items.len(),
                        missing_count: guard.missing.len(),
                    }),

                Err(_) => snapshot_changed.then_some(CoreEngineEvent::BookmarksUpdated {
                    count: guard.items.len(),
                    missing_count: guard.missing.len(),
                }),
            };

            (result.map(|((), disposition)| disposition), event)
        };

        if let Some(event) = event {
            self.emit(event);
        }

        result
    }

    /// 按显示名自然排序指定文件夹的子项，不进入下一层；`None` 表示最外层。
    pub fn sort_children(
        &self,
        of_folder: Option<&str>,
    ) -> Result<PersistenceDisposition, BookmarkMutationError> {
        let ((), disposition) = self.execute_structured_mutation(
            false,
            |_| {},
            |items| {
                if let Some(folder_id) = of_folder
                    && !find_bookmark(items, folder_id).is_some_and(Bookmark::is_folder)
                {
                    return Err(BookmarkMutationError::InvalidTarget);
                }

                let mut changed = false;

                update_children_of(items, of_folder, |children| {
                    let before: Vec<String> = children.iter().map(|b| b.id.clone()).collect();
                    children.sort_by(|left, right| {
                        natural_cmp(&left.display_name(), &right.display_name())
                    });
                    let after: Vec<String> = children.iter().map(|b| b.id.clone()).collect();
                    changed = before != after;
                });

                if !changed {
                    return Ok(((), Vec::new()));
                }

                Ok((
                    (),
                    vec![StructuredCollectionOp::Bookmark(
                        PendingBookmarkOp::SortChildren {
                            of_folder: of_folder.map(str::to_owned),
                        },
                    )],
                ))
            },
        )?;

        Ok(disposition)
    }

    /// 判定打开仓库时是否应自动加入书签，对齐 `SpookyApplicationController.addsBookmark`。
    pub fn should_add_on_open(
        &self,
        opening: &EngineRepositoryLocation,
        verified: &EngineRepositoryLocation,
        shows_worktrees: bool,
        worktrees: Option<&[Worktree]>,
    ) -> bool {
        if shows_worktrees {
            return true;
        }

        {
            let guard = self.state.lock().expect("bookmark lock poisoned");

            if find_bookmark_by_location(&guard.items, opening).is_some()
                || find_bookmark_by_location(&guard.items, verified).is_some()
            {
                return true;
            }
        }

        worktrees
            .and_then(|list| list.iter().find(|item| item.is_current))
            .map(|item| item.is_main)
            .unwrap_or(true)
    }

    /// 在持锁状态下校验移动合法性。
    pub(crate) fn can_move_in(
        items: &[Bookmark],
        ids: &[String],
        into_folder: Option<&str>,
    ) -> bool {
        let Some(folder) = into_folder else {
            return true;
        };

        let Some(target) = find_bookmark(items, folder) else {
            return false;
        };

        if !target.is_folder() {
            return false;
        }

        if ids
            .iter()
            .any(|id| id == folder || is_inside(items, folder, id))
        {
            return false;
        }

        let Some(target_depth) = folder_depth_of(items, folder) else {
            return false;
        };

        // 计算待移动节点子树的最大文件夹深度，防止移动后超出最大嵌套深度。
        let moving_folder_depth = ids
            .iter()
            .filter_map(|id| find_bookmark(items, id))
            .map(subtree_folder_depth)
            .max()
            .unwrap_or(0);

        target_depth.saturating_add(moving_folder_depth) <= Self::MAX_FOLDER_DEPTH
    }

    /// 校验向目标文件夹插入单个书签节点的合法性与深度上限。
    fn validate_insert_target(
        items: &[Bookmark],
        bookmark: &Bookmark,
        into_folder: Option<&str>,
    ) -> Result<(), BookmarkMutationError> {
        let Some(folder_id) = into_folder else {
            return Ok(());
        };

        let Some(folder) = find_bookmark(items, folder_id) else {
            return Err(BookmarkMutationError::InvalidTarget);
        };

        if !folder.is_folder() {
            return Err(BookmarkMutationError::InvalidTarget);
        }

        let Some(depth) = folder_depth_of(items, folder_id) else {
            return Err(BookmarkMutationError::InvalidTarget);
        };

        if depth.saturating_add(subtree_folder_depth(bookmark)) > Self::MAX_FOLDER_DEPTH {
            return Err(BookmarkMutationError::InvalidTarget);
        }

        Ok(())
    }

    /// 在锁边界内执行书签树结构化变更，并在释放内部状态锁后按需广播 `BookmarksUpdated`（含冲突重同步后的变更通知）。
    fn execute_structured_mutation<R>(
        &self,
        always_emit_on_ok: bool,
        after_ok_locked: impl FnOnce(&mut BookmarkState),
        mutate: impl FnOnce(
            &mut Vec<Bookmark>,
        ) -> Result<(R, Vec<StructuredCollectionOp>), BookmarkMutationError>,
    ) -> Result<(R, PersistenceDisposition), BookmarkMutationError> {
        self.execute_structured_mutation_with_options(
            always_emit_on_ok,
            false,
            after_ok_locked,
            mutate,
        )
    }

    /// 在锁边界内按是否要求立即落盘执行书签树结构化变更，并在释放内部状态锁后按需广播 `BookmarksUpdated`。
    fn execute_structured_mutation_with_options<R>(
        &self,
        always_emit_on_ok: bool,
        require_persisted: bool,
        after_ok_locked: impl FnOnce(&mut BookmarkState),
        mutate: impl FnOnce(
            &mut Vec<Bookmark>,
        ) -> Result<(R, Vec<StructuredCollectionOp>), BookmarkMutationError>,
    ) -> Result<(R, PersistenceDisposition), BookmarkMutationError> {
        let (result, event) = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");
            let (result, snapshot_changed) =
                self.update_items_structured_locked(&mut guard, require_persisted, mutate);

            let event = match &result {
                Ok((_, disposition)) => {
                    after_ok_locked(&mut guard);

                    (always_emit_on_ok
                        || snapshot_changed
                        || *disposition != PersistenceDisposition::Unchanged)
                        .then_some(CoreEngineEvent::BookmarksUpdated {
                            count: guard.items.len(),
                            missing_count: guard.missing.len(),
                        })
                }

                Err(_) => snapshot_changed.then_some(CoreEngineEvent::BookmarksUpdated {
                    count: guard.items.len(),
                    missing_count: guard.missing.len(),
                }),
            };

            (result, event)
        };

        if let Some(event) = event {
            self.emit(event);
        }

        result
    }

    /// 在持久化写锁内基于最新书签树执行结构化变更，严格保护损坏载荷不改内存、不入队也不发事件；
    /// 遇并发重放冲突时同步最新磁盘书签树到内存并返回 `(Err(Conflict), 内存快照是否发生变化)`；
    /// 当 `require_persisted` 为 `true` 且落盘失败时，保持内存不变且不入队，直接返回 `Err(WriteFailed)`。
    fn update_items_structured_locked<R>(
        &self,
        guard: &mut BookmarkState,
        require_persisted: bool,
        mutate: impl FnOnce(
            &mut Vec<Bookmark>,
        ) -> Result<(R, Vec<StructuredCollectionOp>), BookmarkMutationError>,
    ) -> (
        Result<(R, PersistenceDisposition), BookmarkMutationError>,
        bool,
    ) {
        let mut mutate = Some(mutate);
        let mut outcome: Option<Result<R, BookmarkMutationError>> = None;
        let mut next_snapshot: Option<Vec<Bookmark>> = None;

        let status = {
            let _write_guard = ActiveEngineWriteGuard::enter(&self.state);
            self.persistence.try_update_structured_data_with_options(
                Self::KEY,
                !require_persisted,
                &mut |entry| {
                    let mutator = mutate.take().expect("bookmark mutator runs once");

                    let mut latest = match entry {
                        RawDataEntry::Missing => Vec::new(),

                        RawDataEntry::Bytes(bytes) => match decode_bookmarks_json(bytes) {
                            Some(decoded) => decoded,
                            None => return StructuredMutationDecision::ProtectCorrupted,
                        },

                        RawDataEntry::Unusable => {
                            return StructuredMutationDecision::ProtectCorrupted;
                        }
                    };

                    match mutator(&mut latest) {
                        Ok((value, ops)) => {
                            if ops.is_empty() {
                                next_snapshot = Some(latest);
                                outcome = Some(Ok(value));
                                StructuredMutationDecision::Unchanged
                            } else if let Ok(encoded) = serde_json::to_vec(&latest) {
                                next_snapshot = Some(latest);
                                outcome = Some(Ok(value));
                                StructuredMutationDecision::Write {
                                    bytes: encoded,
                                    ops,
                                }
                            } else {
                                outcome = Some(Err(BookmarkMutationError::WriteFailed));
                                StructuredMutationDecision::Unchanged
                            }
                        }

                        Err(err) => {
                            next_snapshot = Some(latest);
                            outcome = Some(Err(err));
                            StructuredMutationDecision::Unchanged
                        }
                    }
                },
            )
        };

        if status == DataUpdateStatus::Protected {
            return (Err(BookmarkMutationError::CorruptedData), false);
        }

        // 同分桶写入可能顺带冲刷了兄弟键 `recentlyOpenedClearedDate`，直接以内存缓存 O(1) 同步。
        let latest_recents_cleared = self.persistence.date(Self::RECENTS_CLEARED_KEY);
        let recents_changed = guard.recents_cleared != latest_recents_cleared;

        if recents_changed {
            guard.recents_cleared = latest_recents_cleared;
            guard.revision = guard.revision.wrapping_add(1);
        }

        if status == DataUpdateStatus::Conflict {
            let synced = match self.persistence.data_load_state(Self::KEY) {
                DataLoadState::Missing => Some(Vec::new()),
                DataLoadState::Bytes(bytes) => decode_bookmarks_json(&bytes),
                DataLoadState::Unusable => None,
            };
            let changed = synced
                .map(|latest| Self::sync_and_prune_locked(guard, latest))
                .unwrap_or(false)
                || recents_changed;

            return (Err(BookmarkMutationError::Conflict), changed);
        }

        // 要求必须落盘时若目录锁或写盘失败，严禁把未落盘结果写入内存状态。
        if status == DataUpdateStatus::WriteFailed && require_persisted {
            return (Err(BookmarkMutationError::WriteFailed), recents_changed);
        }

        let snapshot_changed = next_snapshot
            .map(|snapshot| Self::sync_and_prune_locked(guard, snapshot))
            .unwrap_or(false)
            || recents_changed;

        let value = match outcome.unwrap_or(Err(BookmarkMutationError::WriteFailed)) {
            Ok(value) => value,
            Err(err) => return (Err(err), snapshot_changed),
        };

        let disposition = match status {
            DataUpdateStatus::Persisted => PersistenceDisposition::Persisted,
            DataUpdateStatus::WriteFailed => PersistenceDisposition::QueuedPending,
            DataUpdateStatus::Unchanged => PersistenceDisposition::Unchanged,
            DataUpdateStatus::Protected => {
                return (Err(BookmarkMutationError::CorruptedData), false);
            }
            DataUpdateStatus::Conflict => {
                return (Err(BookmarkMutationError::Conflict), snapshot_changed);
            }
        };

        (Ok((value, disposition)), snapshot_changed)
    }

    /// 将最新书签树同步到内存状态并裁剪已移除仓库的失效标记，返回可见状态是否发生变化。
    fn sync_and_prune_locked(guard: &mut BookmarkState, latest: Vec<Bookmark>) -> bool {
        let items_changed = guard.items != latest;
        guard.items = latest;

        let mut repos = Vec::new();
        collect_repositories(&guard.items, &mut repos);
        let locations: HashSet<EngineRepositoryLocation> = repos
            .into_iter()
            .filter_map(|bookmark| bookmark.location)
            .collect();

        let missing_before = guard.missing.len();
        let gone_before = guard.directory_gone.len();

        guard.missing.retain(|loc| locations.contains(loc));
        guard.directory_gone.retain(|loc| locations.contains(loc));

        let changed = items_changed
            || guard.missing.len() != missing_before
            || guard.directory_gone.len() != gone_before;

        if changed {
            guard.revision = guard.revision.wrapping_add(1);
        }

        changed
    }

    /// 向事件总线发出通知。
    fn emit(&self, event: CoreEngineEvent) {
        if let Some(bus) = &self.event_bus {
            bus.emit(event);
        }
    }
}

/// 异步读取单个仓库全部工作树的平台 / 宿主端口接口。
pub trait WorktreeReader: Send + Sync + 'static {
    /// 读取 `location` 的全部工作树；`allows_interaction` 为 `false` 时不触发交互式凭据提示。
    fn list_worktrees(
        &self,
        location: EngineRepositoryLocation,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Worktree>, String>> + Send>>;
}

/// 工作树读取结束回调签名（无论成功、失败或取消均调用，便于归还远端连接）。
pub type WorktreeFinishCallback = Arc<dyn Fn(EngineRepositoryLocation) + Send + Sync>;

/// 工作树协调引擎内部可变状态。
struct BookmarkWorktreesState {
    /// 每次 `reset()` 递增代数，防止旧任务写回结果。
    generation: u64,

    /// 已读到的仓库之外的工作树清单，按名称自然排序。
    lists: HashMap<EngineRepositoryLocation, Vec<Worktree>>,

    /// 进行中的读取任务取消令牌，用于按仓库位置去重。
    in_flight: HashMap<EngineRepositoryLocation, CancelToken>,

    /// 当前已展开工作树列表的仓库书签标识集合。
    expanded: HashSet<String>,
}

/// 仓库管理列表的工作树协调引擎：管理展开态持久化、按位置去重的异步非交互读取与取消重置。
pub struct BookmarkWorktreesEngine {
    /// 记展开状态的持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 异步工作树读取器。
    reader: Arc<dyn WorktreeReader>,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 每次读取结束（含成功、失败、取消）时的收尾回调。
    on_finish: Option<WorktreeFinishCallback>,

    /// 受互斥锁保护的协调状态。
    state: Arc<Mutex<BookmarkWorktreesState>>,

    /// 持久化分桶结算观察者强引用句柄，引擎销毁时自动失效。
    _settlement_observer: Arc<SettlementObserver>,
}

impl BookmarkWorktreesEngine {
    /// 展开了工作树的仓库书签列表在持久化存储里的键。
    pub const EXPANDED_KEY: &'static str = "repositoryListExpandedWorktrees";

    /// 创建工作树协调引擎，不立即触发读取。
    pub fn new(
        persistence: Arc<dyn PersistencePort>,
        reader: Arc<dyn WorktreeReader>,
        event_bus: Option<Arc<EngineEventBus>>,
        on_finish: Option<WorktreeFinishCallback>,
    ) -> Self {
        let expanded: HashSet<String> = persistence
            .string_array(Self::EXPANDED_KEY)
            .unwrap_or_default()
            .into_iter()
            .collect();

        let state = Arc::new(Mutex::new(BookmarkWorktreesState {
            generation: 0,
            lists: HashMap::new(),
            in_flight: HashMap::new(),
            expanded,
        }));

        let observer_state = Arc::clone(&state);
        let observer_persistence = Arc::clone(&persistence);
        let observer_bus = event_bus.clone();
        let observer: Arc<SettlementObserver> = Arc::new(move |settled_buckets| {
            if !settled_buckets.contains(&StorageBucket::RepositoryState) {
                return;
            }

            let next_expanded: HashSet<String> = observer_persistence
                .string_array(Self::EXPANDED_KEY)
                .unwrap_or_default()
                .into_iter()
                .collect();

            let changed = {
                let mut guard = observer_state.lock().expect("worktrees lock poisoned");

                if guard.expanded == next_expanded {
                    false
                } else {
                    guard.expanded = next_expanded;
                    true
                }
            };

            if changed && let Some(bus) = &observer_bus {
                bus.emit(CoreEngineEvent::WorktreeExpansionChanged);
            }
        });

        persistence.register_settlement_observer(Arc::downgrade(&observer));

        Self {
            persistence,
            reader,
            event_bus,
            on_finish,
            state,
            _settlement_observer: observer,
        }
    }

    /// 过滤当前仓库之外的非裸工作树，并按目录名称自然排序升序排列。
    pub fn others_of(items: &[Worktree]) -> Vec<Worktree> {
        let mut others: Vec<Worktree> = items
            .iter()
            .filter(|item| !item.is_current && !item.is_bare)
            .cloned()
            .collect();

        others.sort_by(|left, right| {
            natural_cmp(worktree_name(&left.path), worktree_name(&right.path))
        });
        others
    }

    /// 返回当前已缓存的工作树结果映射拷贝。
    pub fn lists(&self) -> HashMap<EngineRepositoryLocation, Vec<Worktree>> {
        self.state
            .lock()
            .expect("worktrees lock poisoned")
            .lists
            .clone()
    }

    /// 返回指定仓库已读取到的其它工作树列表。
    pub fn list_for(&self, location: &EngineRepositoryLocation) -> Option<Vec<Worktree>> {
        self.state
            .lock()
            .expect("worktrees lock poisoned")
            .lists
            .get(location)
            .cloned()
    }

    /// 返回当前正在进行中的工作树读取数量。
    pub fn in_flight_count(&self) -> usize {
        self.state
            .lock()
            .expect("worktrees lock poisoned")
            .in_flight
            .len()
    }

    /// 书签上次是否展开着工作树。
    pub fn is_expanded(&self, id: &str) -> bool {
        self.state
            .lock()
            .expect("worktrees lock poisoned")
            .expanded
            .contains(id)
    }

    /// 记录书签展开或收起状态；未发生变化时不写持久化也不发事件。
    pub fn set_expanded(&self, id: &str, expanded: bool) {
        {
            let mut guard = self.state.lock().expect("worktrees lock poisoned");

            let changed = if expanded {
                guard.expanded.insert(id.to_owned())
            } else {
                guard.expanded.remove(id)
            };

            if !changed {
                return;
            }
        }

        self.persistence
            .set_string_set_member(Self::EXPANDED_KEY, id, expanded);

        if let Some(latest) = self.persistence.string_array(Self::EXPANDED_KEY) {
            let mut guard = self.state.lock().expect("worktrees lock poisoned");
            guard.expanded = latest.into_iter().collect();
        }

        if let Some(bus) = &self.event_bus {
            bus.emit(CoreEngineEvent::WorktreeExpansionChanged);
        }
    }

    /// 从持久化端口重新加载工作树展开状态集合，变化时广播展开状态变更事件。
    pub fn reload(&self) {
        let next_expanded: HashSet<String> = self
            .persistence
            .string_array(Self::EXPANDED_KEY)
            .unwrap_or_default()
            .into_iter()
            .collect();

        let changed = {
            let mut guard = self.state.lock().expect("worktrees lock poisoned");

            if guard.expanded == next_expanded {
                false
            } else {
                guard.expanded = next_expanded;
                true
            }
        };

        if changed && let Some(bus) = &self.event_bus {
            bus.emit(CoreEngineEvent::WorktreeExpansionChanged);
        }
    }

    /// 读取还没有结果的仓库：正在读取的不重复发起，读取失败的允许下次再试。
    pub fn load(&self, locations: Vec<EngineRepositoryLocation>) {
        let mut to_spawn = Vec::new();

        {
            let mut guard = self.state.lock().expect("worktrees lock poisoned");
            let current_generation = guard.generation;

            for location in locations {
                if guard.lists.contains_key(&location) || guard.in_flight.contains_key(&location) {
                    continue;
                }

                let cancel = CancelToken::new();
                guard.in_flight.insert(location.clone(), cancel.clone());
                to_spawn.push((location, cancel, current_generation));
            }
        }

        for (location, cancel, spawned_generation) in to_spawn {
            let reader = Arc::clone(&self.reader);
            let state = Arc::clone(&self.state);
            let event_bus = self.event_bus.clone();
            let on_finish = self.on_finish.clone();

            runtime::spawn(async move {
                // 非用户直接发起的后台读取，禁止交互式凭据提示。
                let result = reader
                    .list_worktrees(location.clone(), false, cancel.clone())
                    .await;

                if let Some(finish) = on_finish {
                    finish(location.clone());
                }

                let should_emit = {
                    let mut guard = state.lock().expect("worktrees lock poisoned");

                    if guard.generation != spawned_generation || cancel.is_cancelled() {
                        false
                    } else {
                        guard.in_flight.remove(&location);

                        if let Ok(items) = result {
                            guard
                                .lists
                                .insert(location.clone(), Self::others_of(&items));
                        }

                        true
                    }
                };

                if should_emit && let Some(bus) = event_bus {
                    bus.emit(CoreEngineEvent::WorktreesUpdated { location });
                }
            });
        }
    }

    /// 停止全部进行中读取并清空已读结果。
    pub fn reset(&self) {
        let tokens: Vec<CancelToken> = {
            let mut guard = self.state.lock().expect("worktrees lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.lists.clear();
            guard.in_flight.drain().map(|(_, token)| token).collect()
        };

        for token in tokens {
            token.cancel();
        }
    }
}

impl Drop for BookmarkWorktreesEngine {
    fn drop(&mut self) {
        self.reset();
    }
}

/// 递归比较两棵书签子树的结构与内容是否一致（忽略 `last_opened` 打开时间差异）。
pub(crate) fn bookmark_subtree_matches(actual: &Bookmark, expected: &Bookmark) -> bool {
    actual.id == expected.id
        && actual.name == expected.name
        && actual.location == expected.location
        && actual.children.len() == expected.children.len()
        && actual
            .children
            .iter()
            .zip(&expected.children)
            .all(|(left, right)| bookmark_subtree_matches(left, right))
}

/// 收集书签节点及其全部后代节点的稳定标识集合。
pub(crate) fn collect_bookmark_ids(bookmark: &Bookmark, out: &mut HashSet<String>) {
    out.insert(bookmark.id.clone());

    for child in &bookmark.children {
        collect_bookmark_ids(child, out);
    }
}

/// 校验并归并嵌套删除目标列表：若同时选中祖先文件夹与其后代，校验快照内部一致性后折叠为互不相交的根级删除目标。
pub(crate) fn normalize_delete_targets(
    targets: &[BookmarkDeleteTarget],
) -> Result<Vec<BookmarkDeleteTarget>, BookmarkMutationError> {
    let mut unique: Vec<BookmarkDeleteTarget> = Vec::with_capacity(targets.len());
    let mut index_by_id: HashMap<String, usize> = HashMap::new();

    for target in targets {
        if let Some(&existing_index) = index_by_id.get(&target.bookmark.id) {
            let existing = &unique[existing_index];

            if existing.parent_id != target.parent_id
                || !bookmark_subtree_matches(&existing.bookmark, &target.bookmark)
            {
                return Err(BookmarkMutationError::Conflict);
            }

            continue;
        }

        index_by_id.insert(target.bookmark.id.clone(), unique.len());
        unique.push(target.clone());
    }

    let mut subsumed = vec![false; unique.len()];

    for (candidate_index, candidate) in unique.iter().enumerate() {
        for (ancestor_index, ancestor) in unique.iter().enumerate() {
            if candidate_index == ancestor_index {
                continue;
            }

            if let Some(nested) = find_bookmark(&ancestor.bookmark.children, &candidate.bookmark.id)
            {
                let expected_parent = find_parent(
                    &ancestor.bookmark.children,
                    &candidate.bookmark.id,
                    Some(&ancestor.bookmark.id),
                )
                .flatten();

                if expected_parent != candidate.parent_id
                    || !bookmark_subtree_matches(nested, &candidate.bookmark)
                {
                    return Err(BookmarkMutationError::Conflict);
                }

                subsumed[candidate_index] = true;
            }
        }
    }

    let mut normalized = Vec::new();
    let mut covered_ids = HashSet::new();

    for (index, target) in unique.into_iter().enumerate() {
        if subsumed[index] {
            continue;
        }

        let mut subtree_ids = HashSet::new();
        collect_bookmark_ids(&target.bookmark, &mut subtree_ids);

        if subtree_ids.iter().any(|id| covered_ids.contains(id)) {
            return Err(BookmarkMutationError::Conflict);
        }

        covered_ids.extend(subtree_ids);
        normalized.push(target);
    }

    Ok(normalized)
}

/// 按树的先序收集全部仓库书签。
fn collect_repositories(items: &[Bookmark], out: &mut Vec<Bookmark>) {
    for item in items {
        if item.is_folder() {
            collect_repositories(&item.children, out);
        } else {
            out.push(item.clone());
        }
    }
}

/// 递归查找指定标识的书签。
pub(crate) fn find_bookmark<'a>(items: &'a [Bookmark], id: &str) -> Option<&'a Bookmark> {
    for item in items {
        if item.id == id {
            return Some(item);
        }

        if let Some(found) = find_bookmark(&item.children, id) {
            return Some(found);
        }
    }

    None
}

/// 递归按位置查找第一个匹配的仓库书签。
pub(crate) fn find_bookmark_by_location<'a>(
    items: &'a [Bookmark],
    location: &EngineRepositoryLocation,
) -> Option<&'a Bookmark> {
    for item in items {
        if item.is_folder() {
            if let Some(found) = find_bookmark_by_location(&item.children, location) {
                return Some(found);
            }
        } else if item.location.as_ref() == Some(location) {
            return Some(item);
        }
    }

    None
}

/// 递归查找指定书签所属文件夹标识；外层 `None` 表示未找到，内层 `None` 表示在根层级。
pub(crate) fn find_parent(
    items: &[Bookmark],
    id: &str,
    current_folder: Option<&str>,
) -> Option<Option<String>> {
    for item in items {
        if item.id == id {
            return Some(current_folder.map(str::to_owned));
        }

        if let Some(found) = find_parent(&item.children, id, Some(&item.id)) {
            return Some(found);
        }
    }

    None
}

/// 获取指定文件夹的直接子项切片；`None` 返回根列表。
pub(crate) fn children_of<'a>(items: &'a [Bookmark], folder: Option<&str>) -> &'a [Bookmark] {
    match folder {
        None => items,
        Some(id) => find_bookmark(items, id)
            .map(|item| item.children.as_slice())
            .unwrap_or(&[]),
    }
}

/// 判断 `id` 是否位于文件夹 `folder` 内部（不论嵌套几层）。
fn is_inside(items: &[Bookmark], id: &str, folder: &str) -> bool {
    find_bookmark(items, folder).is_some_and(|parent| find_bookmark(&parent.children, id).is_some())
}

/// 原地修改指定标识的书签；找不到时不做改动。
pub(crate) fn update_bookmark(
    items: &mut [Bookmark],
    id: &str,
    change: impl FnOnce(&mut Bookmark),
) {
    let mut change = Some(change);
    update_bookmark_inner(items, id, &mut change);
}

/// 递归修改指定标识书签的内部实现。
fn update_bookmark_inner(
    items: &mut [Bookmark],
    id: &str,
    change: &mut Option<impl FnOnce(&mut Bookmark)>,
) {
    for item in items {
        if item.id == id {
            if let Some(apply) = change.take() {
                apply(item);
            }

            return;
        }

        update_bookmark_inner(&mut item.children, id, change);

        if change.is_none() {
            return;
        }
    }
}

/// 原地修改指定文件夹的子项列表；`None` 表示修改根列表。
pub(crate) fn update_children_of(
    items: &mut Vec<Bookmark>,
    folder: Option<&str>,
    change: impl FnOnce(&mut Vec<Bookmark>),
) {
    match folder {
        None => change(items),
        Some(id) => update_bookmark(items, id, |item| change(&mut item.children)),
    }
}

/// 移除指定集合中的书签并按先序返回；文件夹连同子项一并移除，不重复返回内部项。
pub(crate) fn remove_bookmarks(items: &mut Vec<Bookmark>, ids: &HashSet<&str>) -> Vec<Bookmark> {
    let mut removed = Vec::new();
    let mut kept = Vec::with_capacity(items.len());

    for mut item in std::mem::take(items) {
        if ids.contains(item.id.as_str()) {
            removed.push(item);
            continue;
        }

        removed.extend(remove_bookmarks(&mut item.children, ids));
        kept.push(item);
    }

    *items = kept;
    removed
}

/// 提取工作树路径最后一段作为展示名称，对齐 Swift `Worktree.name`。
fn worktree_name(path: &str) -> &str {
    path.split('/')
        .rfind(|segment| !segment.is_empty())
        .unwrap_or(path)
}

/// 获取当前系统 Unix 秒时间戳。
fn current_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// 迭代扫描 JSON 字节流的容器（`{` / `[`）最大嵌套深度，超过 `limit` 即返回 `false`。
pub(crate) fn json_nesting_depth_within(bytes: &[u8], limit: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for &byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }

            continue;
        }

        match byte {
            b'"' => in_string = true,

            b'{' | b'[' => {
                depth += 1;

                if depth > limit {
                    return false;
                }
            }

            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }

            _ => {}
        }
    }

    true
}

/// 在受控最大嵌套深度内解码书签树 JSON 并校验文件夹嵌套深度上限，突破 `serde_json` 默认 128 层限制同时避免栈溢出。
pub(crate) fn decode_bookmarks_json(bytes: &[u8]) -> Option<Vec<Bookmark>> {
    if !json_nesting_depth_within(bytes, BookmarkEngine::MAX_BOOKMARK_JSON_DEPTH) {
        return None;
    }

    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    deserializer.disable_recursion_limit();

    let bookmarks = Vec::<Bookmark>::deserialize(&mut deserializer).ok()?;
    deserializer.end().ok()?;

    if bookmarks
        .iter()
        .any(|item| subtree_folder_depth(item) > BookmarkEngine::MAX_FOLDER_DEPTH)
    {
        return None;
    }

    Some(bookmarks)
}

/// 返回指定文件夹在书签树中的嵌套层数（顶层文件夹为 `1`）。
pub(crate) fn folder_depth_of(items: &[Bookmark], id: &str) -> Option<usize> {
    folder_depth_inner(items, id, 1)
}

/// 递归计算文件夹层数的内部实现。
fn folder_depth_inner(items: &[Bookmark], id: &str, current_depth: usize) -> Option<usize> {
    for item in items {
        if item.id == id {
            return Some(current_depth);
        }

        if let Some(found) = folder_depth_inner(&item.children, id, current_depth + 1) {
            return Some(found);
        }
    }

    None
}

/// 计算单棵书签子树包含的最大文件夹层数（仓库叶节点为 `0`，空文件夹为 `1`）。
pub(crate) fn subtree_folder_depth(bookmark: &Bookmark) -> usize {
    if !bookmark.is_folder() {
        return 0;
    }

    let child_max = bookmark
        .children
        .iter()
        .map(subtree_folder_depth)
        .max()
        .unwrap_or(0);

    child_max.saturating_add(1)
}
