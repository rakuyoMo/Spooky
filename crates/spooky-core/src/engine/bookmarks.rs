//! 仓库书签树、最近打开记录、旧版迁移、打开自动加入规则与列表工作树协调引擎。

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::references::worktrees::Worktree;
use crate::runtime::{self, CancelToken};

use super::ports::{
    CoreEngineEvent, DataLoadState, DataMutationDecision, DataUpdateStatus, EngineEventBus,
    PersistencePort, RawDataEntry,
};
use super::wire::{
    EngineRepositoryLocation, generate_uuid_v4_upper, natural_cmp, serde_opt_apple_date,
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
}

/// 跨窗口共享的无头仓库书签引擎：管理本机与服务器书签树、文件夹、最近打开时间与失效标记。
pub struct BookmarkEngine {
    /// 持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 受互斥锁保护的书签树状态。
    state: Mutex<BookmarkState>,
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

        Self {
            persistence,
            event_bus,
            state: Mutex::new(BookmarkState {
                items,
                recents_cleared,
                missing: HashSet::new(),
                directory_gone: HashSet::new(),
            }),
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

    /// 从持久化端口重新加载书签树与最近打开清空时刻，损坏或不可用时保持现有列表不变，变化时广播更新事件。
    pub fn reload(&self) {
        let next_recents_cleared = self.persistence.date(Self::RECENTS_CLEARED_KEY);
        let load_state = self.persistence.data_load_state(Self::KEY);

        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let next_items = match load_state {
                DataLoadState::Missing => Vec::new(),

                DataLoadState::Bytes(data) => match decode_bookmarks_json(&data) {
                    Some(decoded) => decoded,
                    None => guard.items.clone(),
                },

                DataLoadState::Unusable => guard.items.clone(),
            };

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

    /// 清空最近打开列表：记下清空时刻并写入存储，保留书签与各书签打开时间。
    pub fn clear_recently_opened(&self, at_unix_secs: Option<f64>) {
        let timestamp = at_unix_secs.unwrap_or_else(current_unix_secs);

        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");
            guard.recents_cleared = Some(timestamp);
            self.persistence
                .set_date(Self::RECENTS_CLEARED_KEY, timestamp);

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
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

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
    }

    /// 加入一个仓库书签；同一位置已有书签时不重复加入，直接返回已有标识。
    pub fn add(
        &self,
        location: EngineRepositoryLocation,
        into_folder: Option<&str>,
        at_index: Option<usize>,
    ) -> String {
        let (id, event) = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let (id, changed) = self.update_items_locked(&mut guard, |items| {
                if let Some(existing) = find_bookmark_by_location(items, &location) {
                    return ((existing.id.clone(), false), false);
                }

                let bookmark = Bookmark::repository(location);
                let id = bookmark.id.clone();
                Self::insert_into(items, vec![bookmark], into_folder, at_index);
                ((id, true), true)
            });

            let event = changed.then_some(CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            });
            (id, event)
        };

        if let Some(event) = event {
            self.emit(event);
        }

        id
    }

