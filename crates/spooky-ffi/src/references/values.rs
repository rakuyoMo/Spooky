//! 引用快照、分支整理状态与比较结果的 FFI 值类型。

use std::collections::HashMap;

use spooky_core::references::comparison::{BranchComparison, MergePreview, ReferenceDivergence};
use spooky_core::references::metadata::{BranchFlag, BranchMetadata};
use spooky_core::references::snapshot::{
    self, BranchCondition, ReferenceSnapshot, RepositoryReference,
};

/// 引用快照中一条引用的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiRepositoryReference {
    /// 完整引用名。
    pub id: String,

    /// 剥离附注标签后的目标对象。
    pub object_id: String,

    /// 目标对象类型。
    pub object_type: String,

    /// 上游的完整引用名。
    pub upstream: Option<String>,

    /// 上游所在的远端。
    pub upstream_remote: Option<String>,

    /// 远端上的分支完整引用名。
    pub upstream_branch: Option<String>,

    /// 符号引用的目标。
    pub symbolic_target: Option<String>,

    /// Git 输出的 Unix 秒数。
    pub timestamp: Option<f64>,

    /// 附注标签说明。
    pub message: Option<String>,
}

impl From<FfiRepositoryReference> for RepositoryReference {
    fn from(value: FfiRepositoryReference) -> Self {
        Self {
            id: value.id,
            object_id: value.object_id,
            object_type: value.object_type,
            upstream: value.upstream,
            upstream_remote: value.upstream_remote,
            upstream_branch: value.upstream_branch,
            symbolic_target: value.symbolic_target,
            timestamp: value.timestamp,
            message: value.message,
        }
    }
}

impl From<RepositoryReference> for FfiRepositoryReference {
    fn from(value: RepositoryReference) -> Self {
        Self {
            id: value.id,
            object_id: value.object_id,
            object_type: value.object_type,
            upstream: value.upstream,
            upstream_remote: value.upstream_remote,
            upstream_branch: value.upstream_branch,
            symbolic_target: value.symbolic_target,
            timestamp: value.timestamp,
            message: value.message,
        }
    }
}

/// 本地分支附加信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBranchMetadata {
    /// 是否置顶。
    pub is_pinned: bool,

    /// 是否归档。
    pub is_archived: bool,

    /// 配置的父分支。
    pub parent: Option<String>,

    /// 自动归档时是否跳过。
    pub skips_auto_archive: bool,

    /// 是否需要审阅自动归档。
    pub needs_archive_review: bool,
}

impl From<BranchMetadata> for FfiBranchMetadata {
    fn from(value: BranchMetadata) -> Self {
        Self {
            is_pinned: value.is_pinned,
            is_archived: value.is_archived,
            parent: value.parent,
            skips_auto_archive: value.skips_auto_archive,
            needs_archive_review: value.needs_archive_review,
        }
    }
}

impl From<FfiBranchMetadata> for BranchMetadata {
    fn from(value: FfiBranchMetadata) -> Self {
        Self {
            is_pinned: value.is_pinned,
            is_archived: value.is_archived,
            parent: value.parent,
            skips_auto_archive: value.skips_auto_archive,
            needs_archive_review: value.needs_archive_review,
        }
    }
}

/// 引用快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiReferenceSnapshot {
    /// 引用与分支附加信息的连续记录，先写引用，再写附加信息。
    pub records: Vec<u8>,

    /// 保持 Git 顺序的引用记录数。
    pub reference_count: u64,

    /// 分支附加信息的记录数。
    pub metadata_count: u64,

    /// 配置的远端名称。
    pub remotes: Vec<String>,

    /// 快照中的默认基准分支，保持核心推导出的顺序。
    pub bases: Vec<String>,

    /// 远端配置摘要。
    pub remote_settings_digests: HashMap<String, String>,
}

impl From<ReferenceSnapshot> for FfiReferenceSnapshot {
    fn from(value: ReferenceSnapshot) -> Self {
        let reference_count = value.references.len() as u64;
        let metadata_count = value.metadata.len() as u64;
        let bases = snapshot::base_branches(&value.references, &value.metadata);
        let conditions =
            snapshot::conditions(&value.references, &value.metadata, Some(bases.clone()));
        let mut records = Vec::new();

        // 整理状态与引用共用名称、上游和日期，每条只需写入一个标记字节。
        for reference in value.references {
            let flags = conditions.get(&reference.id).map_or(0, |condition| {
                1 | (u8::from(condition.missing_upstream.is_some()) << 1)
                    | (u8::from(condition.is_base) << 2)
            });
            records.push(flags);

            // 时间之后依次写八个 UTF-8 字段。可选字段的空值写作零长度，时间缺失写作 NaN。
            let timestamp = reference.timestamp.unwrap_or(f64::NAN);
            records.extend_from_slice(&timestamp.to_le_bytes());

            for field in [
                reference.id.as_str(),
                reference.object_id.as_str(),
                reference.object_type.as_str(),
                reference.upstream.as_deref().unwrap_or_default(),
                reference.upstream_remote.as_deref().unwrap_or_default(),
                reference.upstream_branch.as_deref().unwrap_or_default(),
                reference.symbolic_target.as_deref().unwrap_or_default(),
                reference.message.as_deref().unwrap_or_default(),
            ] {
                append_snapshot_field(&mut records, field);
            }
        }

        // 分支附加信息跟在引用后，每条由引用名、父分支和四个标记字节组成。
        for (name, metadata) in value.metadata {
            append_snapshot_field(&mut records, &name);
            append_snapshot_field(&mut records, metadata.parent.as_deref().unwrap_or_default());
            records.extend([
                u8::from(metadata.is_pinned),
                u8::from(metadata.is_archived),
                u8::from(metadata.skips_auto_archive),
                u8::from(metadata.needs_archive_review),
            ]);
        }

        Self {
            records,
            reference_count,
            metadata_count,
            remotes: value.remotes,
            bases,
            remote_settings_digests: value.remote_settings_digests,
        }
    }
}

