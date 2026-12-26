//! macOS 存量 `UserDefaults` 到跨平台分桶存储的只读一次性提取器。

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

use crate::engine::bookmarks::{
    Bookmark, BookmarkEngine, decode_bookmarks_json, json_nesting_depth_within,
};
use crate::engine::credentials::{PullRequestAssociations, PullRequestServices};
use crate::engine::host_aliases::HostAliasRecordsEngine;
use crate::engine::hosting_accounts::HostingAccountsEngine;
use crate::engine::mount_state::ServerLocalLocation;
use crate::engine::ports::PersistencePort;
use crate::engine::profiles::UserProfilesEngine;
use crate::engine::settings::EngineSettingsKey;
use crate::engine::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
use crate::engine::themes::ThemeEngine;
use crate::engine::toolbar::CustomToolbarButtonEngine;
use crate::engine::wire::EngineRepositoryLocation;

use super::wire::{MemoryValue, StorageBucket};

/// 旧版最近仓库列表键名（仅只读提取，绝不删除源键）。
const LEGACY_RECENT_REPOSITORIES_KEY: &str = "recentRepositories";

/// 更早版本本机最近仓库路径列表键名（仅只读提取，绝不删除源键）。
const LEGACY_RECENT_PATHS_KEY: &str = "recentRepositoryPaths";

/// 需要从旧存储迁移的全部跨平台布尔配置键。
const LEGACY_BOOL_KEYS: [&str; 40] = [
    EngineSettingsKey::DIFF_IGNORES_WHITESPACE,
    EngineSettingsKey::FETCH_ON_ENTER_REPOSITORY,
    EngineSettingsKey::SUBMODULE_ALWAYS_UPDATE,
    EngineSettingsKey::AUTO_RELOAD_REPOSITORY,
    EngineSettingsKey::OFFER_AUTO_STASH,
    EngineSettingsKey::STASH_INCLUDE_UNTRACKED,
    EngineSettingsKey::WARNS_DISCARDING_CHUNKS,
    EngineSettingsKey::SERVER_WARNS_DISCARDING_CHANGES,
    EngineSettingsKey::SERVER_WARNS_DELETING_PERMANENTLY,
    EngineSettingsKey::SERVER_WARNS_RESTORING_FILES,
    EngineSettingsKey::WARNS_EMPTY_COMMIT,
    EngineSettingsKey::OMITS_PATCH_PREFIXES,
    EngineSettingsKey::WORKING_COPY_SHOW_IGNORED,
    EngineSettingsKey::WORKING_COPY_SHOW_ASSUME_UNCHANGED,
    EngineSettingsKey::WORKING_COPY_SHOW_ONLY_CONFLICTS,
    EngineSettingsKey::FETCH_ALL_REMOTES,
    EngineSettingsKey::FETCH_PRUNE,
    EngineSettingsKey::FETCH_SUBMODULES,
    EngineSettingsKey::PULL_USE_REBASE,
    EngineSettingsKey::PULL_VERIFY_SIGNATURES,
    EngineSettingsKey::PUSH_ALL_TAGS,
    EngineSettingsKey::PUSH_RECURSE_SUBMODULES,
    EngineSettingsKey::MERGE_ALWAYS_CREATE_COMMIT,
    EngineSettingsKey::MERGE_AUTO_COMMIT,
    EngineSettingsKey::MERGE_VERIFY_SIGNATURES,
    EngineSettingsKey::COMMIT_WARNS_COMMENTS,
    EngineSettingsKey::COMMIT_STRIPS_COMMENTS,
    EngineSettingsKey::COMMIT_SIGN_OFF,
    "loginShellEnvironment",
    "historyComparesBranches",
    "historyShowGraph",
    "historySmallRows",
    "historyShowFirstParentOnly",
    "historySortByTopoOrder",
    "historySortByDate",
    "workingCopyDoubleClickOpensSubmodules",
    "diffToolCompareDirectory",
    "keepMergeBackups",
    "showWorktreesInRepositoryList",
    "showHostAliasesInRepositoryList",
];

/// 工作区双击动作偏好键名（字符串枚举 `"openFile"` / `"openDiff"`）。
pub(crate) const WORKING_COPY_DOUBLE_CLICK_ACTION_KEY: &str = "workingCopyDoubleClickAction";

