import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - HostDirectoriesTests

/// 验证 `HostDirectories` 经 `SpookyServices` 的 FFI 薄桥接往返、`localizedStandardCompare` 排序与 `HostOperationError` 映射。
struct HostDirectoriesTests {
    /// 核对 `HostDirectories.list` 的 FFI 往返、`localizedStandardCompare` 排序与常见失败映射。
    @Test("列目录桥接：本地化标准排序与错误映射")
    func listingBridge() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let root = fixture.directory

        for name in ["b", "A", "仓 库'\"", ".hidden", "repo/.git"] {
            try FileManager.default.createDirectory(at: root.appending(path: name), withIntermediateDirectories: true)
        }

        try Data("file".utf8).write(to: root.appending(path: "f.txt"))

        let entries = try await HostDirectories.list(.local(path: root.path + "/"))
        let expected = [".hidden", "A", "b", "repo", "仓 库'\""]
            .sorted { $0.localizedStandardCompare($1) == .orderedAscending }

        #expect(entries.map(\.name) == expected)

        let byName = Dictionary(uniqueKeysWithValues: entries.map { ($0.name, $0) })

        #expect(byName["仓 库'\""]?.path == root.path + "/仓 库'\"")
        #expect(byName["repo"]?.isRepository ?? false)
        #expect(!(byName["b"]?.isRepository ?? true))

        await #expect(throws: HostOperationError.missingDirectory(nil)) {
            try await HostDirectories.list(.local(path: root.path + "/missing"))
        }

        await #expect(throws: HostOperationError.absolutePathRequired) {
            try await HostDirectories.list(.local(path: "relative/path"))
        }
    }

    /// 核对 `HostDirectories.status` 的 FFI 往返与 `HostOperationError` 到 `CoreFailure` 的归类映射。
    @Test("路径状态桥接与 HostOperationError 映射")
    func statusAndErrorMapping() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let root = fixture.directory

        try FileManager.default.createDirectory(at: root.appending(path: "empty"), withIntermediateDirectories: false)
        try FileManager.default.createDirectory(at: root.appending(path: "repo/.git"), withIntermediateDirectories: true)

        let missing = try await HostDirectories.status(of: .local(path: root.path + "/missing"))

        #expect(!missing.exists && !missing.isDirectory && !missing.isReadable && !missing.isWritable)

        let empty = try await HostDirectories.status(of: .local(path: root.path + "/empty"))

        #expect(empty.exists && empty.isDirectory && empty.isEmpty && !empty.isRepository)

        let repository = try await HostDirectories.status(of: .local(path: root.path + "/repo"))

        #expect(repository.isRepository && !repository.isEmpty)

        // 验证 `HostOperationError` 全变体的 `CoreFailure` 归类。
        let sampleResult = GitCommandResult(
            arguments: ["lfs", "version"],
            standardOutput: Data(),
            standardError: Data(),
            terminationStatus: .exited(1),
            isCancelled: false
        )

        let cases: [(HostOperationError, FailureKind, MachineFailureReason)] = [
            (.absolutePathRequired, .repository, .hostAbsolutePathRequired),
            (.missingDirectory(nil), .repository, .hostMissingDirectory),
            (.notDirectory(nil), .repository, .hostNotDirectory),
            (.permissionDenied(nil), .repository, .hostPermissionDenied),
            (.diskAccessDenied(nil), .repository, .hostDiskAccessDenied),
            (.lfsUnavailable(sampleResult), .environment, .hostLFSUnavailable),
        ]

        for (error, kind, reason) in cases {
            let failure = CoreFailure(error: error, opening: false, location: nil, writing: true)

            #expect(failure.kind == kind)
            #expect(failure.reason == .machine(reason))
        }
    }
}