/// 使用小端长度标明边界，保留正文中的换行与其它字节。
fn append_snapshot_field(records: &mut Vec<u8>, field: &str) {
    records.extend_from_slice(&(field.len() as u64).to_le_bytes());
    records.extend_from_slice(field.as_bytes());
}

/// 本地分支整理状态的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBranchCondition {
    /// 完整引用名。
    pub reference: String,

    /// 分支顶端的提交时间。
    pub last_updated: Option<f64>,

    /// 已从快照消失的上游。
    pub missing_upstream: Option<String>,

    /// 是否为基准分支。
    pub is_base: bool,
}

impl From<(String, BranchCondition)> for FfiBranchCondition {
    fn from((reference, value): (String, BranchCondition)) -> Self {
        Self {
            reference,
            last_updated: value.last_updated,
            missing_upstream: value.missing_upstream,
            is_base: value.is_base,
        }
    }
}

impl From<FfiBranchCondition> for BranchCondition {
    fn from(value: FfiBranchCondition) -> Self {
        Self {
            last_updated: value.last_updated,
            missing_upstream: value.missing_upstream,
            is_base: value.is_base,
        }
    }
}

/// 相对指定提交的双向计数。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiReferenceDivergence {
    /// 本地独有的提交数。
    pub ahead: i64,

    /// 比较基准独有的提交数。
    pub behind: i64,
}

impl From<ReferenceDivergence> for FfiReferenceDivergence {
    fn from(value: ReferenceDivergence) -> Self {
        Self {
            ahead: value.ahead,
            behind: value.behind,
        }
    }
}

impl From<FfiReferenceDivergence> for ReferenceDivergence {
    fn from(value: FfiReferenceDivergence) -> Self {
        Self {
            ahead: value.ahead,
            behind: value.behind,
        }
    }
}

/// 分支相对基准的比较。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBranchComparison {
    /// 双向提交数。
    pub divergence: FfiReferenceDivergence,

    /// 合并预览。
    pub merge: FfiReferenceMergePreview,
}

impl From<BranchComparison> for FfiBranchComparison {
    fn from(value: BranchComparison) -> Self {
        Self {
            divergence: value.divergence.into(),
            merge: value.merge.into(),
        }
    }
}

impl From<FfiBranchComparison> for BranchComparison {
    fn from(value: FfiBranchComparison) -> Self {
        Self {
            divergence: value.divergence.into(),
            merge: value.merge.into(),
        }
    }
}

/// 分支并入基准时得到的预览。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiReferenceMergePreview {
    /// 分支已完全并入。
    Unchanged,

    /// 可以快进或干净合并。
    Clean,

    /// 存在冲突的路径。
    Conflicts { paths: Vec<String> },

    /// Git 无法提供预览及其诊断信息。
    Unavailable { message: String },
}

impl From<MergePreview> for FfiReferenceMergePreview {
    fn from(value: MergePreview) -> Self {
        match value {
            MergePreview::Unchanged => Self::Unchanged,
            MergePreview::Clean => Self::Clean,
            MergePreview::Conflicts(paths) => Self::Conflicts { paths },
            MergePreview::Unavailable(message) => Self::Unavailable { message },
        }
    }
}

impl From<FfiReferenceMergePreview> for MergePreview {
    fn from(value: FfiReferenceMergePreview) -> Self {
        match value {
            FfiReferenceMergePreview::Unchanged => Self::Unchanged,
            FfiReferenceMergePreview::Clean => Self::Clean,
            FfiReferenceMergePreview::Conflicts { paths } => Self::Conflicts(paths),
            FfiReferenceMergePreview::Unavailable { message } => Self::Unavailable(message),
        }
    }
}

/// 从 Swift 传入的一批分支标记写入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiBranchFlag {
    /// 置顶或取消置顶。
    Pinned { value: bool },

    /// 归档或取消归档，按需设置待审阅。
    Archived { value: bool, review: bool },

    /// 设置或取消跳过自动归档。
    SkipsAutoArchive { value: bool },

    /// 清除待审阅。
    ArchiveReviewed,
}

impl From<FfiBranchFlag> for BranchFlag {
    fn from(value: FfiBranchFlag) -> Self {
        match value {
            FfiBranchFlag::Pinned { value } => Self::Pinned(value),
            FfiBranchFlag::Archived { value, review } => Self::Archived { value, review },
            FfiBranchFlag::SkipsAutoArchive { value } => Self::SkipsAutoArchive(value),
            FfiBranchFlag::ArchiveReviewed => Self::ArchiveReviewed,
        }
    }
}
