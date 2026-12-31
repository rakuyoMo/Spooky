import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Helpers

extension ReadOnlyDiffCacheTests {
    /// 线程安全的调用次数计数器，供 `@Sendable` 测试加载器确定性统计调用次数。
    final class InvocationCounter: Sendable {
        /// 受互斥锁保护的调用次数。
        private let storage = Mutex(0)

        /// 当前调用总次数。
        var calls: Int {
            storage.withLock { $0 }
        }

        /// 将调用计数加一。
        func increment() {
            storage.withLock { $0 += 1 }
        }
    }

    /// 构造标准测试用渲染缓存键，支持按需覆写单一维度以验证观察基准隔离。
    static func makeRenderingKey(
        commit: String = "commit-1",
        base: String? = nil,
        path: String = "file.swift",
        originalPath: String? = nil,
        mergeMode: MergeDiffMode = .firstParent,
        patchDigest: Data = Data([1, 2, 3]),
        syntaxEnabled: Bool = true,
        warningKilobytes: Int = 1000,
        ignoresWhitespace: Bool = false,
        showsEntireFile: Bool = false
    ) -> ReadOnlyDiffCache.RenderingKey {
        ReadOnlyDiffCache.RenderingKey(
            commit: commit,
            base: base,
            path: path,
            originalPath: originalPath,
            mergeMode: mergeMode,
            patchDigest: patchDigest,
            syntaxEnabled: syntaxEnabled,
            warningKilobytes: warningKilobytes,
            ignoresWhitespace: ignoresWhitespace,
            showsEntireFile: showsEntireFile
        )
    }

    /// 构造单文件单块的示例 Swift Diff。
    static func makeSampleDiff(oldLine: String, newLine: String) throws -> RepositoryDiff {
        let patch = Data("""
            diff --git a/file.swift b/file.swift
            --- a/file.swift
            +++ b/file.swift
            @@ -1 +1 @@
            -\(oldLine)
            +\(newLine)

            """.utf8)

        return try RepositoryDiff(patch: patch)
    }

    /// 生成指定像素尺寸的合法 PNG 字节，供图片缓存测试使用。
    static func makePNGData(width: Int, height: Int) throws -> Data {
        let representation = try #require(
            NSBitmapImageRep(
                bitmapDataPlanes: nil,
                pixelsWide: width,
                pixelsHigh: height,
                bitsPerSample: 8,
                samplesPerPixel: 4,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: .deviceRGB,
                bytesPerRow: 0,
                bitsPerPixel: 0
            )
        )

        return try #require(representation.representation(using: .png, properties: [:]))
    }

    /// 创建隔离的临时 `UserDefaults` 域与清理目录，用于驱动 `@AppStorage` 实时通知而不污染标准偏好。
    static func makeIsolatedDefaults(
        _ initialValues: [String: Any]
    ) throws -> (defaults: UserDefaults, directory: URL) {
        let directory = try FileViewsTests.temporaryDirectory()
        let defaults = try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path))

        for (key, value) in initialValues {
            defaults.set(value, forKey: key)
        }

        return (defaults, directory)
    }

    /// 等待宿主视图中新增行的首字呈现指定语法主题色。
    static func waitForAddedColor(_ key: String, in host: NSView) async {
        let helper = DiffHeaderTests()

        await until {
            host.layoutSubtreeIfNeeded()

            guard
                let container = helper.descendants(DiffHunkTextContainer.self, in: host).first,
                let row = container.content?.rows.first(where: { $0.line.prefix == 43 }),
                let storage = container.document.textStorage,
                let expected = container.style?.theme.colors[key]?.calibratedNSColor
            else {
                return false
            }

            let color = storage.attribute(
                .foregroundColor,
                at: row.range.location,
                effectiveRange: nil
            ) as? NSColor

            return color == expected
        }
    }

    /// 构造带命令记录脚本的隔离 `GitRunner`，用于确定性统计底层读取次数。
    static func makeLoggingRunner(
        location: RepositoryLocation,
        tools: URL,
        logURL: URL
    ) throws -> GitRunner {
        let scriptURL = tools.appending(path: "logging-git")
        let script = """
            #!/bin/sh
            set -eu
            printf '%s\\n' "$*" >> \(GitRunner.shellQuoted(logURL.path))
            exec /usr/bin/git "$@"

            """

        try Data(script.utf8).write(to: scriptURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: scriptURL.path)

        return GitRunner(
            location: location,
            executablePath: scriptURL.path,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_AUTHOR_DATE": "1700000000 +0000",
                "GIT_COMMITTER_DATE": "1700000000 +0000",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
            ])
        )
    }

    /// 统计日志中由只读 Diff 语法 / 全文读取触发的 Git 调用次数（`--unified=100000` 或 `cat-file`）。
    static func syntaxLoadCount(in logURL: URL) -> Int {
        guard let text = try? String(contentsOf: logURL, encoding: .utf8) else {
            return 0
        }

        return text
            .split(whereSeparator: \.isNewline)
            .filter { $0.contains("--unified=100000") || $0.contains("cat-file") }
            .count
    }

    /// 统计日志中触发整文件 `--unified=100000` 的 Git 调用次数。
    static func fullDiffShowCount(in logURL: URL) -> Int {
        guard let text = try? String(contentsOf: logURL, encoding: .utf8) else {
            return 0
        }

        return text
            .split(whereSeparator: \.isNewline)
            .filter { $0.contains("--unified=100000") }
            .count
    }

    /// 挂载一次图片 Diff 加载并断言完成后不会写入只读图片缓存。
    func expectNotCached(
        in host: NSHostingView<AnyView>,
        cache: ReadOnlyDiffCache,
        placement: ImageDiffView.Placement,
        id: String,
        load: @escaping () async throws -> DiffImageContents
    ) async throws {
        let counter = InvocationCounter()
        let helper = DiffHeaderTests()

        host.rootView = AnyView(
            ImageDiffView(placement: placement, id: id) {
                counter.increment()
                return try await load()
            }
            .environment(\.readOnlyDiffCache, cache)
        )

        await until {
            host.layoutSubtreeIfNeeded()
            return counter.calls == 1
        }

        await helper.settle(host)
        #expect(cache.image(for: ReadOnlyDiffCache.ImageKey(id: id)) == nil)
    }
}
