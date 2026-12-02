import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

/// 领域层平台端口与 macOS 适配实现的契约核对。
struct DomainPortsTests {
    /// 摘要、随机字节、正则校验与原始 Deflate 解压通过统一加密端口提供。
    @Test("加密与随机端口的摘要、随机与正则校验")
    func cryptoAndRandomPort() throws {
        let crypto = AppleCryptoAndRandom()

        // SHA-256 增量分片结果与一次性输入保持一致，符合 FIPS 180-4 基准值。
        let single = crypto.sha256Hex(Data("abc".utf8))
        let chunked = crypto.sha256Hex([Data("a".utf8), Data("bc".utf8)])

        #expect(single == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        #expect(chunked == single)

        // 随机字节返回请求长度且两次生成不同。
        let first = try crypto.randomBytes(count: 32)
        let second = try crypto.randomBytes(count: 32)

        #expect(first.count == 32)
        #expect(second.count == 32)
        #expect(first != second)
        #expect(try crypto.randomBytes(count: 0).isEmpty)

        // POSIX 正则校验区分合法与非法写法。
        #expect(crypto.accepts("foo.*bar", extended: false))
        #expect(!crypto.accepts("[unclosed", extended: true))
    }

    /// 交互式变基参数由领域计划通过 `GitEditorScriptBuilder` 端口组装，不绑定具体 shell 语法。
    @Test("变基计划经编辑器脚本构建器端口生成参数")
    func editorScriptBuilderPort() {
        /// 替代平台脚本构建器，验证领域层只传递结构化指令。
        struct StubBuilder: GitEditorScriptBuilder {
            func sequenceEditor(
                expected: [String],
                instructions: [RebaseInstruction],
                ordered: Bool,
                marker: String
            ) -> String {
                "stub-seq:\(ordered):\(expected.count):\(instructions.count):\(marker)"
            }

            func messageEditor(for message: String?) -> String {
                "stub-msg:\(message ?? "none")"
            }
        }

        let commitA = HistoryCommit(
            id: "1111111111111111111111111111111111111111",
            tree: "2222222222222222222222222222222222222222",
            parents: [],
            author: "Test",
            authorEmail: "test@example.com",
            authorDate: Date(timeIntervalSince1970: 0),
            committer: "Test",
            committerEmail: "test@example.com",
            commitDate: Date(timeIntervalSince1970: 0),
            message: "First"
        )
        let plan = RewritePlan(
            action: .reword(commitA.id, message: "Updated"),
            head: commitA.id,
            base: nil,
            onto: nil,
            commits: [commitA],
            instructions: [RebaseInstruction(command: .reword, commit: commitA.id, subject: "First")],
            pushed: [],
            merged: []
        )

        let arguments = plan.rebaseArguments(skipHooks: true, editorBuilder: StubBuilder())

        #expect(arguments.contains("sequence.editor=stub-seq:true:1:1:\(RewritePlan.sequenceChangedMarker)"))
        #expect(arguments.contains("core.editor=stub-msg:Updated"))
        #expect(arguments.contains("--no-verify"))
        #expect(arguments.last == "--root")
    }

    /// 诊断日志端口支持注入替身，保持公开与私密字段的脱敏分类。
    @Test("诊断日志端口记录结构化公开与私密字段")
    func diagnosticsPort() {
        /// 记录日志条目的诊断替身。
        struct LoggedEntry {
            let category: String
            let level: DiagnosticLevel
            let message: String
            let fields: [DiagnosticEntry]
        }

        final class RecordingDiagnostics: DiagnosticsPort {
            let entries = Mutex<[LoggedEntry]>([])

            func log(category: String, level: DiagnosticLevel, message: String, fields: [DiagnosticEntry]) {
                entries.withLock {
                    $0.append(LoggedEntry(category: category, level: level, message: message, fields: fields))
                }
            }
        }

        let recorder = RecordingDiagnostics()
        let runtime = TransportRuntime(crypto: AppleCryptoAndRandom(), diagnostics: recorder)

        runtime.diagnostics.log(
            category: "GitRunner",
            level: .info,
            message: "执行命令",
            fields: [
                DiagnosticEntry("subcommand", .public("status")),
                DiagnosticEntry("path", .private("/tmp/repo")),
            ]
        )

        let captured = recorder.entries.withLock { $0 }

        #expect(captured.count == 1)
        #expect(captured[0].category == "GitRunner")
        #expect(captured[0].fields == [
            DiagnosticEntry("subcommand", .public("status")),
            DiagnosticEntry("path", .private("/tmp/repo")),
        ])
    }
}