/// 需要从旧存储迁移的全部跨平台整数配置键。
const LEGACY_INTEGER_KEYS: [&str; 9] = [
    EngineSettingsKey::HISTORY_PAGE_SIZE,
    EngineSettingsKey::DIFF_WARNING_KILOBYTES,
    EngineSettingsKey::DIFF_CONTEXT_LINES,
    EngineSettingsKey::AUTO_FETCH_INTERVAL,
    EngineSettingsKey::DEFAULT_MERGE_DIFF_MODE,
    EngineSettingsKey::STALE_BRANCH_INTERVAL,
    "historyAutoExpand",
    "historyGrouping",
    "workingCopyViewMode",
];

/// 需要从旧存储迁移的全部跨平台字符串配置键（含浅深色主题选择与工作区双击动作）。
const LEGACY_STRING_KEYS: [&str; 6] = [
    EngineSettingsKey::PUSH_SUBMODULE_MODE,
    ThemeEngine::LIGHT_KEY,
    ThemeEngine::DARK_KEY,
    "sshAgent",
    "gitExecutable",
    WORKING_COPY_DOUBLE_CLICK_ACTION_KEY,
];

/// 自定义本机环境变量键名。
const LEGACY_CUSTOM_ENV_VARS_KEY: &str = "customEnvironmentVariables";

/// 展开了工作树的仓库书签键名。
const LEGACY_EXPANDED_WORKTREES_KEY: &str = "repositoryListExpandedWorktrees";

/// 校验 `workingCopyDoubleClickAction` 字符串值是否属于合法枚举项。
pub(crate) fn is_valid_double_click_action(value: &str) -> bool {
    matches!(value, "openFile" | "openDiff")
}

/// 从旧存储只读提取有效的 `workingCopyDoubleClickAction` 值，供已完成 v1 迁移的存储做补偿回填。
pub(crate) fn extract_v2_double_click_action(legacy: &dyn PersistencePort) -> Option<String> {
    legacy
        .string(WORKING_COPY_DOUBLE_CLICK_ACTION_KEY)
        .filter(|value| is_valid_double_click_action(value))
}

/// 从存量只读持久化端口提取全量跨平台用户数据与核心配置，按目标分桶归类。
///
/// 该函数严格只调用 `legacy` 的读取方法，绝不调用任何 `set_*` 或 `remove_object`，
/// 以确保用户回滚到旧版应用时原 `UserDefaults` 中的全部存量数据保持完整可读。
/// 若旧源中存在书签或旧版最近仓库数据但解码失败，返回脱敏错误原因以阻止静默丢弃数据。
pub(crate) fn extract_legacy_snapshot(
    legacy: &dyn PersistencePort,
) -> Result<BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>, String> {
    let mut snapshot: BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>> = BTreeMap::new();

    extract_bookmarks(legacy, &mut snapshot)?;
    extract_user_data_blobs(legacy, &mut snapshot);
    extract_server_locations(legacy, &mut snapshot);
    extract_repository_state(legacy, &mut snapshot);
    extract_settings(legacy, &mut snapshot);

    Ok(snapshot)
}

/// 向目标分桶插入单条键值。
fn insert_entry(
    snapshot: &mut BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    key: &str,
    value: MemoryValue,
) {
    let bucket = StorageBucket::for_key(key);
    snapshot
        .entry(bucket)
        .or_default()
        .insert(key.to_owned(), value);
}

/// 提取书签树（兼容历史 `<host>:<path>` 字符串、旧版 Swift enum 位置、更早最近记录键）与最近打开清空时刻。
fn extract_bookmarks(
    legacy: &dyn PersistencePort,
    snapshot: &mut BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
) -> Result<(), String> {
    if let Some(raw_bytes) = legacy.data(BookmarkEngine::KEY) {
        let bookmarks = decode_legacy_bookmarks(&raw_bytes)
            .ok_or_else(|| "legacy_bookmarks_decode_failed".to_owned())?;
        let canonical = serde_json::to_vec(&bookmarks)
            .map_err(|_| "legacy_bookmarks_encode_failed".to_owned())?;

        insert_entry(
            snapshot,
            BookmarkEngine::KEY,
            MemoryValue::from_raw_data(canonical),
        );
    } else if let Some(migrated) = extract_older_recent_bookmarks(legacy)?
        && !migrated.is_empty()
    {
        let canonical = serde_json::to_vec(&migrated)
            .map_err(|_| "legacy_bookmarks_encode_failed".to_owned())?;

        insert_entry(
            snapshot,
            BookmarkEngine::KEY,
            MemoryValue::from_raw_data(canonical),
        );
    }

    if let Some(cleared) = legacy.date(BookmarkEngine::RECENTS_CLEARED_KEY)
        && cleared.is_finite()
    {
        insert_entry(
            snapshot,
            BookmarkEngine::RECENTS_CLEARED_KEY,
            MemoryValue::Date(cleared),
        );
    }

    Ok(())
}

