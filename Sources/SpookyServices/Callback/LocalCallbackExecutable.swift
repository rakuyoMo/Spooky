import Foundation

// MARK: - LocalCallbackExecutable

/// 查找随 App 分发或开发环境编译产出的原生 `spooky-callback` 可执行文件。
package enum LocalCallbackExecutable {
    /// 按打包环境与开发构建目录顺序解析首个存在且可执行的文件地址。
    package static func resolve() -> URL? {
        let fileManager = FileManager.default

        for candidate in candidateURLs() where fileManager.isExecutableFile(atPath: candidate.path) {
            return candidate
        }

        return nil
    }
}

// MARK: - Private

extension LocalCallbackExecutable {
    /// 按优先级生成 `spooky-callback` 候选路径列表。
    private static func candidateURLs() -> [URL] {
        var candidates: [URL] = []

        // 1. 正式 macOS App Bundle 内的 Helpers 目录。
        candidates.append(
            Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/spooky-callback")
        )

        if let executableURL = Bundle.main.executableURL {
            let macOSDirectory = executableURL.deletingLastPathComponent()

            // 2. 与主程序相邻的上级 Helpers 目录（覆盖独立命令行或嵌入式包结构）。
            candidates.append(
                macOSDirectory
                    .deletingLastPathComponent()
                    .appendingPathComponent("Helpers/spooky-callback")
            )

            // 3. 与当前可执行文件同级的目录（如 `.build/debug/` 测试或命令行产物旁）。
            candidates.append(
                macOSDirectory.appendingPathComponent("spooky-callback")
            )
        }

        // 4. 开发与测试回退：从当前源文件回溯 4 层目录至仓库根目录下的 `Generated/SpookyCallback/spooky-callback`。
        // swiftlint:disable:next no_filepath_literal
        let repositoryRoot = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()

        candidates.append(
            repositoryRoot.appendingPathComponent("Generated/SpookyCallback/spooky-callback")
        )

        return candidates
    }
}
