//! 工作区状态解析、Diff 扫描、补丁校验与工作区读写 / 文件操作核心模块。

#![allow(clippy::result_large_err)]

pub mod combined_diff;
pub mod commit;
pub mod conflicts;
pub mod diff;
pub mod diff_metadata;
pub mod error;
pub mod file_ops;
pub mod gpg;
pub mod inline_diff;
pub mod operations;
pub mod patch_preimage;
pub mod progress;
pub mod snapshot;
pub mod status;
pub mod types;

#[cfg(test)]
mod commit_tests;

#[cfg(test)]
mod conflicts_tests;

#[cfg(test)]
mod file_ops_tests;

#[cfg(test)]
mod gpg_tests;

#[cfg(test)]
mod operations_tests;

#[cfg(test)]
mod scope_tests;

pub use combined_diff::{CombinedDiffLine, CombinedDiffRange};
pub use commit::{
    CommitConfiguration, DiffImageContents, DiffImageRequest, DiffImageSideContent, GnuPgVersion,
    LfsPointer, SigningFormat, SigningKey, apply_global_identity, apply_identity, clear_identity,
    commit, commit_configuration, commit_message_text, diff_image_contents, gnu_pg_version,
    list_local_signing_keys, parse_agent_keys, parse_commit_configuration, parse_gpg_version,
    parse_lfs_pointer, parse_secret_keys, ssh_literal_fingerprint,
};
pub use conflicts::{
    ConflictContents, ConflictVersion, conflict_contents, continue_sequence, finish,
    parse_cat_file_batch, resolve, restore_conflicts, stopped_on_conflicts,
};
pub use diff::{
    MatchHunkInput, MatchLineInput, MatchedChanges, ParsedDiff, ParsedDiffFile, ParsedDiffHunk,
    ParsedDiffLine, PatchHunkInput, WorkingCopyError, build_hunk_patch, match_diff_changes,
    parse_repository_diff,
};
pub use diff_metadata::{
    DiffFileMetadata, DiffFileMode, DiffFileModeKind, DiffFileRename, parse_diff_file_metadata,
};
pub use error::{WorkingCopyFileError, WorkingCopyServiceError};
pub use file_ops::{
    add_ignore_patterns, apply_patch, assumed_unchanged, binary_paths, delete, ignore_patterns,
    move_path, parse_binary_paths_eol, path_extension, remove_paths, restore_deleted,
    set_assume_unchanged, tracked_index_entries, untrack,
};
pub use gpg::{
    CreateGpgKeyRequest, GpgInputErrorKind, GpgKeyAlgorithm, GpgKeyError, GpgKeyExpiration,
    LocalGpgAvailability, ValidatedGpgKeyInput, build_gpg_batch_script, check_remote_gpg,
    create_local_gpg_key, effective_gpg_program, encode_remote_import_payload,
    export_local_gpg_secret_key, import_gpg_key_to_remote, parse_effective_gpg_program,
    parse_key_created_fingerprint, resolve_local_gpg, trust_remote_gpg_key, validate_gpg_key_input,
};
pub use inline_diff::{
    InlineDiffHunkLine, InlineDiffToken, MAXIMUM_CHANGED_RATIO, MAXIMUM_LENGTH, Utf16Range,
    compare, ranges_in_hunk, tokens_of,
};
pub use operations::{
    apply, diff, diff_scope, discard, ignored_files, index_files, is_current, load_status, patch,
    restore, snapshot, stage, stage_all, worktree_hash,
};
pub use patch_preimage::{PatchPreimage, header_path, preimages, unquoted};
pub use progress::{
    OPERATION_STATE_FILES, OperationProgress, OperationStepKind, RepositoryOperationState,
    WorkingCopyContext, context, parse_resolve_undo, prepared_message, state_files,
};
pub use snapshot::compute_diff_snapshot_fingerprint;
pub use status::{
    BranchStatus, ConflictChange, ConflictKind, ConflictStages, FileChange, ParsedStatusRecord,
    ParsedStatusRecords, StatusEntry, StatusEntryKind, StatusParseError, WorkingCopyStatus,
    compute_staged_index_baseline, is_valid_object_id, parse_conflict_stages, parse_status,
    parse_status_records,
};
pub use types::{
    ApplyPatchRequest, DIFF_ARGUMENTS, DiffContents, DiffOptions, DiffSide, DiffSnapshotResult,
    FileRemoval, IgnoreFile, IgnorePatternScope, IndexFile, PATH_INPUT_OPTIONS,
    TrackedIndexEntries, has_staged_changes, has_unstaged_changes, operation_paths,
    parse_ls_files_verbose, parse_nul_paths, parse_tracked_index_entries, path_input,
};
