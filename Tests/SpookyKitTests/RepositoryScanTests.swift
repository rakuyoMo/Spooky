import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryScanTests

/// 验证 `RepositoryScan` 经 `SpookyServices` 的 `AsyncThrowingStream` 薄桥接往返、错误映射与提前结束取消。
struct RepositoryScanTests {
    /// 核对异步流输出仓库位置、缺失目录错误映射，以及提前 `break` 取消扫描后宿主操作正常恢复。
    @Test("仓库扫描流式桥接、错误映射与提前 break 取消")
    func streamBridgeAndCancellation() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let root = fixture.directory

        try FileManager.default.createDirectory(at: root.appending(path: "alpha/.git"), withIntermediateDirectories: true)

        for index in 0 ..< 20 {
            try FileManager.default.createDirectory(
                at: root.appending(path: "many/r\(index)/.git"),
                withIntermediateDirectories: true
            )
        }

        // 1. 验证正常扫描流式返回仓库位置。
        var alphaFound: [RepositoryLocation] = []

        for try await location in RepositoryScan.repositories(in: .local(path: root.appending(path: "alpha").path)) {
            alphaFound.append(location)
        }

        #expect(alphaFound == [.local(path: root.appending(path: "alpha").path)])

        // 2. 验证缺失目录映射为 `HostOperationError.missingDirectory`。
        await #expect(throws: HostOperationError.missingDirectory(nil)) {
            for try await _ in RepositoryScan.repositories(in: .local(path: root.path + "/missing")) { }
        }

        // 3. 验证取得首个结果后提前 `break` 触发任务取消，后续主机操作不受影响。
        let manyPath = root.appending(path: "many").path
        var earliest: RepositoryLocation? = nil

        for try await location in RepositoryScan.repositories(in: .local(path: manyPath)) {
            earliest = location
            break
        }

        #expect(earliest != nil)
        #expect(try await HostDirectories.status(of: .local(path: manyPath)).isDirectory)
    }
}
