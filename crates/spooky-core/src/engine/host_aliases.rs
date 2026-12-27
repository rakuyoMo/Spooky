//! SSH 主机别名改名时的跨存储联动迁移引擎：同步迁移书签树、六类仓库显示路径字典与安全凭据。

use std::collections::HashMap;

use crate::foundation::{DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic};
use crate::navigation::LocationKind;

use super::bookmarks::{BookmarkEngine, BookmarkMutationError};
use super::credentials::PullRequestServices;
use super::ports::{PersistencePort, SecretStorePort};
use super::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
use super::wire::EngineRepositoryLocation;

/// 主机别名跨存储迁移引擎的结构化诊断类别名。
const HOST_ALIASES_DIAGNOSTIC_CATEGORY: &str = "HostAliasRecordsEngine";

/// 主机别名改名时的跨存储迁移引擎。
pub struct HostAliasRecordsEngine;

impl HostAliasRecordsEngine {
    /// 远端主机凭据服务名前缀。
    pub const REMOTE_KEYCHAIN_PREFIX: &'static str = "com.rakuyo.spooky.remote.";

    /// 侧边栏展开状态的持久化键（由界面层按仓库显示路径保存）。
    pub const SIDEBAR_EXPANSION_KEY: &'static str = "sidebarExpansion";

    /// 服务器仓库本机访问方式与位置配置键（嵌套字符串字典）。
    pub const SERVER_LOCAL_LOCATIONS_KEY: &'static str = "serverLocalLocations";

    /// 旧版服务器仓库本机文件夹路径配置键（字符串字典）。
    pub const SERVER_LOCAL_FOLDERS_KEY: &'static str = "serverLocalFolders";

    /// 工作区列表 / 树状视图模式配置键（整数字典）。
    pub const WORKING_COPY_VIEW_MODES_KEY: &'static str = "workingCopyViewModes";

    /// 仅当显示路径属于 `old_alias` 远端主机时，重映射为 `new_alias` 的新显示路径；
    /// 对单字母别名 `b:/srv/lib` 显式按 `LocationKind::Remote` 解析，同时隔离 Windows 盘符 `b:\srv\repo` 与 Unix 本机 `/tmp/b:repo`。
    pub fn remap_display_path_key(id: &str, old_alias: &str, new_alias: &str) -> Option<String> {
        let remote_prefix = format!("{old_alias}:/");
        let kind = id
            .starts_with(&remote_prefix)
            .then_some(LocationKind::Remote);
        let location = EngineRepositoryLocation::parse_display_path(id, kind, false)?;

        if location.host() != Some(old_alias) {
            return None;
        }

        Some(EngineRepositoryLocation::remote(new_alias, location.path()).display_path())
    }

    /// 重命名字典中属于 `old_alias` 主机别名的仓库键；无任何键匹配时返回 `None`。
    pub fn remap_keys<V>(
        records: HashMap<String, V>,
        old_alias: &str,
        new_alias: &str,
    ) -> Option<HashMap<String, V>> {
        let remapped: Vec<(String, String)> = records
            .keys()
            .filter_map(|id| {
                Self::remap_display_path_key(id, old_alias, new_alias)
                    .map(|new_id| (id.clone(), new_id))
            })
            .collect();

        if remapped.is_empty() {
            return None;
        }

        let mut updated = records;
        let mut changed = false;

        for (old_id, new_id) in remapped {
            // 目标别名键已存在记录时保留目标数据，避免迁移覆盖已有配置。
            if updated.contains_key(&new_id) {
                continue;
            }

            if let Some(value) = updated.remove(&old_id) {
                updated.insert(new_id, value);
                changed = true;
            }
        }

        changed.then_some(updated)
    }

