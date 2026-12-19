import SpookyCoreBindings
import SpookyDomain

// MARK: - Branch Metadata

extension RepositoryReferences {
    /// 读取所有本地分支的附加信息。
    public func metadata() async throws -> [String: BranchMetadata] {
        let result = try await runner.withReferenceFFI { token in
            try await referenceMetadata(runner: runner.ffi, cancelToken: token)
        }

        return result.mapValues(BranchMetadata.init(ffi:))
    }

    /// 设置或移除分支的父分支。
    public func setParent(_ parent: String?, of branch: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceSetParent(runner: runner.ffi, branch: branch, parent: parent, cancelToken: token)
        }
    }

    /// 置顶或取消置顶一批本地分支。
    public func setPinned(_ pinned: Bool, branches: [String]) async throws {
        try await setFlag(.pinned(value: pinned), branches: branches)
    }

    /// 更新归档标记与自动归档待审阅状态。
    public func setArchived(_ archived: Bool, branches: [String], review: Bool = false) async throws {
        try await setFlag(.archived(value: archived, review: review), branches: branches)
    }

    /// 设置是否跳过分支自动归档。
    public func setSkipsAutoArchive(_ skips: Bool, branches: [String]) async throws {
        try await setFlag(.skipsAutoArchive(value: skips), branches: branches)
    }

    /// 清除自动归档后的待审阅状态。
    public func markArchiveReviewed(branches: [String]) async throws {
        try await setFlag(.archiveReviewed, branches: branches)
    }

    /// 将一批分支的写入条件交给同一 Rust 事务。
    private func setFlag(_ flag: FfiBranchFlag, branches: [String]) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceSetFlag(runner: runner.ffi, branches: branches, flag: flag, cancelToken: token)
        }
    }
}