    /// 新建文件夹并返回其标识。
    pub fn add_folder(
        &self,
        name: &str,
        into_folder: Option<&str>,
        at_index: Option<usize>,
    ) -> String {
        let (id, event) = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let id = self.update_items_locked(&mut guard, |items| {
                let bookmark = Bookmark::folder(name);
                let id = bookmark.id.clone();
                Self::insert_into(items, vec![bookmark], into_folder, at_index);
                (id, true)
            });

            let event = CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            };
            (id, event)
        };

        self.emit(event);
        id
    }

    /// 记下仓库在窗口中打开的时间并移除失效标记；尚无书签的仓库追加到最外层末尾。
    pub fn record_opened(&self, location: EngineRepositoryLocation, at_unix_secs: Option<f64>) {
        let opened_at = at_unix_secs.unwrap_or_else(current_unix_secs);

        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            self.update_items_locked(&mut guard, |items| {
                let target_id = if let Some(existing) = find_bookmark_by_location(items, &location)
                {
                    existing.id.clone()
                } else {
                    let bookmark = Bookmark::repository(location.clone());
                    let id = bookmark.id.clone();
                    Self::insert_into(items, vec![bookmark], None, None);
                    id
                };

                update_bookmark(items, &target_id, |bookmark| {
                    bookmark.last_opened = Some(opened_at);
                });

                ((), true)
            });

            guard.missing.remove(&location);
            guard.directory_gone.remove(&location);

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
    }

    /// 书签位置经确认重定向到新位置时更新书签；目标已有书签时不改动。
    pub fn relocate(
        &self,
        location: &EngineRepositoryLocation,
        to_canonical: &EngineRepositoryLocation,
    ) {
        if location == to_canonical {
            return;
        }

        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let changed = self.update_items_locked(&mut guard, |items| {
                if find_bookmark_by_location(items, to_canonical).is_some() {
                    return (false, false);
                }

                let Some(original_id) =
                    find_bookmark_by_location(items, location).map(|b| b.id.clone())
                else {
                    return (false, false);
                };

                let default_name = location.leaf_name().to_owned();
                let canonical_name = to_canonical.leaf_name().to_owned();

                update_bookmark(items, &original_id, |bookmark| {
                    bookmark.location = Some(to_canonical.clone());

                    // 用户未改过的默认名称随新位置更新。
                    if bookmark.name == default_name {
                        bookmark.name = canonical_name.clone();
                    }
                });

                (true, true)
            });

            if !changed {
                return;
            }

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
    }

    /// 改名；去掉首尾空白后为空时不接受。
    pub fn rename(&self, id: &str, to_name: &str) {
        let trimmed = to_name.trim();

        if trimmed.is_empty() {
            return;
        }

        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let changed = self.update_items_locked(&mut guard, |items| {
                if find_bookmark(items, id).is_none() {
                    return (false, false);
                }

                update_bookmark(items, id, |bookmark| {
                    bookmark.name = trimmed.to_owned();
                });

                (true, true)
            });

            if !changed {
                return;
            }

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
    }

    /// 判断能否把指定书签移进目标文件夹：目标须为现有文件夹，且不能移进自身或子文件夹。
    pub fn can_move(&self, ids: &[String], into_folder: Option<&str>) -> bool {
        let guard = self.state.lock().expect("bookmark lock poisoned");
        Self::can_move_in(&guard.items, ids, into_folder)
    }

    /// 移动书签并保持原有先后顺序，自动扣减插槽前方被移走的同级项计数。
    pub fn move_bookmarks(
        &self,
        ids: &[String],
        into_folder: Option<&str>,
        at_index: Option<usize>,
    ) {
        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let changed = self.update_items_locked(&mut guard, |items| {
                if !Self::can_move_in(items, ids, into_folder) {
                    return (false, false);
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

                (true, true)
            });

            if !changed {
                return;
            }

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
    }

    /// 删除书签；文件夹连同子项一并删除。
    pub fn delete(&self, ids: &[String]) {
        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            let changed = self.update_items_locked(&mut guard, |items| {
                let id_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
                let removed = remove_bookmarks(items, &id_set);
                (!removed.is_empty(), !removed.is_empty())
            });

            if !changed {
                return;
            }

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
    }

    /// 按显示名自然排序指定文件夹的子项，不进入下一层；`None` 表示最外层。
    pub fn sort_children(&self, of_folder: Option<&str>) {
        let event = {
            let mut guard = self.state.lock().expect("bookmark lock poisoned");

            self.update_items_locked(&mut guard, |items| {
                update_children_of(items, of_folder, |children| {
                    children.sort_by(|left, right| {
                        natural_cmp(&left.display_name(), &right.display_name())
                    });
                });

                ((), true)
            });

            CoreEngineEvent::BookmarksUpdated {
                count: guard.items.len(),
                missing_count: guard.missing.len(),
            }
        };

        self.emit(event);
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
    fn can_move_in(items: &[Bookmark], ids: &[String], into_folder: Option<&str>) -> bool {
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

    /// 在给定书签树上插入节点到目标文件夹的指定索引；目标不存在或超出最大嵌套深度时落到最外层末尾。
    fn insert_into(
        items: &mut Vec<Bookmark>,
        bookmarks: Vec<Bookmark>,
        into_folder: Option<&str>,
        at_index: Option<usize>,
    ) {
        let inserted_folder_depth = bookmarks
            .iter()
            .map(subtree_folder_depth)
            .max()
            .unwrap_or(0);

        let valid_folder = into_folder.filter(|id| {
            find_bookmark(items, id).is_some_and(|b| b.is_folder())
                && folder_depth_of(items, id).is_some_and(|depth| {
                    depth.saturating_add(inserted_folder_depth) <= Self::MAX_FOLDER_DEPTH
                })
        });
        let position = if valid_folder == into_folder {
            at_index
        } else {
            None
        };

        update_children_of(items, valid_folder, |children| {
            let index = position.unwrap_or(children.len()).min(children.len());
            children.splice(index..index, bookmarks);
        });
    }

    /// 在持久化写锁内基于最新书签树执行变更，同步内存状态并清理已删除仓库的失效标记；遇到损坏或不可用载荷时保护原磁盘数据不覆盖。
    fn update_items_locked<R>(
        &self,
        guard: &mut BookmarkState,
        mutate: impl FnOnce(&mut Vec<Bookmark>) -> (R, bool),
    ) -> R {
        let mut mutate = Some(mutate);
        let mut outcome: Option<R> = None;

        let _ = self
            .persistence
            .try_update_data(Self::KEY, false, &mut |entry| {
                let mutator = mutate.take().expect("bookmark mutator runs once");

                match entry {
                    RawDataEntry::Missing => {
                        let mut latest = Vec::new();
                        let (value, changed) = mutator(&mut latest);
                        outcome = Some(value);
                        Self::sync_and_prune_locked(guard, latest);

                        if changed {
                            match serde_json::to_vec(&guard.items) {
                                Ok(bytes) => DataMutationDecision::Write(bytes),
                                Err(_) => DataMutationDecision::Unchanged,
                            }
                        } else {
                            DataMutationDecision::Unchanged
                        }
                    }

                    RawDataEntry::Bytes(bytes) => {
                        if let Some(mut latest) = decode_bookmarks_json(bytes) {
                            let (value, changed) = mutator(&mut latest);
                            outcome = Some(value);
                            Self::sync_and_prune_locked(guard, latest);

                            if changed {
                                match serde_json::to_vec(&guard.items) {
                                    Ok(encoded) => DataMutationDecision::Write(encoded),
                                    Err(_) => DataMutationDecision::Unchanged,
                                }
                            } else {
                                DataMutationDecision::Unchanged
                            }
                        } else {
                            let mut memory_items = guard.items.clone();
                            let (value, _) = mutator(&mut memory_items);
                            outcome = Some(value);
                            Self::sync_and_prune_locked(guard, memory_items);
                            DataMutationDecision::ProtectCorrupted
                        }
                    }

                    RawDataEntry::Unusable => {
                        let mut memory_items = guard.items.clone();
                        let (value, _) = mutator(&mut memory_items);
                        outcome = Some(value);
                        Self::sync_and_prune_locked(guard, memory_items);
                        DataMutationDecision::ProtectCorrupted
                    }
                }
            });

        outcome.expect("persistence try_update_data must invoke mutator")
    }

    /// 将最新书签树同步到内存状态并裁剪已移除仓库的失效标记。
    fn sync_and_prune_locked(guard: &mut BookmarkState, latest: Vec<Bookmark>) {
        guard.items = latest;

        let mut repos = Vec::new();
        collect_repositories(&guard.items, &mut repos);
        let locations: HashSet<EngineRepositoryLocation> = repos
            .into_iter()
            .filter_map(|bookmark| bookmark.location)
            .collect();

        guard.missing.retain(|loc| locations.contains(loc));
        guard.directory_gone.retain(|loc| locations.contains(loc));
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

        Self {
            persistence,
            reader,
            event_bus,
            on_finish,
            state: Arc::new(Mutex::new(BookmarkWorktreesState {
                generation: 0,
                lists: HashMap::new(),
                in_flight: HashMap::new(),
                expanded,
            })),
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
fn find_bookmark<'a>(items: &'a [Bookmark], id: &str) -> Option<&'a Bookmark> {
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
fn find_bookmark_by_location<'a>(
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
fn find_parent(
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
fn children_of<'a>(items: &'a [Bookmark], folder: Option<&str>) -> &'a [Bookmark] {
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
fn update_bookmark(items: &mut [Bookmark], id: &str, change: impl FnOnce(&mut Bookmark)) {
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
fn update_children_of(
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
fn remove_bookmarks(items: &mut Vec<Bookmark>, ids: &HashSet<&str>) -> Vec<Bookmark> {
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
fn folder_depth_of(items: &[Bookmark], id: &str) -> Option<usize> {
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
fn subtree_folder_depth(bookmark: &Bookmark) -> usize {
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