    /// 主机别名改名后，将书签树、六项按仓库显示路径键控的持久化字典与安全凭据一并迁移到新别名。
    pub fn rename(
        old_alias: &str,
        new_alias: &str,
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) {
        if old_alias.is_empty() || new_alias.is_empty() || old_alias == new_alias {
            return;
        }

        // 1. 书签里这台主机上的全部仓库按书签 ID + 原位置基线原子迁移到新别名，保留其他实例并发新增的无关书签。
        if let Err(err) = bookmarks.relocate_host_alias(old_alias, new_alias) {
            let reason = match err {
                BookmarkMutationError::CorruptedData => "corrupted_data",
                BookmarkMutationError::InvalidTarget => "invalid_target",
                BookmarkMutationError::Conflict => "conflict",
                BookmarkMutationError::WriteFailed => "write_failed",
            };

            emit_diagnostic(
                HOST_ALIASES_DIAGNOSTIC_CATEGORY,
                DiagnosticLevel::Error,
                "迁移主机别名对应的仓库书签失败",
                &[
                    DiagnosticEntry {
                        label: "reason".to_owned(),
                        value: DiagnosticField::Public(reason.to_owned()),
                    },
                    DiagnosticEntry {
                        label: "oldAlias".to_owned(),
                        value: DiagnosticField::Private(old_alias.to_owned()),
                    },
                    DiagnosticEntry {
                        label: "newAlias".to_owned(),
                        value: DiagnosticField::Private(new_alias.to_owned()),
                    },
                ],
            );

            // 书签迁移失败时立即中止后续字典与钥匙串搬迁，避免跨存储介质分裂。
            return;
        }

        // 2. 六类强类型仓库显示路径字典。
        rename_nested_string_dictionary(
            Self::SERVER_LOCAL_LOCATIONS_KEY,
            old_alias,
            new_alias,
            persistence,
        );
        rename_string_dictionary(
            Self::SERVER_LOCAL_FOLDERS_KEY,
            old_alias,
            new_alias,
            persistence,
        );
        rename_integer_dictionary(
            Self::WORKING_COPY_VIEW_MODES_KEY,
            old_alias,
            new_alias,
            persistence,
        );
        rename_nested_double_dictionary(
            RemoteFetchTimesEngine::KEY,
            old_alias,
            new_alias,
            persistence,
        );
        rename_string_dictionary(PullRequestServices::KEY, old_alias, new_alias, persistence);
        rename_double_dictionary(
            BranchArchivingEngine::LAST_CHECK_KEY,
            old_alias,
            new_alias,
            persistence,
        );

        // 3. 安全凭据存储中按主机别名隔离的用户名、密码与口令。
        secrets.move_items(
            &format!("{}{old_alias}", Self::REMOTE_KEYCHAIN_PREFIX),
            &format!("{}{new_alias}", Self::REMOTE_KEYCHAIN_PREFIX),
        );
    }
}

/// 迁移字符串字典中的主机别名键。
fn rename_string_dictionary(
    key: &str,
    old_alias: &str,
    new_alias: &str,
    persistence: &dyn PersistencePort,
) {
    persistence.update_string_dictionary(key, &mut |records| {
        HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
    });
}

/// 迁移整数字典中的主机别名键。
fn rename_integer_dictionary(
    key: &str,
    old_alias: &str,
    new_alias: &str,
    persistence: &dyn PersistencePort,
) {
    persistence.update_integer_dictionary(key, &mut |records| {
        HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
    });
}

/// 迁移浮点数字典中的主机别名键。
fn rename_double_dictionary(
    key: &str,
    old_alias: &str,
    new_alias: &str,
    persistence: &dyn PersistencePort,
) {
    persistence.update_double_dictionary(key, &mut |records| {
        HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
    });
}

/// 迁移嵌套字符串字典中的主机别名键。
fn rename_nested_string_dictionary(
    key: &str,
    old_alias: &str,
    new_alias: &str,
    persistence: &dyn PersistencePort,
) {
    persistence.update_nested_string_dictionary(key, &mut |records| {
        HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
    });
}

/// 迁移嵌套浮点数字典中的主机别名键。
fn rename_nested_double_dictionary(
    key: &str,
    old_alias: &str,
    new_alias: &str,
    persistence: &dyn PersistencePort,
) {
    persistence.update_nested_double_dictionary(key, &mut |records| {
        HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
    });
}
