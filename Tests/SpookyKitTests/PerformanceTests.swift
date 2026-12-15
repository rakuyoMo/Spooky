import Darwin
import Foundation
import SpookyDomain
import Testing

@testable import SpookyMacAdapters

// MARK: - PerformanceTests

/// 大仓库验收：本机 2 秒、服务器 5 秒内读出首屏状态，历史逐页读到根提交时内存仍在 512 MB 以内。
///
/// 生成代表性仓库需要数十秒，默认跳过；以 `SPOOKY_PERFORMANCE_TESTS=1` 显式开启，
/// 服务器场景另需 `SPOOKY_REMOTE_TESTS=1`。发布构建的测量方法见 docs/testing.md。
@Suite(.serialized, .enabled(if: ProcessInfo.processInfo.environment["SPOOKY_PERFORMANCE_TESTS"] == "1"))
struct PerformanceTests {
    /// 工作区中的文件数。
    static let files = 100_000

    /// 历史中的提交数：超过 5 万，逐页读到根提交。
    static let commits = 60_000

    /// 已修改的跟踪文件数。
    static let modified = 2000

    /// 未跟踪文件数。
    static let untracked = 1000

    /// fast-import 输入：第一个提交写入全部文件，其余提交依次修改同一个记录文件。
    private static func stream() -> Data {
        var text = "commit refs/heads/main\nmark :1\ncommitter Spooky Test <spooky@example.invalid> 1790000000 +0000\n"
        text += "data 4\nroot\n"

        for index in 0 ..< files {
            let content = "file \(index)\n"
            text += "M 100644 inline dir\(index % 100)/file\(index).txt\ndata \(content.utf8.count)\n\(content)\n"
        }

        var stream = Data(text.utf8)

        for index in 2 ... commits {
            let message = "Commit \(index)\n"
            let content = "\(index)\n"
            stream.append(Data("""
                commit refs/heads/main
                mark :\(index)
                committer Spooky Test <spooky@example.invalid> \(1_790_000_000 + index) +0000
                data \(message.utf8.count)
                \(message)from :\(index - 1)
                M 100644 inline history.txt
                data \(content.utf8.count)
                \(content)

                """.utf8))
        }

        return stream
    }

    /// 在本机工作区制造已修改与未跟踪文件。
    private static func change(root: URL) throws {
        for index in 0 ..< modified {
            let url = root.appending(path: "dir\(index % 100)/file\(index).txt")
            try Data("file \(index)\nchanged\n".utf8).write(to: url)
        }

        for index in 0 ..< untracked {
            try Data("new\n".utf8).write(to: root.appending(path: "untracked\(index).txt"))
        }
    }

    /// 按界面的最大分页逐页读到最后一页，返回全部提交与耗时。
    private static func loadHistory(
        _ history: RepositoryHistory,
        head: String
    ) async throws -> (commits: [HistoryCommit], duration: Duration) {
        let start = ContinuousClock.now
        var commits: [HistoryCommit] = []
        var hasMore = true

        while hasMore {
            let page = try await history.page(roots: [head], offset: commits.count, limit: 1000)
            commits += page.commits
            hasMore = page.hasMore
        }

        return (commits, start.duration(to: .now))
    }

    /// 进程的物理内存占用，与活动监视器的 “内存” 一致。
    private static func footprint() -> Int {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
        let result = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        return result == KERN_SUCCESS ? Int(info.phys_footprint) : 0
    }

