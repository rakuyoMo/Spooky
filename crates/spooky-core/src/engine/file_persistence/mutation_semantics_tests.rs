//! 持久化变更语义测试：书签删除快照校验、清理取消保留队列、过期编辑防复活、部分清理行为与打开时间单调性。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::engine::bookmarks::{BookmarkDeleteTarget, BookmarkEngine, BookmarkMutationError};
use crate::engine::host_aliases::HostAliasRecordsEngine;
use crate::engine::ports::{
    InMemorySecretStore, PersistenceDisposition, PersistencePort, StorageCollectionError,
};
use crate::engine::profiles::{UserProfile, UserProfileError, UserProfilesEngine};
use crate::engine::settings::EngineSettingsKey;
use crate::engine::storage::RemoteFetchTimesEngine;
use crate::engine::toolbar::{CustomToolbarButton, CustomToolbarButtonEngine};
use crate::engine::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};

use super::wire::{STORAGE_LOCK_FILE_NAME, StorageBucket};
use super::{ClearExecutionOutcome, ClearRetryOutcome, FilePersistence, PersistenceFlushOutcome};

/// 测试结束后自动清理的隔离临时目录。
struct TempDir {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDir {
    /// 创建唯一隔离测试目录。
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", generate_uuid_v4_upper()));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    /// 返回目录路径引用。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 通过在目标路径创建同名目录阻塞后续文件锁或单文件操作。
fn block_with_dir(path: &Path) {
    let _ = fs::remove_file(path);
    fs::create_dir_all(path).expect("create blocking directory");
}

/// 在目标路径创建含占位文件的非空目录，使单文件删除在所有平台上确定性失败。
fn block_with_non_empty_dir(path: &Path) {
    let _ = fs::remove_file(path);
    fs::create_dir_all(path).expect("create non-empty blocking directory");
    fs::write(path.join("blocker"), b"blocked").expect("write blocker marker");
}

/// 移除用于故障注入的占位目录。
fn unblock_dir(path: &Path) {
    fs::remove_dir_all(path).expect("remove blocking directory");
}

#[test]
fn bookmark_delete_rejects_stale_empty_folder_snapshot_when_child_added_concurrently() {
    let dir = TempDir::new("spooky-bm-stale-delete");
    let cache = TempDir::new("spooky-bm-stale-delete-cache");

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

    // 实例 A 创建空文件夹 F 并落盘。
    let folder_id = bm_a
        .add_folder("FolderF", None, None)
        .expect("seed empty folder F")
        .id;

    // 另一实例 B 在文件夹 F 下新增子仓库书签 Child。
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    let child_location = EngineRepositoryLocation::local("/tmp/concurrent-child-repo");
    let child_outcome = bm_b
        .add(child_location.clone(), Some(&folder_id), None)
        .expect("instance B adds child bookmark under F");
    assert_eq!(child_outcome.disposition, PersistenceDisposition::Persisted);

    // 实例 A 仍持有旧内存快照（F 为空），尝试仅凭文件夹 ID 删除 F。
    assert!(
        bm_a.bookmark(&folder_id)
            .expect("folder F exists in A snapshot")
            .children
            .is_empty()
    );

    let delete_result = bm_a.delete(std::slice::from_ref(&folder_id));
    assert_eq!(
        delete_result,
        Err(BookmarkMutationError::Conflict),
        "deleting a folder with stale empty snapshot must return Conflict"
    );

    // 重开全新实例核对：文件夹 F 与实例 B 新增的 Child 均完整保留在磁盘上。
    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    let folder_on_disk = reopened_bm
        .bookmark(&folder_id)
        .expect("folder F must remain on disk");
    assert_eq!(folder_on_disk.children.len(), 1);
    assert_eq!(
        folder_on_disk.children[0].location.as_ref(),
        Some(&child_location)
    );
}

#[test]
fn cancel_pending_clear_all_preserves_pre_clear_queued_bookmark() {
    let dir = TempDir::new("spooky-cancel-clear-all-queue");
    let cache = TempDir::new("spooky-cancel-clear-all-queue-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);

    // 正常写入文件夹 A。
    let added_a = bm
        .add_folder("FolderA", None, None)
        .expect("persist folder A");
    assert_eq!(added_a.disposition, PersistenceDisposition::Persisted);

    // 阻断目录锁并新增书签 B，进入待写队列。
    block_with_dir(&lock_path);

    let added_b = bm
        .add_folder("FolderB", None, None)
        .expect("queue folder B while locked");
    assert_eq!(added_b.disposition, PersistenceDisposition::QueuedPending);

    // 保持目录锁阻断，执行全量清理失败后取消挂起清理。
    assert!(!p.clear_all(), "clear_all must fail while lock is blocked");
    p.cancel_pending_clears();

    // 释放目录锁并冲刷待写队列。
    unblock_dir(&lock_path);
    assert!(
        p.flush_pending_writes(),
        "flush_pending_writes must commit pre-clear queued bookmark"
    );

    // 重开新实例核对：A 与 B 均存在。
    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    let names: Vec<String> = reopened_bm
        .items()
        .into_iter()
        .map(|item| item.name)
        .collect();

    assert!(names.contains(&"FolderA".to_owned()));
    assert!(
        names.contains(&"FolderB".to_owned()),
        "queued bookmark B from before failed clear_all must survive cancel_pending_clears"
    );
}

#[test]
fn cancel_pending_reset_settings_preserves_pre_clear_queued_setting() {
    let dir = TempDir::new("spooky-cancel-reset-queue");
    let cache = TempDir::new("spooky-cancel-reset-queue-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    // 正常写入设置项 A。
    p.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

    // 阻断目录锁后写入设置项 B，进入待写队列。
    block_with_dir(&lock_path);
    p.set_bool(EngineSettingsKey::FETCH_ALL_REMOTES, true);

    // 保持目录锁阻断，执行重置设置失败后取消挂起清理。
    assert!(
        !p.reset_settings(),
        "reset_settings must fail while lock is blocked"
    );
    p.cancel_pending_clears();

    // 释放目录锁并冲刷待写队列。
    unblock_dir(&lock_path);
    assert!(
        p.flush_pending_writes(),
        "flush_pending_writes must commit pre-reset queued setting"
    );

    // 重开新实例核对：设置项 A 与 B 均保留。
    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(500)
    );
    assert_eq!(
        reopened.bool(EngineSettingsKey::FETCH_ALL_REMOTES),
        Some(true),
        "queued setting from before failed reset_settings must survive cancel_pending_clears"
    );
}

#[test]
fn stale_profile_copy_cannot_resurrect_concurrently_deleted_profile() {
    let dir = TempDir::new("spooky-stale-profile-save");
    let cache = TempDir::new("spooky-stale-profile-save-cache");

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles_a = UserProfilesEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

    // 实例 A 保存身份档案并持有编辑副本。
    let saved = profiles_a
        .save(UserProfile::new("Work", "Alice", "alice@example.com", None))
        .expect("instance A saves profile");
    assert_eq!(saved.disposition, PersistenceDisposition::Persisted);

    // 实例 B 删除该身份档案并落盘。
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles_b = UserProfilesEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    let deleted = profiles_b
        .delete(&saved.profile.id)
        .expect("instance B deletes profile");
    assert_eq!(deleted, PersistenceDisposition::Persisted);

    // 实例 A 修改过期编辑副本的标题后保存，不得复活已删除记录。
    let mut stale_copy = saved.profile;
    stale_copy.title = "Work Renamed".to_owned();

    let save_result = profiles_a.save(stale_copy);
    assert_eq!(
        save_result,
        Err(UserProfileError::Conflict),
        "saving a stale edited copy of a concurrently deleted profile must return Conflict"
    );

    // 重开新实例核对：磁盘记录数仍为 0。
    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_profiles =
        UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert_eq!(
        reopened_profiles.profiles().len(),
        0,
        "deleted profile must not be resurrected on disk"
    );
}

#[test]
fn stale_toolbar_button_copy_cannot_resurrect_concurrently_deleted_button() {
    let dir = TempDir::new("spooky-stale-button-save");
    let cache = TempDir::new("spooky-stale-button-save-cache");

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let buttons_a =
        CustomToolbarButtonEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

    // 实例 A 保存自定义工具栏按钮并持有编辑副本。
    let original = CustomToolbarButton::default_new("Deploy", "echo deploy");
    let saved = buttons_a
        .save(original.clone())
        .expect("instance A saves toolbar button");
    assert_eq!(saved, PersistenceDisposition::Persisted);

    // 实例 B 删除该按钮并落盘。
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let buttons_b =
        CustomToolbarButtonEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    let removed = buttons_b
        .remove(&original.id)
        .expect("instance B removes toolbar button");
    assert_eq!(removed, PersistenceDisposition::Persisted);

    // 实例 A 修改过期编辑副本名称后保存，不得复活已删除按钮。
    let mut stale_copy = original;
    stale_copy.name = "Deploy Updated".to_owned();

    let save_result = buttons_a.save(stale_copy);
    assert_eq!(
        save_result,
        Err(StorageCollectionError::Conflict),
        "saving a stale edited copy of a concurrently deleted button must return Conflict"
    );

    // 重开新实例核对：磁盘记录数仍为 0。
    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_buttons =
        CustomToolbarButtonEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert_eq!(
        reopened_buttons.buttons().len(),
        0,
        "deleted toolbar button must not be resurrected on disk"
    );
}

#[test]
fn partial_clear_failure_midway_removes_prior_bucket_and_retains_subsequent_bucket() {
    let dir = TempDir::new("spooky-partial-clear-midway");
    let cache = TempDir::new("spooky-partial-clear-midway-cache");

    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    // 分别写入书签、工具栏按钮与设置分桶。
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let _ = bm
        .add_folder("KeepFolder", None, None)
        .expect("seed bookmark");
    let buttons = CustomToolbarButtonEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let _ = buttons
        .save(CustomToolbarButton::default_new("Deploy", "echo deploy"))
        .expect("seed toolbar button");
    p.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

    // 将中间分桶 `toolbar-buttons.json` 置为非空目录，触发单个分桶删除失败。
    let toolbar_path = dir.path().join(StorageBucket::ToolbarButtons.file_name());
    block_with_non_empty_dir(&toolbar_path);

    assert_eq!(
        p.clear_all_outcome(),
        ClearExecutionOutcome::FailedPartiallyCompleted,
        "clear_all must report FailedPartiallyCompleted when prior/other buckets were deleted but toolbar-buttons.json failed"
    );
    assert!(p.has_partially_completed_pending_clear(false));
    p.cancel_pending_clears();
    assert!(!p.has_partially_completed_pending_clear(false));

    // 清理占位目录后重开：未受阻的书签与设置分桶已被逐桶删除，受阻路径在取消后保持稳定。
    unblock_dir(&toolbar_path);

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    assert!(
        reopened_bm.items().is_empty(),
        "unblocked bucket bookmarks.json was already removed during partial clear"
    );
    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        None,
        "unblocked bucket settings.json was also removed during per-bucket clear"
    );
}

#[test]
fn offline_record_opened_replay_preserves_newer_timestamp_and_recents_entry() {
    let dir = TempDir::new("spooky-record-opened-monotonic");
    let cache = TempDir::new("spooky-record-opened-monotonic-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let repo = EngineRepositoryLocation::local("/tmp/monotonic-opened-repo");

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

    // 先落盘书签，保证两实例操作同一书签记录。
    let added = bm_a
        .add(repo.clone(), None, None)
        .expect("seed repo bookmark");
    assert_eq!(added.disposition, PersistenceDisposition::Persisted);

    // 实例 A 在目录锁阻断时记录较旧打开时间 `1_700_000_010.0`。
    block_with_dir(&lock_path);

    let queued = bm_a
        .record_opened(repo.clone(), Some(1_700_000_010.0))
        .expect("queue offline record_opened");
    assert_eq!(queued, PersistenceDisposition::QueuedPending);

    // 释放目录锁后，实例 B 在 `1_700_000_015.0` 清空最近打开列表，并在 `1_700_000_020.0` 再次打开同一仓库。
    unblock_dir(&lock_path);

    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    bm_b.clear_recently_opened(Some(1_700_000_015.0));

    let newer = bm_b
        .record_opened(repo.clone(), Some(1_700_000_020.0))
        .expect("instance B records newer opened timestamp");
    assert_eq!(newer, PersistenceDisposition::Persisted);

    // 实例 A 冲刷挂起的离线操作。
    let _ = p_a.flush_pending_writes();

    // 重开新实例核对：最后打开时间不得倒退，且最近打开列表仍保留 1 条记录。
    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    let bookmark = reopened_bm
        .bookmark_for_location(&repo)
        .expect("repo bookmark must exist");
    assert_eq!(
        bookmark.last_opened,
        Some(1_700_000_020.0),
        "replaying older offline record_opened must not regress newer last_opened timestamp"
    );
    assert_eq!(
        reopened_bm.recently_opened().len(),
        1,
        "recently_opened must still include the repository opened after recentsCleared"
    );
}

#[test]
fn bookmark_delete_targets_covers_nested_multiselect_mutations_siblings_and_require_persisted() {
    let dir = TempDir::new("spooky-bm-delete-branches");
    let cache = TempDir::new("spooky-bm-delete-branches-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);

    // 1. 多选中仅 1 项发生并发改名，整批原子拒绝、不发生部分删除。
    let repo_one = EngineRepositoryLocation::local("/tmp/bm-branch-1");
    let repo_two = EngineRepositoryLocation::local("/tmp/bm-branch-2");
    let id_one = bm_a.add(repo_one.clone(), None, None).expect("add 1").id;
    let id_two = bm_a.add(repo_two.clone(), None, None).expect("add 2").id;

    let targets_multi = vec![
        BookmarkDeleteTarget {
            bookmark: bm_a.bookmark(&id_one).expect("snapshot 1"),
            parent_id: None,
        },
        BookmarkDeleteTarget {
            bookmark: bm_a.bookmark(&id_two).expect("snapshot 2"),
            parent_id: None,
        },
    ];

    bm_b.reload();
    bm_b.rename(&id_two, "RenamedByB").expect("B renames 2");

    assert_eq!(
        bm_a.delete_targets(&targets_multi, false),
        Err(BookmarkMutationError::Conflict)
    );
    assert!(
        bm_a.bookmark(&id_one).is_some(),
        "no partial delete on id_one"
    );
    assert_eq!(
        bm_a.bookmark(&id_two).expect("id_two synced").name,
        "RenamedByB"
    );

    // 2. 并发移位与并发重定位均被准确拒绝。
    let folder_dest = bm_a.add_folder("Dest", None, None).expect("add Dest").id;
    let target_move = BookmarkDeleteTarget {
        bookmark: bm_a.bookmark(&id_one).expect("snapshot 1 before move"),
        parent_id: None,
    };

    bm_b.reload();
    bm_b.move_bookmarks(std::slice::from_ref(&id_one), Some(&folder_dest), None)
        .expect("B moves id_one into Dest");

    assert_eq!(
        bm_a.delete_targets(&[target_move], false),
        Err(BookmarkMutationError::Conflict)
    );
    assert_eq!(
        bm_a.parent_of(&id_one).as_deref(),
        Some(folder_dest.as_str())
    );

    let target_relocate = BookmarkDeleteTarget {
        bookmark: bm_a.bookmark(&id_two).expect("snapshot 2 before relocate"),
        parent_id: None,
    };
    let relocated_loc = EngineRepositoryLocation::local("/tmp/bm-branch-2-canonical");
    bm_b.reload();
    bm_b.relocate(&repo_two, &relocated_loc)
        .expect("B relocates id_two");

    assert_eq!(
        bm_a.delete_targets(&[target_relocate], false),
        Err(BookmarkMutationError::Conflict)
    );

    // 3. 仅并发更新 `last_opened` 且在同一父文件夹下并发新增兄弟书签时，合法删除成功并保留兄弟书签。
    let parent_f = bm_a
        .add_folder("ParentF", None, None)
        .expect("add ParentF")
        .id;
    let child_del_loc = EngineRepositoryLocation::local("/tmp/bm-child-del");
    let child_del_id = bm_a
        .add(child_del_loc.clone(), Some(&parent_f), None)
        .expect("add child_del")
        .id;
    let del_target = BookmarkDeleteTarget {
        bookmark: bm_a.bookmark(&child_del_id).expect("snapshot child_del"),
        parent_id: Some(parent_f.clone()),
    };

    bm_b.reload();
    let sibling_loc = EngineRepositoryLocation::local("/tmp/bm-sibling-keep");
    let sibling_id = bm_b
        .add(sibling_loc.clone(), Some(&parent_f), None)
        .expect("B adds sibling under ParentF")
        .id;
    let root_sibling_id = bm_b
        .add_folder("RootSiblingByB", None, None)
        .expect("B adds root sibling")
        .id;
    bm_b.record_opened(child_del_loc, Some(1_700_000_555.0))
        .expect("B updates last_opened");

    assert_eq!(
        bm_a.delete_targets(&[del_target], true),
        Ok(PersistenceDisposition::Persisted)
    );
    assert!(bm_a.bookmark(&child_del_id).is_none());
    assert!(bm_a.bookmark(&sibling_id).is_some());
    assert!(bm_a.bookmark(&root_sibling_id).is_some());

    // 4. 嵌套选择（同时选中父文件夹与子书签）：一致快照归并删除；不一致快照报错。
    let nested_parent = bm_a
        .add_folder("NestedP", None, None)
        .expect("add NestedP")
        .id;
    let nested_child = bm_a
        .add(
            EngineRepositoryLocation::local("/tmp/bm-nested-child"),
            Some(&nested_parent),
            None,
        )
        .expect("add nested child")
        .id;

    let mut bad_child_snap = bm_a.bookmark(&nested_child).expect("child snap");
    bad_child_snap.name = "Tampered".to_owned();

    assert_eq!(
        bm_a.delete_targets(
            &[
                BookmarkDeleteTarget {
                    bookmark: bm_a.bookmark(&nested_parent).expect("parent snap"),
                    parent_id: None,
                },
                BookmarkDeleteTarget {
                    bookmark: bad_child_snap,
                    parent_id: Some(nested_parent.clone()),
                },
            ],
            false,
        ),
        Err(BookmarkMutationError::Conflict)
    );

    let good_nested_targets = vec![
        BookmarkDeleteTarget {
            bookmark: bm_a.bookmark(&nested_parent).expect("parent snap"),
            parent_id: None,
        },
        BookmarkDeleteTarget {
            bookmark: bm_a.bookmark(&nested_child).expect("child snap"),
            parent_id: Some(nested_parent.clone()),
        },
    ];

    // 5. `require_persisted = true` 在目录锁阻塞时不改内存、不入队，直接返回 `WriteFailed`。
    block_with_dir(&lock_path);
    assert_eq!(
        bm_a.delete_targets(&good_nested_targets, true),
        Err(BookmarkMutationError::WriteFailed)
    );
    assert!(bm_a.bookmark(&nested_parent).is_some());
    assert!(!p_a.has_pending_writes());
    unblock_dir(&lock_path);

    // 解除锁后正常落盘删除嵌套目标。
    assert_eq!(
        bm_a.delete_targets(&good_nested_targets, true),
        Ok(PersistenceDisposition::Persisted)
    );
    assert!(bm_a.bookmark(&nested_parent).is_none());
    assert!(bm_a.bookmark(&nested_child).is_none());
}

#[test]
fn offline_bookmark_delete_replay_detects_moved_out_descendant_orphan() {
    let dir = TempDir::new("spooky-bm-orphan-replay");
    let cache = TempDir::new("spooky-bm-orphan-replay-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

    let folder_id = bm_a.add_folder("FolderP", None, None).expect("seed P").id;
    let child_id = bm_a
        .add(
            EngineRepositoryLocation::local("/tmp/orphan-child"),
            Some(&folder_id),
            None,
        )
        .expect("seed child")
        .id;

    // 锁阻塞期间实例 A 离线删除文件夹 P（快照含子项）。
    block_with_dir(&lock_path);
    assert_eq!(
        bm_a.delete(std::slice::from_ref(&folder_id)),
        Ok(PersistenceDisposition::QueuedPending)
    );
    unblock_dir(&lock_path);

    // 实例 B 将子项移到顶层后删除已变空的文件夹 P。
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    bm_b.move_bookmarks(std::slice::from_ref(&child_id), None, None)
        .expect("B moves child to root");
    bm_b.delete(std::slice::from_ref(&folder_id))
        .expect("B deletes empty P");

    // 实例 A 重放：检测到快照后代仍存在于其它位置，返回 `Conflicted`。
    assert_eq!(
        p_a.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Conflicted
    );
    assert!(p_a.has_pending_conflict(BookmarkEngine::KEY));

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert!(reopened_bm.bookmark(&child_id).is_some());
}

#[test]
fn host_alias_rename_offline_merges_per_entry_without_clobbering_concurrent_records() {
    let dir = TempDir::new("spooky-host-alias-offline-merge");
    let cache = TempDir::new("spooky-host-alias-offline-merge-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
    let secrets = InMemorySecretStore::new();

    let _ = bm_a
        .add(
            EngineRepositoryLocation::remote("old", "/srv/app"),
            None,
            None,
        )
        .expect("seed remote bookmark");
    p_a.set_integer_dictionary_entry(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        "old:/srv/app",
        Some(1),
    );
    p_a.set_nested_double_dictionary_entry(
        RemoteFetchTimesEngine::KEY,
        "old:/srv/app",
        "origin",
        Some(1_700_000_100.0),
    );

    // 锁阻塞期间实例 A 执行主机别名改名 `old` -> `new`：书签仅排队时立即停止，不提前修改字典与凭据。
    block_with_dir(&lock_path);
    let outcome = HostAliasRecordsEngine::rename("old", "new", &bm_a, p_a.as_ref(), &secrets);
    assert_eq!(
        outcome,
        crate::engine::host_aliases::HostAliasMigrationOutcome::QueuedPending
    );
    unblock_dir(&lock_path);

    // 解锁后实例 B 并发写入无关主机 `other:/srv/lib` 的条目。
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    p_b.set_integer_dictionary_entry(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        "other:/srv/lib",
        Some(2),
    );
    p_b.set_nested_double_dictionary_entry(
        RemoteFetchTimesEngine::KEY,
        "other:/srv/lib",
        "origin",
        Some(1_700_000_200.0),
    );

    // 实例 A 先冲刷已排队书签，再显式重试主机别名迁移，重命名条目与并发新增条目必须同时保留。
    assert_eq!(
        p_a.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Succeeded
    );
    let pending = HostAliasRecordsEngine::pending_migrations(p_a.as_ref());
    assert_eq!(pending.len(), 1);
    assert_eq!(
        HostAliasRecordsEngine::retry(&pending[0].id, &bm_a, p_a.as_ref(), &secrets),
        crate::engine::host_aliases::HostAliasMigrationOutcome::Persisted
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let view_modes = reopened
        .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
        .expect("view modes present");
    assert_eq!(view_modes.get("old:/srv/app"), None);
    assert_eq!(view_modes.get("new:/srv/app"), Some(&1));
    assert_eq!(view_modes.get("other:/srv/lib"), Some(&2));

    let fetch_times = reopened
        .nested_double_dictionary(RemoteFetchTimesEngine::KEY)
        .expect("fetch times present");
    assert!(!fetch_times.contains_key("old:/srv/app"));
    assert_eq!(
        fetch_times
            .get("new:/srv/app")
            .and_then(|inner| inner.get("origin")),
        Some(&1_700_000_100.0)
    );
    assert_eq!(
        fetch_times
            .get("other:/srv/lib")
            .and_then(|inner| inner.get("origin")),
        Some(&1_700_000_200.0)
    );
}

#[test]
fn clear_cancel_and_retry_three_phase_timeline_isolation_covers_all_branches() {
    // 1. 并发写入无关标量键与同键冲突：无关键 C 与待写 B 均保留，同键 C 不被旧 B 覆盖。
    {
        let dir = TempDir::new("spooky-three-phase-scalar");
        let cache = TempDir::new("spooky-three-phase-scalar-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        p_a.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

        block_with_dir(&lock_path);
        p_a.set_bool(EngineSettingsKey::FETCH_ALL_REMOTES, true);
        p_a.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        // 连续两次清理失败后再取消，最初清理前排队的设置仍须保留。
        assert!(!p_a.reset_settings());
        assert!(!p_a.reset_settings());
        unblock_dir(&lock_path);

        // 另一实例并发修改同名键 `commitSignOff = false`，并写入无关新键 `fetchPrune = true`。
        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        p_b.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, false);
        p_b.set_bool(EngineSettingsKey::FETCH_PRUNE, true);

        p_a.cancel_pending_clears();
        assert_eq!(
            p_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(500)
        );
        assert_eq!(
            reopened.bool(EngineSettingsKey::FETCH_ALL_REMOTES),
            Some(true),
            "non-conflicting pre-clear B must survive consecutive failed clears and cancel"
        );
        assert_eq!(
            reopened.bool(EngineSettingsKey::FETCH_PRUNE),
            Some(true),
            "concurrent unrelated C must be preserved"
        );
        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(false),
            "concurrent same-key C must not be overwritten by stale pre-clear B"
        );
    }

    // 2. 书签清理挂起期间另一实例并发新增兄弟书签 C 与删除父文件夹 P：兄弟三者全留，被删父文件夹不复活且报冲突。
    {
        let dir = TempDir::new("spooky-three-phase-bookmarks");
        let cache = TempDir::new("spooky-three-phase-bookmarks-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

        let keep_a = bm_a.add_folder("KeepA", None, None).expect("seed A").id;
        let parent_p = bm_a.add_folder("ParentP", None, None).expect("seed P").id;

        block_with_dir(&lock_path);
        let queued_b = bm_a
            .add_folder("QueuedB", None, None)
            .expect("queue sibling B")
            .id;
        let _queued_child = bm_a
            .add(
                EngineRepositoryLocation::local("/tmp/child-under-deleted-p"),
                Some(&parent_p),
                None,
            )
            .expect("queue child under P");

        assert!(!p_a.clear_all());
        assert!(!p_a.clear_all());
        unblock_dir(&lock_path);

        // 另一实例新增无关兄弟 C 并删除父文件夹 P。
        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        let concurrent_c = bm_b
            .add_folder("ConcurrentC", None, None)
            .expect("B adds C")
            .id;
        bm_b.delete(std::slice::from_ref(&parent_p))
            .expect("B deletes P");

        p_a.cancel_pending_clears();
        assert!(p_a.has_pending_conflict(BookmarkEngine::KEY));
        assert_eq!(
            p_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Conflicted
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        assert!(reopened_bm.bookmark(&keep_a).is_some());
        assert!(reopened_bm.bookmark(&queued_b).is_some());
        assert!(reopened_bm.bookmark(&concurrent_c).is_some());
        assert!(
            reopened_bm.bookmark(&parent_p).is_none(),
            "concurrently deleted parent folder P must not be resurrected"
        );
    }

    // 3. `retry_pending_clears` 成功后，冲刷与重开绝不复活任何本应清理的 A 与 B。
    for keeping_data in [true, false] {
        let dir = TempDir::new("spooky-three-phase-retry-ok");
        let cache = TempDir::new("spooky-three-phase-retry-ok-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);

        p.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
        let _ = bm.add_folder("FolderA", None, None).expect("seed A");

        block_with_dir(&lock_path);
        p.set_bool(EngineSettingsKey::FETCH_ALL_REMOTES, true);
        let _ = bm.add_folder("FolderB", None, None).expect("queue B");

        if keeping_data {
            assert!(!p.reset_settings());
        } else {
            assert!(!p.clear_all());
        }

        unblock_dir(&lock_path);
        assert_eq!(
            p.retry_pending_clears(keeping_data),
            ClearRetryOutcome::Succeeded
        );
        assert_eq!(
            p.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

        assert_eq!(reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE), None);
        assert_eq!(reopened.bool(EngineSettingsKey::FETCH_ALL_REMOTES), None);

        if keeping_data {
            let names: Vec<String> = reopened_bm
                .items()
                .into_iter()
                .map(|item| item.name)
                .collect();
            assert!(names.contains(&"FolderA".to_owned()));
            assert!(names.contains(&"FolderB".to_owned()));
        } else {
            assert!(
                reopened_bm.items().is_empty(),
                "succeeded clear_all retry must never resurrect A or B"
            );
        }
    }
}

#[test]
fn explicit_create_and_update_matrix_prevents_overwrite_and_resurrection_for_profiles_buttons_and_themes()
 {
    use crate::engine::themes::ThemeEngine;

    // 1. UserProfilesEngine：`create` / `update` 全矩阵验证（新增不覆盖同 ID、编辑不覆盖他人修改、编辑不复活已删记录、幂等返回 Unchanged）。
    {
        let dir = TempDir::new("spooky-profile-base-matrix");
        let cache = TempDir::new("spooky-profile-base-matrix-cache");

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let prof_a = UserProfilesEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        let prof_b = UserProfilesEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);

        let created = prof_a
            .create(UserProfile::new("Work", "Alice", "alice@example.com", None))
            .expect("create profile")
            .profile;

        // 幂等重复 `create` 相同内容返回 `Unchanged`；同 ID 不同内容返回 `Conflict`。
        assert_eq!(
            prof_b
                .create(created.clone())
                .expect("idempotent create")
                .disposition,
            PersistenceDisposition::Unchanged
        );

        let mut same_id_diff = created.clone();
        same_id_diff.title = "Hijack".to_owned();
        assert_eq!(prof_b.create(same_id_diff), Err(UserProfileError::Conflict));

        // 幂等无修改 `update` 返回 `Unchanged`。
        assert_eq!(
            prof_a
                .update(&created, created.clone())
                .expect("unchanged update")
                .disposition,
            PersistenceDisposition::Unchanged
        );

        // B 基于基准更新成功，A 随后用旧基准更新必须报 `Conflict` 且不覆盖 B。
        let mut edited_b = created.clone();
        edited_b.name = "Alice B".to_owned();
        let saved_b = prof_b
            .update(&created, edited_b)
            .expect("B updates profile")
            .profile;

        let mut edited_a = created.clone();
        edited_a.name = "Alice A".to_owned();
        assert_eq!(
            prof_a.update(&created, edited_a),
            Err(UserProfileError::Conflict)
        );
        assert_eq!(prof_a.profiles(), vec![saved_b.clone()]);

        // B 删除后，A 基于 `saved_b` 再次编辑必须报 `Conflict` 绝不复活。
        prof_b.delete(&saved_b.id).expect("B deletes profile");
        let mut stale_after_delete = saved_b.clone();
        stale_after_delete.title = "Resurrected".to_owned();
        assert_eq!(
            prof_a.update(&saved_b, stale_after_delete),
            Err(UserProfileError::Conflict)
        );
        assert!(prof_a.profiles().is_empty());
    }

    // 2. CustomToolbarButtonEngine：同上全矩阵验证。
    {
        let dir = TempDir::new("spooky-button-base-matrix");
        let cache = TempDir::new("spooky-button-base-matrix-cache");

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let tb_a =
            CustomToolbarButtonEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        let tb_b =
            CustomToolbarButtonEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);

        let btn = CustomToolbarButton::default_new("Deploy", "echo 1");
        assert_eq!(
            tb_a.create(btn.clone()),
            Ok(PersistenceDisposition::Persisted)
        );
        assert_eq!(
            tb_b.create(btn.clone()),
            Ok(PersistenceDisposition::Unchanged)
        );

        let mut hijack = btn.clone();
        hijack.script = "echo hijack".to_owned();
        assert_eq!(tb_b.create(hijack), Err(StorageCollectionError::Conflict));

        let mut btn_b = btn.clone();
        btn_b.script = "echo b".to_owned();
        assert_eq!(
            tb_b.update(&btn, btn_b.clone()),
            Ok(PersistenceDisposition::Persisted)
        );

        let mut btn_a = btn.clone();
        btn_a.script = "echo a".to_owned();
        assert_eq!(
            tb_a.update(&btn, btn_a),
            Err(StorageCollectionError::Conflict)
        );
        assert_eq!(tb_a.button(&btn.id), Some(btn_b.clone()));

        tb_b.remove(&btn.id).expect("B deletes button");
        let mut resurrect = btn_b.clone();
        resurrect.name = "Resurrected".to_owned();
        assert_eq!(
            tb_a.update(&btn_b, resurrect),
            Err(StorageCollectionError::Conflict)
        );
        assert!(tb_a.buttons().is_empty());
    }

    // 3. ThemeEngine：自定义主题被外部删除后，`update` 与 `rename` 拒绝复活并同步刷新列表。
    {
        let dir = TempDir::new("spooky-theme-no-resurrect");
        let cache = TempDir::new("spooky-theme-no-resurrect-cache");
        let themes_dir = dir.path().join("Themes");

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let themes = ThemeEngine::new(
            themes_dir,
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Vec::new(),
            Some(Arc::new(|name| format!("{name} Copy"))),
            None,
        );

        let custom_a = themes
            .create("Custom One", true)
            .expect("create custom theme");
        let path_a = themes.file_path(&custom_a.id).expect("theme path");
        fs::remove_file(&path_a).expect("external delete custom theme");

        assert!(
            themes.update(&custom_a.id, |t| t.font_size = 18.0).is_err(),
            "updating externally deleted custom theme must fail"
        );
        assert!(!path_a.exists());
        assert!(!themes.themes().iter().any(|t| t.id == custom_a.id));

        let custom_b = themes
            .create("Custom Two", false)
            .expect("create second custom theme");
        let path_b = themes.file_path(&custom_b.id).expect("second theme path");
        fs::remove_file(&path_b).expect("external delete second custom theme");

        assert!(
            themes.rename(&custom_b.id, "Custom Two Renamed").is_err(),
            "renaming externally deleted custom theme must fail"
        );
        assert!(!path_b.exists());
        assert!(!themes.themes().iter().any(|t| t.id == custom_b.id));
    }
}

#[test]
fn clear_execution_and_retry_distinguish_not_started_partial_and_sticky_states() {
    // 1. 目录锁阻塞时 0 文件改动：返回 `FailedNotStarted`，重试受阻返回 `TransientFailure`。
    {
        let dir = TempDir::new("spooky-clear-not-started");
        let cache = TempDir::new("spooky-clear-not-started-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        p.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

        block_with_dir(&lock_path);
        assert_eq!(
            p.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        assert!(!p.has_partially_completed_pending_clear(true));
        assert_eq!(
            p.retry_pending_clears(true),
            ClearRetryOutcome::TransientFailure
        );

        unblock_dir(&lock_path);
        assert_eq!(p.retry_pending_clears(true), ClearRetryOutcome::Succeeded);
    }

    // 2. 归档目录内部分删除成功、部分受阻：报告 `FailedPartiallyCompleted`，连续重试保持粘性，并发新增归档转 `PartiallyCompletedConflicted`。
    {
        let dir = TempDir::new("spooky-clear-partial-sticky");
        let cache = TempDir::new("spooky-clear-partial-sticky-cache");

        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        p.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

        let activity_dir = dir.path().join("Activity");
        fs::create_dir_all(&activity_dir).expect("create Activity dir");
        let removable_file = activity_dir.join("a.json");
        let blocked_dir_as_json = activity_dir.join("b.json");
        fs::write(&removable_file, b"{\"a\":1}").expect("write removable archive");
        block_with_non_empty_dir(&blocked_dir_as_json);

        assert_eq!(
            p.clear_all_outcome(),
            ClearExecutionOutcome::FailedPartiallyCompleted
        );
        assert!(p.has_partially_completed_pending_clear(false));
        assert!(!removable_file.exists());

        // 连续重试且加目录锁阻塞：保持 `PartiallyCompletedFailure` 粘性。
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        block_with_dir(&lock_path);
        assert_eq!(
            p.retry_pending_clears(false),
            ClearRetryOutcome::PartiallyCompletedFailure
        );
        unblock_dir(&lock_path);

        // 解锁但目标归档仍不可验证/并发新增：进入 `PartiallyCompletedConflicted` 且保留并发新增归档。
        let concurrent_archive = activity_dir.join("c-concurrent.json");
        fs::write(&concurrent_archive, b"{\"c\":3}").expect("write concurrent archive");
        assert_eq!(
            p.retry_pending_clears(false),
            ClearRetryOutcome::PartiallyCompletedConflicted
        );
        assert!(concurrent_archive.exists());

        p.cancel_pending_clears();
        assert!(!p.has_partially_completed_pending_clear(false));
        unblock_dir(&blocked_dir_as_json);
    }
}

#[test]
fn record_opened_and_clear_recently_opened_enforce_monotonicity_identity_isolation_and_stable_order()
 {
    let dir = TempDir::new("spooky-opened-identity-bounds");
    let cache = TempDir::new("spooky-opened-identity-bounds-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let repo_a = EngineRepositoryLocation::local("/tmp/opened-repo-a");
    let repo_b = EngineRepositoryLocation::local("/tmp/opened-repo-b");

    let p_1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_1 = BookmarkEngine::new(Arc::clone(&p_1) as Arc<dyn PersistencePort>, None);

    // 1. 在线 `record_opened` 对较旧或相等时间戳返回 `Unchanged` 且绝不倒退时间。
    let id_1 = bm_1.add(repo_a.clone(), None, None).expect("add A").id;
    assert_eq!(
        bm_1.record_opened(repo_a.clone(), Some(1_700_000_200.0)),
        Ok(PersistenceDisposition::Persisted)
    );
    assert_eq!(
        bm_1.record_opened(repo_a.clone(), Some(1_700_000_100.0)),
        Ok(PersistenceDisposition::Unchanged)
    );
    assert_eq!(
        bm_1.record_opened(repo_a.clone(), Some(1_700_000_200.0)),
        Ok(PersistenceDisposition::Unchanged)
    );
    assert_eq!(
        bm_1.bookmark(&id_1).and_then(|b| b.last_opened),
        Some(1_700_000_200.0)
    );

    // 2. 删除后同路径新建不同 ID（`ID_2`）：旧 `ID_1` 的离线 `record_opened` 既不复活 `ID_1` 也不污染 `ID_2`。
    block_with_dir(&lock_path);
    assert_eq!(
        bm_1.record_opened(repo_a.clone(), Some(1_700_000_500.0)),
        Ok(PersistenceDisposition::QueuedPending)
    );
    unblock_dir(&lock_path);

    let p_2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_2 = BookmarkEngine::new(Arc::clone(&p_2) as Arc<dyn PersistencePort>, None);
    bm_2.delete(std::slice::from_ref(&id_1))
        .expect("B deletes ID_1");
    let id_2 = bm_2
        .add(repo_a.clone(), None, None)
        .expect("B recreates same path with new ID_2")
        .id;
    assert_ne!(id_1, id_2);
    assert_eq!(bm_2.bookmark(&id_2).and_then(|b| b.last_opened), None);

    assert_eq!(
        p_1.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Conflicted
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert!(reopened_bm.bookmark(&id_1).is_none());
    assert_eq!(
        reopened_bm.bookmark(&id_2).and_then(|b| b.last_opened),
        None,
        "stale offline record_opened for deleted ID_1 must never pollute recreated ID_2 at same path"
    );

    // 3. `clear_recently_opened` 在线与离线单调保护：较旧清空时间戳绝不倒退较新清空时间戳。
    p_1.clear_pending_for_key(BookmarkEngine::KEY);
    bm_1.reload();

    block_with_dir(&lock_path);
    assert_eq!(
        bm_1.clear_recently_opened(Some(1_700_000_300.0)),
        PersistenceDisposition::QueuedPending
    );
    unblock_dir(&lock_path);

    assert_eq!(
        bm_2.clear_recently_opened(Some(1_700_000_600.0)),
        PersistenceDisposition::Persisted
    );
    assert_eq!(
        bm_2.clear_recently_opened(Some(1_700_000_400.0)),
        PersistenceDisposition::Unchanged
    );

    let _ = p_1.flush_pending_writes_outcome();
    let reopened_cleared =
        FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        reopened_cleared.date(BookmarkEngine::RECENTS_CLEARED_KEY),
        Some(1_700_000_600.0)
    );

    // 4. `recently_opened` 相等时间戳确定稳定次序：重复无变更调用不改变排序。
    bm_2.reload();
    let _ = bm_2.add(repo_b.clone(), None, None).expect("add B");
    assert_eq!(
        bm_2.record_opened(repo_a.clone(), Some(1_700_000_900.0)),
        Ok(PersistenceDisposition::Persisted)
    );
    assert_eq!(
        bm_2.record_opened(repo_b.clone(), Some(1_700_000_900.0)),
        Ok(PersistenceDisposition::Persisted)
    );

    let first_order: Vec<String> = bm_2
        .recently_opened()
        .into_iter()
        .map(|item| item.id)
        .collect();
    assert_eq!(first_order.len(), 2);

    assert_eq!(
        bm_2.record_opened(repo_b, Some(1_700_000_900.0)),
        Ok(PersistenceDisposition::Unchanged)
    );
    let second_order: Vec<String> = bm_2
        .recently_opened()
        .into_iter()
        .map(|item| item.id)
        .collect();
    assert_eq!(first_order, second_order);
}

#[test]
fn reset_and_clear_not_found_bucket_preserves_pre_clear_pending_writes_on_later_failure_and_cancel()
{
    // 1. `reset_settings_outcome`：`settings.json` 尚未落盘（`NotFound`）但内存有排队写，
    //    `repository-state.json` 删除失败时返回 `FailedNotStarted`，点 Cancel 必须恢复 `settings.json` 的待写。
    {
        let dir = TempDir::new("spooky-h1-reset-notfound");
        let cache = TempDir::new("spooky-h1-reset-notfound-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let repo_state_path = dir.path().join(StorageBucket::RepositoryState.file_name());

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

        // 锁阻塞期间写入设置键，此时 `settings.json` 尚未落盘。
        block_with_dir(&lock_path);
        persistence.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 750);
        assert!(!persistence.bucket_path(StorageBucket::Settings).exists());
        unblock_dir(&lock_path);

        // 阻塞 `repository-state.json` 使 `reset_settings_outcome` 失败。
        block_with_non_empty_dir(&repo_state_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        // 取消清理后，`settings.json` 的清理前待写队列必须完整恢复并可正常冲刷落盘。
        persistence.cancel_pending_clears();
        unblock_dir(&repo_state_path);
        assert_eq!(
            persistence.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(750)
        );
        assert!(persistence.has_pending_writes());
        assert_eq!(
            persistence.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(750)
        );
    }

    // 2. `clear_all_outcome`：`bookmarks.json` 尚未落盘（`NotFound`）但有排队新文件夹，
    //    后续 `toolbar-buttons.json` 失败后点 Cancel 恢复待写；重做成功时彻底清除。
    {
        let dir = TempDir::new("spooky-h1-clear-notfound");
        let cache = TempDir::new("spooky-h1-clear-notfound-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let toolbar_path = dir.path().join(StorageBucket::ToolbarButtons.file_name());

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bookmarks =
            BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

        block_with_dir(&lock_path);
        let folder = bookmarks
            .add_folder("PreClearQueuedFolder", None, None)
            .expect("queue folder while locked");
        assert_eq!(folder.disposition, PersistenceDisposition::QueuedPending);
        assert!(!persistence.bucket_path(StorageBucket::Bookmarks).exists());
        unblock_dir(&lock_path);

        block_with_non_empty_dir(&toolbar_path);
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        persistence.cancel_pending_clears();
        unblock_dir(&toolbar_path);
        assert_eq!(
            persistence.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        assert_eq!(
            reopened_bm.bookmark(&folder.id).map(|b| b.name),
            Some("PreClearQueuedFolder".to_owned())
        );

        // 解除故障后再次清空成功，彻底清净。
        assert_eq!(
            reopened.clear_all_outcome(),
            ClearExecutionOutcome::Succeeded
        );
        assert!(!reopened.has_pending_writes());
        assert!(!reopened.bucket_path(StorageBucket::Bookmarks).exists());
    }
}

#[test]
fn flush_pending_writes_marks_partially_completed_when_removing_existing_bucket_while_other_fails()
{
    let dir = TempDir::new("spooky-h2-flush-partial");
    let cache = TempDir::new("spooky-h2-flush-partial-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
    let marker_path = dir.path().join(super::MIGRATION_FILE_NAME);

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bookmarks = BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
    let _ = bookmarks
        .add_folder("WillBeRemovedOnRetry", None, None)
        .expect("seed bookmark");
    persistence.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

    // 锁阻塞时发起 `clear_all_outcome` -> `FailedNotStarted`。
    block_with_dir(&lock_path);
    assert_eq!(
        persistence.clear_all_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );
    assert!(!persistence.has_partially_completed_pending_clear(false));
    unblock_dir(&lock_path);

    // 未经用户授权重试前，`flush_pending_writes_outcome` 绝不得删除磁盘分桶或置位部分完成标记。
    let flush_outcome = persistence.flush_pending_writes_outcome();
    assert_eq!(flush_outcome, PersistenceFlushOutcome::TransientFailure);
    assert!(persistence.bucket_path(StorageBucket::Bookmarks).exists());
    assert!(!persistence.has_partially_completed_pending_clear(false));

    // 用非空目录阻塞 `migration.json`（此时 `bookmarks.json` 与 `settings.json` 基准完好可删）。
    block_with_non_empty_dir(&marker_path);

    // 经 `retry_pending_clears(false)` 删除真实磁盘分桶后在 `migration.json` 写出受阻 -> 必须置位部分完成粘性标记。
    let retry_outcome = persistence.retry_pending_clears(false);
    assert_eq!(retry_outcome, ClearRetryOutcome::PartiallyCompletedFailure);
    assert!(!persistence.bucket_path(StorageBucket::Bookmarks).exists());
    assert!(persistence.has_partially_completed_pending_clear(false));
    assert!(persistence.has_partially_completed_pending_clear(true));

    unblock_dir(&marker_path);
}

#[test]
fn unmigrated_reset_and_clear_partial_failure_cancel_keeps_legacy_suppression_accurate() {
    use crate::engine::ports::InMemoryPersistence;
    use crate::engine::storage::BranchArchivingEngine;

    // 1. 反例 A（Reset 完全未删 + Cancel）：`settings.json` 不可删，不得把 `legacy_settings_suppressed = true` 写入磁盘；
    //    Cancel 后旧源设置仍可读（含重开实例）。
    {
        let dir = TempDir::new("spooky-h3-reset-not-deleted");
        let cache = TempDir::new("spooky-h3-reset-not-deleted-cache");
        let settings_path = dir.path().join(StorageBucket::Settings.file_name());

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        assert_eq!(persistence.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));

        block_with_non_empty_dir(&settings_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        persistence.cancel_pending_clears();
        unblock_dir(&settings_path);

        assert_eq!(
            persistence.bool(EngineSettingsKey::FETCH_PRUNE),
            Some(true),
            "unmodified settings.json must keep legacy fallback after cancel"
        );

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        assert_eq!(
            reopened.bool(EngineSettingsKey::FETCH_PRUNE),
            Some(true),
            "reopened unmigrated instance must not be polluted by cancelled reset"
        );
    }

    // 2. 反例 A2（Reset 删掉 `settings.json`、`repository-state.json` 失败 + Cancel）：
    //    已实际删掉的 `settings.json` 不可从旧源复活，未删的 `repository-state.json` 保留旧源回退。
    {
        let dir = TempDir::new("spooky-h3-reset-partial-deleted");
        let cache = TempDir::new("spooky-h3-reset-partial-deleted-cache");
        let repo_state_path = dir.path().join(StorageBucket::RepositoryState.file_name());

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        legacy.set_double_dictionary(
            BranchArchivingEngine::LAST_CHECK_KEY,
            std::collections::HashMap::from([("/legacy-repo".to_owned(), 42.0)]),
        );

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        // 先落盘 `settings.json`，令其在重置中被实际删除。
        persistence.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
        assert!(persistence.bucket_path(StorageBucket::Settings).exists());

        block_with_non_empty_dir(&repo_state_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedPartiallyCompleted
        );

        persistence.cancel_pending_clears();
        unblock_dir(&repo_state_path);

        assert_eq!(
            persistence.bool(EngineSettingsKey::FETCH_PRUNE),
            None,
            "already-deleted settings bucket must not resurrect legacy settings after cancel"
        );
        assert_eq!(
            persistence.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            Some(std::collections::HashMap::from([(
                "/legacy-repo".to_owned(),
                42.0
            )])),
            "untouched repository-state bucket must retain legacy fallback after cancel"
        );

        // 重开并执行迁移，已删的 `settings.json` 依然不可从旧源复活。
        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), None);
        assert!(reopened.migrate());
        assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), None);
        assert_eq!(
            reopened.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            Some(std::collections::HashMap::from([(
                "/legacy-repo".to_owned(),
                42.0
            )]))
        );
    }

    // 3. 反例 B（Clear 部分失败 + Cancel）：`bookmarks.json` 已删而 `toolbar-buttons.json` 失败，
    //    绝不提前删除 `.migration-pending.json`，Cancel 后已删旧键与已删书签分桶均不复活，未删分桶保持原样。
    {
        let dir = TempDir::new("spooky-h3-clear-partial");
        let cache = TempDir::new("spooky-h3-clear-partial-cache");
        let toolbar_path = dir.path().join(StorageBucket::ToolbarButtons.file_name());
        let pending_path = dir.path().join(".migration-pending.json");

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        let legacy_bm = BookmarkEngine::new(Arc::clone(&legacy) as Arc<dyn PersistencePort>, None);
        let _ = legacy_bm
            .add_folder("LegacyBookmarkFolder", None, None)
            .expect("seed legacy bookmark");
        let legacy_tb =
            CustomToolbarButtonEngine::new(Arc::clone(&legacy) as Arc<dyn PersistencePort>, None);
        let _ = legacy_tb
            .create(CustomToolbarButton {
                id: generate_uuid_v4_upper(),
                symbol: "hammer".to_owned(),
                name: "LegacyButton".to_owned(),
                script: "echo legacy".to_owned(),
            })
            .expect("seed legacy button");

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        // 先显式删除旧源中的 `FETCH_PRUNE`（写入 `.migration-pending.json`），再在新存储中写入书签分桶。
        persistence.remove_object(EngineSettingsKey::FETCH_PRUNE);
        assert!(pending_path.exists());
        assert_eq!(persistence.bool(EngineSettingsKey::FETCH_PRUNE), None);

        let bm = BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
        let _ = bm
            .add_folder("NewDiskBookmarkFolder", None, None)
            .expect("seed disk bookmark");
        assert!(persistence.bucket_path(StorageBucket::Bookmarks).exists());

        // 阻塞 `toolbar-buttons.json`，触发部分清理失败。
        block_with_non_empty_dir(&toolbar_path);
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedPartiallyCompleted
        );
        assert!(
            pending_path.exists(),
            ".migration-pending.json must not be deleted before clear_all completely succeeds"
        );

        // 用户点 Cancel：已删旧键与已删书签分桶绝不复活，未删的工具栏分桶保留旧源回退。
        persistence.cancel_pending_clears();
        unblock_dir(&toolbar_path);

        assert_eq!(persistence.bool(EngineSettingsKey::FETCH_PRUNE), None);
        bm.reload();
        assert!(
            bm.items().is_empty(),
            "deleted bookmarks bucket must not resurrect legacy bookmarks on cancel"
        );

        let tb = CustomToolbarButtonEngine::new(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            None,
        );
        assert_eq!(tb.buttons().len(), 1);
        assert_eq!(tb.buttons()[0].name, "LegacyButton");

        // 重开全新未迁移实例核对持久化一致性。
        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), None);
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        assert!(reopened_bm.items().is_empty());
        let reopened_tb =
            CustomToolbarButtonEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        assert_eq!(reopened_tb.buttons().len(), 1);
    }
}

#[test]
fn write_monotonic_max_date_unlocked_fallback_does_not_queue_ghost_pending_when_not_advancing() {
    let dir = TempDir::new("spooky-m3-maxdate-ghost");
    let cache = TempDir::new("spooky-m3-maxdate-ghost-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    assert_eq!(
        persistence
            .set_monotonic_max_date_with_disposition(BookmarkEngine::RECENTS_CLEARED_KEY, 1_000.0),
        PersistenceDisposition::Persisted
    );
    assert!(!persistence.has_pending_writes());

    // 锁阻塞时传入较旧或相等时间戳：必须返回 `Unchanged` 且不插入幽灵 `PendingWriteOp::MaxDate`。
    block_with_dir(&lock_path);
    assert_eq!(
        persistence
            .set_monotonic_max_date_with_disposition(BookmarkEngine::RECENTS_CLEARED_KEY, 900.0),
        PersistenceDisposition::Unchanged
    );
    assert_eq!(
        persistence
            .set_monotonic_max_date_with_disposition(BookmarkEngine::RECENTS_CLEARED_KEY, 1_000.0),
        PersistenceDisposition::Unchanged
    );
    assert!(!persistence.has_pending_writes());

    // 传入更新时间戳时正常入队 `QueuedPending`。
    assert_eq!(
        persistence
            .set_monotonic_max_date_with_disposition(BookmarkEngine::RECENTS_CLEARED_KEY, 1_200.0),
        PersistenceDisposition::QueuedPending
    );
    assert!(persistence.has_pending_writes());
    unblock_dir(&lock_path);
}

#[test]
fn interleaved_clear_all_and_reset_preserves_saved_migration_pending_until_all_clears_finish() {
    use crate::engine::ports::InMemoryPersistence;

    let dir = TempDir::new("spooky-m4-interleaved-clear-reset");
    let cache = TempDir::new("spooky-m4-interleaved-clear-reset-cache");
    let bookmarks_path = dir.path().join(StorageBucket::Bookmarks.file_name());

    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    let legacy_tb =
        CustomToolbarButtonEngine::new(Arc::clone(&legacy) as Arc<dyn PersistencePort>, None);
    let _ = legacy_tb
        .create(CustomToolbarButton {
            id: generate_uuid_v4_upper(),
            symbol: "play".to_owned(),
            name: "KeepLegacyBtn".to_owned(),
            script: "echo keep".to_owned(),
        })
        .expect("seed legacy button");

    let persistence = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    // 1. 阻塞 `bookmarks.json` 使 `clear_all_outcome` 挂起（记录 `saved_migration_pending_for_clear`）。
    block_with_non_empty_dir(&bookmarks_path);
    assert_eq!(
        persistence.clear_all_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );

    // 2. 交错调用 `reset_settings_outcome` 成功；此时 `bookmarks.json` 仍在挂起清理中，
    //    `saved_migration_pending_for_clear` 绝不可被提前清空。
    assert_eq!(
        persistence.reset_settings_outcome(),
        ClearExecutionOutcome::Succeeded
    );

    // 3. 随后取消清理：`legacy_all_suppressed` 干净恢复为 `false`，旧源用户数据工具栏按钮依然可读。
    persistence.cancel_pending_clears();
    unblock_dir(&bookmarks_path);

    let tb =
        CustomToolbarButtonEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
    assert_eq!(tb.buttons().len(), 1);
    assert_eq!(tb.buttons()[0].name, "KeepLegacyBtn");
}

#[test]
fn user_profile_update_accepts_legacy_title_with_surrounding_whitespace() {
    let dir = TempDir::new("spooky-l1-profile-whitespace-title");
    let cache = TempDir::new("spooky-l1-profile-whitespace-title-cache");
    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    let legacy_profile = UserProfile {
        id: generate_uuid_v4_upper(),
        title: "  Legacy Spaced Title  ".to_owned(),
        name: "Alice".to_owned(),
        email: "alice@example.com".to_owned(),
        signing_key: None,
    };
    let raw = serde_json::to_vec(&vec![legacy_profile.clone()]).expect("encode legacy profile");
    persistence.set_data(UserProfilesEngine::KEY, raw);

    let engine =
        UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
    let loaded = engine.profiles()[0].clone();
    assert_eq!(loaded.title, "  Legacy Spaced Title  ");

    let mut edited = loaded.clone();
    edited.name = "Alice Updated".to_owned();

    let saved = engine
        .update(&loaded, edited)
        .expect("updating legacy profile with surrounding whitespace in title must succeed");
    assert_eq!(saved.profile.title, "Legacy Spaced Title");
    assert_eq!(saved.profile.name, "Alice Updated");
}

#[test]
fn clear_recently_opened_does_not_advance_memory_when_bookmarks_bucket_corrupted() {
    let dir = TempDir::new("spooky-l2-corrupt-recents");
    let cache = TempDir::new("spooky-l2-corrupt-recents-cache");
    let bookmarks_path = dir.path().join(StorageBucket::Bookmarks.file_name());

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bookmarks = BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

    let repo = EngineRepositoryLocation::local("/tmp/corrupt-recents-repo");
    let _ = bookmarks.add(repo.clone(), None, None).expect("seed repo");
    assert_eq!(
        bookmarks.record_opened(repo.clone(), Some(1_700_000_100.0)),
        Ok(PersistenceDisposition::Persisted)
    );
    assert_eq!(bookmarks.recently_opened().len(), 1);

    // 破坏磁盘上的 `bookmarks.json` 后调用 `clear_recently_opened`：不得在内存中伪造推进 `recents_cleared`。
    fs::write(&bookmarks_path, b"{ corrupted json").expect("write corrupted bookmarks bucket");

    assert_eq!(
        bookmarks.clear_recently_opened(Some(1_700_000_500.0)),
        PersistenceDisposition::Unchanged
    );
    assert_eq!(
        bookmarks.recently_opened().len(),
        1,
        "corrupted bookmarks bucket must not advance in-memory recents_cleared and hide recent entries"
    );
}

#[test]
fn pending_reset_settings_does_not_flush_suppress_legacy_settings_during_unrelated_write_or_flush()
{
    use crate::engine::ports::InMemoryPersistence;

    let dir = TempDir::new("spooky-s1-defer-suppress-legacy-settings");
    let cache = TempDir::new("spooky-s1-defer-suppress-legacy-settings-cache");
    let settings_path = dir.path().join(StorageBucket::Settings.file_name());
    let pending_path = dir.path().join(".migration-pending.json");

    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);

    let persistence = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    let bookmarks = BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
    assert_eq!(persistence.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));

    // 1. 阻塞 `settings.json`，令 `reset_settings_outcome()` 失败挂起。
    block_with_non_empty_dir(&settings_path);
    assert_eq!(
        persistence.reset_settings_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );
    assert!(!pending_path.exists());

    // 2. 挂起期间写入无关用户数据分桶（新增书签）并显式调用 `flush_pending_writes_outcome()`：
    //    绝不得把 `SuppressLegacySettings` 提前落盘到 `.migration-pending.json`。
    let added = bookmarks
        .add_folder("UnrelatedBookmarkDuringPendingReset", None, None)
        .expect("unrelated bookmark write must succeed");
    assert_eq!(added.disposition, PersistenceDisposition::Persisted);
    assert_eq!(
        persistence.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Conflicted
    );
    assert!(
        !pending_path.exists(),
        "unrelated write or flush must not persist SuppressLegacySettings while Settings clear is pending"
    );

    // 3. 取消挂起重置并解除阻塞：旧源 `legacy_fallback` 设置完整保留（含重开实例），新书签同样完好。
    persistence.cancel_pending_clears();
    unblock_dir(&settings_path);

    assert_eq!(
        persistence.bool(EngineSettingsKey::FETCH_PRUNE),
        Some(true),
        "legacy setting must remain readable after cancel"
    );

    let reopened = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    assert_eq!(
        reopened_bm.bookmark(&added.id).map(|b| b.name),
        Some("UnrelatedBookmarkDuringPendingReset".to_owned())
    );
}
