import AppKit
import Testing

@testable import Spooky

// MARK: - HistoryListTests

/// 历史列表刷新与引用读取的测试共用类型。
@MainActor
struct HistoryListTests { }

// MARK: - Helpers

extension HistoryListTests {
    /// 测试专用的偏好域与它所在的临时目录，与应用的偏好隔离；用例结束时删掉目录。
    static func temporaryDefaults() throws -> (defaults: UserDefaults, directory: URL) {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-history-tests-" + UUID().uuidString)

        return (try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path)), directory)
    }
}