    /// 本机大仓库的首屏状态与历史分页。
    @Test("本机大仓库首屏状态与历史分页")
    func localRepository() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }
        try await fixture.initialize()
        _ = try await fixture.runner.run(["fast-import", "--quiet"], input: Self.stream())
        _ = try await fixture.runner.run(["reset", "--hard", "--quiet", "main"])
        try Self.change(root: fixture.directory)
        let baseline = Self.footprint()

        // 首屏与打开仓库相同：校验版本与工作区，再读取并解析状态。
        let start = ContinuousClock.now
        _ = try await fixture.runner.openLocalRepository()
        let status = try await fixture.runner.status()
        let firstScreen = start.duration(to: .now)
        #expect(firstScreen < .seconds(2))
        #expect(status.entries.count == Self.modified + Self.untracked)

        // 像界面一样持有全部已加载的提交与状态，再测量内存增量。
        let history = try await Self.loadHistory(
            RepositoryHistory(runner: fixture.runner),
            head: try #require(status.branch.oid)
        )
        let growth = withExtendedLifetime((status, history.commits)) { Self.footprint() - baseline }
        #expect(history.commits.count == Self.commits)
        #expect(growth < 512 * 1024 * 1024)

        // 性能测试把实测数值写进测试日志，供人工核对；只在显式开启性能测试时输出。
        // swiftlint:disable:next no_direct_standard_out_logs
        print(
            "local first screen: \(firstScreen), history: \(history.duration), "
                + "memory growth: \(growth / 1024 / 1024) MiB"
        )
    }

    /// 服务器大仓库：建立专属主连接、完成体检并读出首屏状态。
    @Test(
        "服务器大仓库首屏状态",
        .enabled(if: ProcessInfo.processInfo.environment["SPOOKY_REMOTE_TESTS"] == "1")
    )
    func remoteRepository() async throws {
        let fixture = try await RemoteFixture.create()

        do {
            _ = try await RemoteFixture.raw(
                ["git", "-C", fixture.repository, "fast-import", "--quiet"],
                input: Self.stream()
            )
            _ = try await RemoteFixture.raw(["git", "-C", fixture.repository, "reset", "--hard", "--quiet", "main"])
            let script = """
                cd "$1" || exit 1
                i=0
                while test "$i" -lt \(Self.modified); do printf 'changed\\n' >> "dir$((i % 100))/file$i.txt"; i=$((i + 1)); done
                i=0
                while test "$i" -lt \(Self.untracked); do printf 'new\\n' > "untracked$i.txt"; i=$((i + 1)); done
                """
            _ = try await RemoteFixture.raw(["/bin/sh", "-c", script, "fixture", fixture.repository])

            // 首屏包括主连接、体检、包装器部署与第一次状态读取。
            let connection = fixture.connection()
            let start = ContinuousClock.now
            _ = try await connection.open()
            let output = try await connection.execute([
                "status", "--porcelain=v2", "-z", "--branch", "--untracked-files=all",
            ])
            let status = try WorkingCopyStatus(porcelainV2: output.standardOutput)
            let firstScreen = start.duration(to: .now)
            #expect(firstScreen < .seconds(5))
            #expect(status.entries.count == Self.modified + Self.untracked)

            // 性能测试把实测数值写进测试日志，供人工核对；只在显式开启性能测试时输出。
            // swiftlint:disable:next no_direct_standard_out_logs
            print("remote first screen: \(firstScreen)")

            await connection.close()
            try await fixture.remove()
        } catch {
            try await fixture.remove()
            throw error
        }
    }

    /// 大 Diff 解析、按行构造补丁、行内词级比较与前像读取的吞吐与内存基线。
    @Test("大 Diff 解析、补丁生成与行内比较吞吐")
    func largeDiffThroughput() throws {
        let patchData = Self.syntheticDiff()
        let baseline = Self.footprint()
        let totalStart = ContinuousClock.now

        // 1. 解析全量大 Diff。
        let parseStart = ContinuousClock.now
        let diff = try RepositoryDiff(patch: patchData)
        let parseDuration = parseStart.duration(to: .now)
        #expect(diff.files.count == 100)

        // 2. 对全部文件的首个块构造按行补丁（选中前 10 条变动行）。
        let patchStart = ContinuousClock.now

        for (fileIndex, file) in diff.files.enumerated() {
            let firstHunk = try #require(file.hunks.first)
            let selected = Set(firstHunk.lines.lazy.filter(\.isChange).prefix(10).map(\.id))
            let path = file.metadata.rename?.newPath ?? "dir\(fileIndex % 10)/file\(fileIndex).swift"
            let generated = try diff.patch(
                path: path,
                file: fileIndex,
                hunk: 0,
                selectedLines: selected,
                reverse: false
            )
            #expect(!generated.isEmpty)
        }

        let patchDuration = patchStart.duration(to: .now)

        // 3. 对全部文件的全部块计算行内词级高亮范围。
        let inlineStart = ContinuousClock.now
        var highlightCount = 0

        for file in diff.files {
            for hunk in file.hunks {
                let ranges = InlineDiff.ranges(in: hunk)
                highlightCount += ranges.values.reduce(0) { $0 + $1.count }
            }
        }

        let inlineDuration = inlineStart.duration(to: .now)
        #expect(highlightCount > 0)

        // 4. 从全量补丁提取全部文件前像。
        let preimageStart = ContinuousClock.now
        let preimages = PatchPreimage.preimages(in: patchData)
        let preimageDuration = preimageStart.duration(to: .now)
        #expect(preimages.count == 100)

        let totalDuration = totalStart.duration(to: .now)
        let growth = withExtendedLifetime(diff) { Self.footprint() - baseline }
        #expect(totalDuration < .seconds(5))
        #expect(growth < 256 * 1024 * 1024)

        // 性能测试把实测数值写进测试日志，供人工核对；只在显式开启性能测试时输出。
        // swiftlint:disable:next no_direct_standard_out_logs
        print(
            "large diff parse: \(parseDuration), patch: \(patchDuration), "
                + "inline: \(inlineDuration), preimages: \(preimageDuration), "
                + "memory growth: \(growth / 1024 / 1024) MiB"
        )
    }
}

