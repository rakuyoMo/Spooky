import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - SubmoduleUndoTests

/// 验证子模块结构与本地设置撤销经 `SpookyServices` 的 FFI 薄桥接往返，
/// 以及 `RepositoryUndoError` / `SubmoduleError` 映射核对。
struct SubmoduleUndoTests {
    /// 覆盖添加撤销与复用重做、移动 / 改名 / 删除 / 检出与本地设置撤销的 FFI 往返，
    /// 以及 `RepositoryUndoError.repositoryChanged` 与 `SubmoduleError.localModifications` 映射。
    @Test("子模块撤销 FFI 往返与错误映射")
    func undoBridgeRoundTripAndErrorMapping() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let repositories = try await SubmoduleRepositories(temporary)
        let submodules = RepositorySubmodules(runner: repositories.parent)

        // 1. 添加撤销与复用 Git 目录重做。
        let addRecord = try await submodules.additionRecord(at: "依赖/my lib")
        try await submodules.add(url: repositories.upstreamPath, path: "依赖/my lib", reusesGitDirectory: false)
        try await submodules.undoAdd(addRecord)
        #expect(try await submodules.list().isEmpty)

        try await submodules.add(url: repositories.upstreamPath, path: "依赖/my lib", reusesGitDirectory: true)
        _ = try await repositories.parent.run(["commit", "-q", "-m", "子模块"])

        // 2. 本地设置变更记录与撤销往返，以及仓库外部变更拒绝。
        var lib = try #require(try await submodules.list().first)
        let urlChange = try #require(try await submodules.localURLChange(of: lib, to: "https://example.com/lib.git"))
        try await submodules.setURL("https://example.com/lib.git", for: lib, in: .local)
        try await submodules.undoSettingChange(urlChange)

        let optChange = try #require(try await submodules.localOptionChange(.ignore, of: lib, to: "all"))
        try await submodules.set(.ignore, to: "all", for: lib, in: .local)
        try await submodules.undoSettingChange(optChange)
        #expect(try await submodules.localOptionChange(.ignore, of: lib, to: nil) == nil)

        // 外部修改本地设置后撤销应报 `RepositoryUndoError.repositoryChanged`。
        let staleChange = try #require(try await submodules.localOptionChange(.ignore, of: lib, to: "all"))
        try await submodules.set(.ignore, to: "all", for: lib, in: .local)
        _ = try await repositories.parent.run(["config", "--local", "submodule.\(lib.name).ignore", "dirty"])

        await #expect(throws: RepositoryUndoError.repositoryChanged) {
            try await submodules.undoSettingChange(staleChange)
        }

        // 3. 移动、改名与版本检出的撤销 FFI 往返。
        lib = try #require(try await submodules.list().first)
        try await submodules.move(lib, to: "外层/新 位置", renamesSubmodule: true)
        try await submodules.undoMove(lib, to: "外层/新 位置", renamesSubmodule: true)

        try await submodules.rename(lib, to: "新名")
        try await submodules.undoRename(lib, to: "新名")

        _ = try await repositories.parent.run(["-C", lib.path, "branch", "特性", "HEAD~1"])
        let branchRev = SubmoduleRevision(reference: "refs/heads/特性", isCurrent: false)
        let checkoutRec = try await submodules.checkoutRecord(of: branchRev, in: lib)
        try await submodules.checkout(branchRev, in: lib)
        try await submodules.undoCheckout(checkoutRec)

        // 4. 删除撤销 FFI 往返与不可恢复本地改动映射。
        let removalRec = try await submodules.removalRecord(of: lib, keepsWorkingTree: false)
        try await submodules.delete(lib, keepsWorkingTree: false, force: false)
        try await submodules.undoDelete(removalRec)
        #expect(try await submodules.list().first?.path == lib.path)

        try Data("改动\n".utf8).write(to: repositories.parentURL.appending(path: "\(lib.path)/a.txt"))
        await #expect(throws: SubmoduleError.localModifications) {
            try await submodules.removalRecord(of: lib, keepsWorkingTree: false)
        }
    }
}
