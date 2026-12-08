import Foundation
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - DiffSelectionStoreTests

/// 块序号只用于当前快照，跨重载只接受完整原文字节身份。
@MainActor
struct DiffSelectionStoreTests {
    /// 当前文件范围。
    static let row = StatusRowID(path: "file", kind: .tracked)

    /// 两块相隔的普通补丁，便于独立改变一块。
    static let patch = "diff --git a/file b/file\n--- a/file\n+++ b/file\n"
        + "@@ -1 +1 @@ first\n-old\n+new\n"
        + "@@ -20 +20 @@ second\n-before\n+after\n"

    /// 在当前文件的未暂存一侧载入补丁。
    static func store(_ diff: RepositoryDiff) throws -> DiffSelectionStore {
        let store = DiffSelectionStore()
        store.setScope(row, side: .unstaged)
        store.reconcile(diff)
        return store
    }

}