// MARK: - Private

extension PerformanceTests {
    /// 合成含 100 个文件、每个文件约 500 行的确定性统一 Diff，包含少量重命名与中英文混合修改行。
    private static func syntheticDiff() -> Data {
        let fileCount = 100
        let hunksPerFile = 10
        var output = Data()
        output.reserveCapacity(3_200_000)

        for fileIndex in 0 ..< fileCount {
            let oldHash = String(format: "%040x", fileIndex + 1)
            let newHash = String(format: "%040x", fileIndex + 10_001)
            let newPath = "dir\(fileIndex % 10)/file\(fileIndex).swift"
            let isRename = fileIndex.isMultiple(of: 20)
            let oldPath = isRename ? "dir\(fileIndex % 10)/legacy\(fileIndex).swift" : newPath

            var text = "diff --git a/\(oldPath) b/\(newPath)\n"

            if isRename {
                text += "similarity index 92%\n"
                text += "rename from \(oldPath)\n"
                text += "rename to \(newPath)\n"
            }

            text += "index \(oldHash)..\(newHash) 100644\n"
            text += "--- a/\(oldPath)\n"
            text += "+++ b/\(newPath)\n"

            for hunkIndex in 0 ..< hunksPerFile {
                text += syntheticHunk(fileIndex: fileIndex, hunkIndex: hunkIndex)
            }

            output.append(contentsOf: text.utf8)
        }

        return output
    }

    /// 合成单个包含上下文、成对中英文修改行以及纯增删行的统一 Diff 块，共 50 行。
    private static func syntheticHunk(fileIndex: Int, hunkIndex: Int) -> String {
        let start = hunkIndex * 60 + 1
        var lines = ["@@ -\(start),35 +\(start),35 @@ func sample\(hunkIndex)() {"]

        for row in 0 ..< 3 {
            lines.append(" let contextA\(row) = \(fileIndex + row)")
        }

        for row in 0 ..< 4 {
            lines.append("-let label\(row) = \"旧标签 oldLabel \(fileIndex)_\(hunkIndex)_\(row)\"")
            lines.append("+let label\(row) = \"新标签 newLabel \(fileIndex)_\(hunkIndex)_\(row)\"")
        }

        for row in 0 ..< 4 {
            lines.append(" let contextB\(row) = \"steady_\(row)\"")
        }

        for row in 0 ..< 6 {
            lines.append("-let removedLine\(row) = \(row * 2)")
        }

        for row in 0 ..< 3 {
            lines.append(" let contextC\(row) = true")
        }

        for row in 0 ..< 6 {
            lines.append("+let addedLine\(row) = \(row * 3)")
        }

        for row in 0 ..< 4 {
            lines.append("-let metric\(row) = computeValue(alpha: \(row), beta: \(hunkIndex))")
            lines.append("+let metric\(row) = computeValue(gamma: \(row), beta: \(hunkIndex))")
        }

        for row in 0 ..< 11 {
            lines.append(" let trailingContext\(row) = \(start + row)")
        }

        return lines.joined(separator: "\n") + "\n"
    }
}