/// 从更早版本的 `recentRepositories` 或 `recentRepositoryPaths` 构造根级书签列表。
fn extract_older_recent_bookmarks(
    legacy: &dyn PersistencePort,
) -> Result<Option<Vec<Bookmark>>, String> {
    if let Some(raw_bytes) = legacy.data(LEGACY_RECENT_REPOSITORIES_KEY) {
        let locations = decode_legacy_locations(&raw_bytes)
            .ok_or_else(|| "legacy_recent_repositories_decode_failed".to_owned())?;

        return Ok(Some(
            locations.into_iter().map(Bookmark::repository).collect(),
        ));
    }

    let Some(paths) = legacy.string_array(LEGACY_RECENT_PATHS_KEY) else {
        return Ok(None);
    };

    let bookmarks: Vec<Bookmark> = paths
        .into_iter()
        .filter(|path| !path.is_empty())
        .map(|path| Bookmark::repository(EngineRepositoryLocation::local(path)))
        .collect();

    Ok(Some(bookmarks))
}

/// 解码旧版书签树字节，按 `legacy_posix` 规则规范化字符串形式的位置（兼容深层书签树、`C:\...` 与单字母 SSH 别名 `b:/...`）。
fn decode_legacy_bookmarks(bytes: &[u8]) -> Option<Vec<Bookmark>> {
    if !json_nesting_depth_within(bytes, BookmarkEngine::MAX_BOOKMARK_JSON_DEPTH) {
        return None;
    }

    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    deserializer.disable_recursion_limit();

    let mut root = serde_json::Value::deserialize(&mut deserializer).ok()?;
    deserializer.end().ok()?;

    normalize_bookmark_tree_locations(&mut root);

    let normalized_bytes = serde_json::to_vec(&root).ok()?;
    decode_bookmarks_json(&normalized_bytes)
}

/// 解码旧版 `recentRepositories` 位置数组字节，按 `legacy_posix` 规则规范化字符串项。
fn decode_legacy_locations(bytes: &[u8]) -> Option<Vec<EngineRepositoryLocation>> {
    let mut root: serde_json::Value = serde_json::from_slice(bytes).ok()?;

    if let Some(items) = root.as_array_mut() {
        for item in items {
            normalize_location_value(item);
        }
    }

    serde_json::from_value::<Vec<EngineRepositoryLocation>>(root).ok()
}

/// 迭代遍历书签 JSON 节点，将其中的字符串型 `"location"` 字段规范化为显式结构化对象。
fn normalize_bookmark_tree_locations(root: &mut serde_json::Value) {
    let mut stack = vec![root];

    while let Some(node) = stack.pop() {
        let Some(items) = node.as_array_mut() else {
            continue;
        };

        for item in items {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };

            if let Some(location) = obj.get_mut("location") {
                normalize_location_value(location);
            }

            if let Some(children) = obj.get_mut("children") {
                stack.push(children);
            }
        }
    }
}

/// 将单条字符串形式的旧版仓库位置按 `legacy_posix: true` 解析为显式 `EngineRepositoryLocation` JSON 对象。
fn normalize_location_value(value: &mut serde_json::Value) {
    let Some(raw) = value.as_str() else {
        return;
    };

    if let Some(parsed) = EngineRepositoryLocation::parse_display_path(raw, None, true)
        && let Ok(structured) = serde_json::to_value(&parsed)
    {
        *value = structured;
    }
}

/// 提取用户身份档案、托管账号列表、PR 手动关联与自定义工具栏按钮。
fn extract_user_data_blobs(
    legacy: &dyn PersistencePort,
    snapshot: &mut BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
) {
    for key in [
        UserProfilesEngine::KEY,
        HostingAccountsEngine::KEY,
        PullRequestAssociations::KEY,
        CustomToolbarButtonEngine::KEY,
    ] {
        if let Some(bytes) = legacy.data(key) {
            insert_entry(snapshot, key, MemoryValue::from_raw_data(bytes));
        }
    }
}

