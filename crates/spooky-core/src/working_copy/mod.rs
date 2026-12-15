//! 工作区状态解析、Diff 扫描与补丁校验核心模块。

pub mod combined_diff;
pub mod diff;
pub mod diff_metadata;
pub mod inline_diff;
pub mod patch_preimage;
pub mod snapshot;
pub mod status;

pub use combined_diff::{CombinedDiffLine, CombinedDiffRange};
pub use diff::{
    MatchHunkInput, MatchLineInput, MatchedChanges, ParsedDiff, ParsedDiffFile, ParsedDiffHunk,
    ParsedDiffLine, PatchHunkInput, PatchLineInput, WorkingCopyError, build_hunk_patch,
    match_diff_changes, parse_repository_diff,
};
pub use diff_metadata::{
    DiffFileMetadata, DiffFileMode, DiffFileModeKind, DiffFileRename, parse_diff_file_metadata,
};
pub use inline_diff::{
    InlineDiffHunkLine, InlineDiffToken, MAXIMUM_CHANGED_RATIO, MAXIMUM_LENGTH, Utf16Range,
    compare, ranges_in_hunk, tokens_of,
};
pub use patch_preimage::{PatchPreimage, header_path, preimages, unquoted};
pub use snapshot::compute_diff_snapshot_fingerprint;
pub use status::{
    BranchStatus, ConflictChange, ConflictKind, ConflictStages, FileChange, ParsedStatusRecord,
    ParsedStatusRecords, StatusEntry, StatusEntryKind, StatusParseError, WorkingCopyStatus,
    is_valid_object_id, parse_conflict_stages, parse_status, parse_status_records,
};
