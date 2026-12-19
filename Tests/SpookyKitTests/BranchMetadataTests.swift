import Testing

@testable import SpookyMacAdapters

// MARK: - BranchMetadataTests

/// 分支附加信息跨 Rust 写入与 Swift 快照返回时保留所有字段。
struct BranchMetadataTests {
    /// 写入一组标记并从快照取回，核对可选父分支及四个独立布尔字段。
    @Test("Swift 引用快照保留 Rust 分支附加信息")
    func snapshotMetadata() async throws {
        let fixture = try await BranchManagementTests.committedRepository(objectFormat: "sha1")
        defer { fixture.remove() }

        let refs = RepositoryReferences(runner: fixture.runner)
        let reference = "refs/heads/feature/v1.2/功能"
        try await refs.create(
            name: "feature/v1.2/功能",
            startingAt: "HEAD",
            track: false,
            checkout: false,
            pinned: true,
            parent: "refs/heads/main"
        )

        try await refs.setArchived(true, branches: [reference], review: true)
        try await refs.setSkipsAutoArchive(true, branches: [reference])

        let message = "发表版本\n\n说明"
        try await RepositoryTags(runner: fixture.runner).create(
            name: "发布/v1",
            revision: reference,
            message: message,
            sign: false
        )

        let snapshot = try await refs.snapshot()
        let metadata = snapshot.metadata(for: reference)

        #expect(metadata.isPinned)
        #expect(metadata.isArchived)
        #expect(metadata.skipsAutoArchive)
        #expect(metadata.needsArchiveReview)
        #expect(metadata.parent == "refs/heads/main")

        let branch = try #require(snapshot.references.first { $0.id == reference })
        let tag = try #require(snapshot.references.first { $0.id == "refs/tags/发布/v1" })

        #expect(tag.objectID == branch.objectID)
        #expect(tag.objectType == "commit")
        #expect(tag.date != nil)
        #expect(tag.message == message)

        // 真实快照直接提供默认状态，显式基准仍可覆盖默认选择。
        #expect(RepositoryReferences.baseBranches(in: snapshot) == ["refs/heads/main"])
        let defaults = RepositoryReferences.conditions(in: snapshot)
        let defaultMain = try #require(defaults["refs/heads/main"])
        let defaultBranch = try #require(defaults[reference])
        #expect(defaultMain.isBase)
        #expect(defaultBranch.lastUpdated == branch.date)
        #expect(!defaultBranch.isBase)

        let overridden = RepositoryReferences.conditions(in: snapshot, bases: [reference])
        let overriddenMain = try #require(overridden["refs/heads/main"])
        let overriddenBranch = try #require(overridden[reference])
        #expect(!overriddenMain.isBase)
        #expect(overriddenBranch.isBase)

        let uncached = ReferenceSnapshot(
            references: snapshot.references,
            remotes: snapshot.remotes,
            metadata: snapshot.metadata,
            remoteSettingsDigests: snapshot.remoteSettingsDigests
        )
        #expect(snapshot == uncached)
        #expect(defaults == RepositoryReferences.conditions(in: uncached))
    }
}