/// 提取服务器本机位置配置，并将旧键 `serverLocalFolders` 中尚未覆盖的非空条目合并进 `serverLocalLocations`。
fn extract_server_locations(
    legacy: &dyn PersistencePort,
    snapshot: &mut BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
) {
    let mut merged: BTreeMap<String, BTreeMap<String, String>> = legacy
        .nested_string_dictionary(ServerLocalLocation::KEY)
        .unwrap_or_default()
        .into_iter()
        .map(|(repo, inner)| (repo, inner.into_iter().collect()))
        .collect();

    if let Some(legacy_folders) = legacy.string_dictionary(ServerLocalLocation::LEGACY_KEY) {
        for (repo, folder) in legacy_folders {
            if folder.is_empty() || merged.contains_key(&repo) {
                continue;
            }

            let mut record = BTreeMap::new();
            record.insert("method".to_owned(), "chosenFolder".to_owned());
            record.insert("folder".to_owned(), folder);
            merged.insert(repo, record);
        }
    }

    if !merged.is_empty() {
        insert_entry(
            snapshot,
            ServerLocalLocation::KEY,
            MemoryValue::NestedStringDictionary(merged),
        );
    }
}

/// 提取仓库级运行状态与自动维护时间戳。
fn extract_repository_state(
    legacy: &dyn PersistencePort,
    snapshot: &mut BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
) {
    if let Some(expanded) = legacy.string_array(LEGACY_EXPANDED_WORKTREES_KEY) {
        insert_entry(
            snapshot,
            LEGACY_EXPANDED_WORKTREES_KEY,
            MemoryValue::StringArray(expanded),
        );
    }

    if let Some(services) = legacy.string_dictionary(PullRequestServices::KEY) {
        insert_entry(
            snapshot,
            PullRequestServices::KEY,
            MemoryValue::StringDictionary(services.into_iter().collect()),
        );
    }

    if let Some(checks) = legacy.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY) {
        let filtered = filter_finite_double_map(checks);

        if !filtered.is_empty() {
            insert_entry(
                snapshot,
                BranchArchivingEngine::LAST_CHECK_KEY,
                MemoryValue::DoubleDictionary(filtered),
            );
        }
    }

    if let Some(fetches) = legacy.nested_double_dictionary(RemoteFetchTimesEngine::KEY) {
        let filtered = filter_finite_nested_double_map(fetches);

        if !filtered.is_empty() {
            insert_entry(
                snapshot,
                RemoteFetchTimesEngine::KEY,
                MemoryValue::NestedDoubleDictionary(filtered),
            );
        }
    }

    if let Some(view_modes) =
        legacy.integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
    {
        insert_entry(
            snapshot,
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            MemoryValue::IntegerDictionary(view_modes.into_iter().collect()),
        );
    }
}

/// 提取全部核心运行配置、主题选择、本机执行设置与跨平台视图设置。
fn extract_settings(
    legacy: &dyn PersistencePort,
    snapshot: &mut BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
) {
    for key in LEGACY_BOOL_KEYS {
        if let Some(value) = legacy.bool(key) {
            insert_entry(snapshot, key, MemoryValue::Bool(value));
        }
    }

    for key in LEGACY_INTEGER_KEYS {
        if let Some(value) = legacy.integer(key) {
            insert_entry(snapshot, key, MemoryValue::Integer(value));
        }
    }

    for key in LEGACY_STRING_KEYS {
        if let Some(value) = legacy.string(key) {
            insert_entry(snapshot, key, MemoryValue::String(value));
        }
    }

    if let Some(pairs) = legacy.string_pairs(LEGACY_CUSTOM_ENV_VARS_KEY) {
        insert_entry(
            snapshot,
            LEGACY_CUSTOM_ENV_VARS_KEY,
            MemoryValue::StringPairs(pairs),
        );
    }
}

/// 过滤非有限浮点数并将字典转换为有序 `BTreeMap`。
pub(crate) fn filter_finite_double_map(input: HashMap<String, f64>) -> BTreeMap<String, f64> {
    input
        .into_iter()
        .filter(|(_, value)| value.is_finite())
        .collect()
}

/// 过滤非有限浮点数并将嵌套字典转换为有序 `BTreeMap`。
pub(crate) fn filter_finite_nested_double_map(
    input: HashMap<String, HashMap<String, f64>>,
) -> BTreeMap<String, BTreeMap<String, f64>> {
    input
        .into_iter()
        .map(|(outer_key, inner)| (outer_key, filter_finite_double_map(inner)))
        .collect()
}
