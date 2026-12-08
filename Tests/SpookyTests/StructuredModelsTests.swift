import Foundation
import SpookyDomain
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - StructuredModelsTests

/// 结构化领域模型与表现层本地化器的边界测试：核对失败模型、操作描述符、日志脱敏、
/// 确认提示、撤销阻塞原因与 Activity 归档新旧格式兼容。
@MainActor
struct StructuredModelsTests {

    /// Activity 归档既能往返编解码新版结构化操作与状态，又能只读兼容升级前使用纯文本 `title` 与旧状态键的归档 JSON。
    @Test("Activity 归档兼容旧版纯文本标题与结构化往返")
    func activityArchiveCompatibility() throws {
        let location = RepositoryLocation.remote(host: "spooky-test", path: "/srv/repo")
        let started = Date(timeIntervalSince1970: 1_700_000_000)

        // 读取升级前旧归档 JSON（含纯文本 title 与旧状态键 "activity.finished"）
        let id = UUID()
        let legacyJSON = """
            {
              "id": "\(id.uuidString)",
              "kind": "remote",
              "target": {"transfer": "fetch", "remote": "origin"},
              "repository": {"remote": {"host": "spooky-test", "path": "/srv/repo"}},
              "title": "Legacy Fetch Title",
              "started": \(started.timeIntervalSinceReferenceDate),
              "state": "activity.finished",
              "stdout": "",
              "stderr": ""
            }
            """

        let legacyRecord = try JSONDecoder().decode(ActivityRecord.self, from: Data(legacyJSON.utf8))
        let restoredLegacy = RepositoryActivity(record: legacyRecord)

        #expect(legacyRecord.operation == nil)
        #expect(legacyRecord.legacyTitle == "Legacy Fetch Title")
        #expect(legacyRecord.status == .finished)
        #expect(restoredLegacy.title == "Legacy Fetch Title")
        #expect(restoredLegacy.status == .finished)

        // 旧同步步骤状态键同样兼容解码
        let stepStatus = try JSONDecoder().decode(ActivityStatus.self, from: Data(#""sync.step.push""#.utf8))

        #expect(stepStatus == .syncStep(.push))

        // 新版结构化记录往返编解码后保留操作描述符与状态，且不再写入冗余 legacyTitle
        let modernRecord = ActivityRecord(
            id: UUID(),
            kind: .remote,
            target: .push("origin", refspec: "refs/heads/main"),
            repository: location,
            operation: .sync(.push),
            legacyTitle: "Should Not Persist",
            started: started,
            status: .cancelled,
            stdout: Data("out\n".utf8),
            stderr: Data("err\n".utf8)
        )

        let encoded = try JSONEncoder().encode(modernRecord)
        let decoded = try JSONDecoder().decode(ActivityRecord.self, from: encoded)
        let rawJSON = String(decoding: encoded, as: UTF8.self)

        #expect(decoded.operation == .sync(.push))
        #expect(decoded.legacyTitle == nil)
        #expect(decoded.status == .cancelled)
        #expect(!rawJSON.contains("Should Not Persist"))
    }
}
