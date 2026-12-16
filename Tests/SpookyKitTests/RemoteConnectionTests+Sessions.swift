import Foundation
import Testing

@testable import SpookyMacAdapters

/// 单条复用通道上的主机并发配额：同时执行的读取不超过主机上限，多出的排队，排队中取消的不在 B 上启动。
extension RemoteConnectionTests {
    /// 单条复用通道上同时发起超过主机上限的读取时，B 上并发峰值等于上限、超出部分排队等待；
    /// 排队阶段取消的读取立即返回取消错误且不在 B 上启动。
    @Test("单条复用通道按主机限制并发并支持排队取消")
    func multiplexedHostConcurrencyQuota() async throws {
        let fixture = try await RemoteFixture.create()
        let connection = fixture.connection()

        do {
            // 留一处没有提交的改动，Diff 才会调用外部程序
            _ = try await RemoteFixture.raw([
                "/bin/sh", "-c",
                "cd \"$1\" && echo one > file.txt && git add file.txt && git commit -q -m one && echo two > file.txt",
                "fixture", fixture.repository,
            ])
            _ = try await RemoteFixture.raw(["/bin/mkdir", fixture.root + "/running"])
            _ = try await connection.open()

            // 外部 Diff 程序在 B 上登记自己并写出此刻登记着的条数，报到后停在闸门上，放行后注销
            let gate = try await RemoteProcessGate(in: fixture)
            let registry = GitRunner.shellQuoted(fixture.root + "/running")
            let program = "mkdir \(registry)/$$ && ls \(registry) | wc -l && \(gate.command); rmdir \(registry)/$$; :"
            let limit = RepositoryOperationQueue.maximumHostCommands

            let reads = (0 ..< limit + 4).map { _ in
                connection.operation(["-c", "diff.external=" + program, "diff"])
            }

            try await gate.wait(for: limit)

            // 主机名额已经占满，再发起的读取在排队阶段取消，不会在 B 上启动
            let marker = GitRunner.shellQuoted(fixture.root + "/cancelled-must-not-run")
            let waiting = connection.operation(["-c", "diff.external=touch \(marker); :", "diff"])

            for await event in waiting.events {
                if case .queued = event {
                    break
                }
            }

            waiting.cancel()
            await #expect(throws: CancellationError.self) { try await waiting.value }

            // 放行全部读取：先报到的结束之后，其余的才在 B 上开始
            try await gate.release(limit)
            try await gate.wait(for: reads.count - limit)
            try await gate.release(reads.count - limit)

            var counts: [Int] = []

            for read in reads {
                let output = String(decoding: try await read.value.standardOutput, as: UTF8.self)
                counts.append(try #require(Int(output.trimmingCharacters(in: .whitespacesAndNewlines))))
            }

            #expect(counts.max() == limit)
            _ = try await RemoteFixture.raw(["/bin/test", "!", "-e", fixture.root + "/cancelled-must-not-run"])

            await connection.close()
            try await fixture.remove()
        } catch {
            await connection.close()
            try await fixture.remove()
            throw error
        }
    }
}
