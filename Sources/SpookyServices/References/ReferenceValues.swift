import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - BranchComparison

/// 分支相对基准的双向提交数与合并预览。
public struct BranchComparison: Sendable, Equatable {
    /// 两侧各自独有的提交数。
    public let divergence: ReferenceDivergence

    /// 分支并入基准时的预览。
    public let merge: MergePreview

    /// 将 Rust 比较结果转换为应用的领域值。
    init(ffi: FfiBranchComparison) {
        divergence = ReferenceDivergence(ffi: ffi.divergence)

        switch ffi.merge {
        case .unchanged: merge = .unchanged

        case .clean: merge = .clean

        case .conflicts(let paths): merge = .conflicts(paths)

        case .unavailable(let message): merge = .unavailable(message)
        }
    }
}

// MARK: - RepositoryReference

extension RepositoryReference {
    /// 将快照中的引用提交给 Rust 做基准、整理状态与计数查询。
    var ffi: FfiRepositoryReference {
        FfiRepositoryReference(
            id: id,

            // swiftformat:disable:next acronyms
            objectId: objectID,
            objectType: objectType,
            upstream: upstream,
            upstreamRemote: upstreamRemote,
            upstreamBranch: upstreamBranch,
            symbolicTarget: symbolicTarget,
            timestamp: date?.timeIntervalSince1970,
            message: message
        )
    }
}

// MARK: - BranchMetadata

extension BranchMetadata {
    /// 传递快照中的分支附加信息。
    var ffi: FfiBranchMetadata {
        FfiBranchMetadata(
            isPinned: isPinned,
            isArchived: isArchived,
            parent: parent,
            skipsAutoArchive: skipsAutoArchive,
            needsArchiveReview: needsArchiveReview
        )
    }

    /// 将 Rust 分支配置结果写入应用领域模型。
    init(ffi: FfiBranchMetadata) {
        self.init(isPinned: ffi.isPinned, isArchived: ffi.isArchived, parent: ffi.parent)
        skipsAutoArchive = ffi.skipsAutoArchive
        needsArchiveReview = ffi.needsArchiveReview
    }
}

// MARK: - ReferenceDivergence

extension ReferenceDivergence {
    /// 将 Rust 验证后的计数转换为应用的双向提交数。
    init(ffi: FfiReferenceDivergence) {
        self.init(ahead: Int(ffi.ahead), behind: Int(ffi.behind))
    }
}
