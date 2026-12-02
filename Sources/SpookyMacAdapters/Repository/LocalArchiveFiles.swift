import Foundation
import SpookyDomain

/// 目标文件系统上的归档解包与原子替换。
enum LocalArchiveFiles: ArchiveExtractionPort {
    /// 本机的 bsdtar 拒绝绝对路径、“..” 与经由符号链接写到目录外。
    static func extractTar(at source: String, into destination: String) async throws {
        _ = try await CommandExecutor.execute(
            executable: "/usr/bin/tar",
            processArguments: ["-x", "-f", source, "-C", destination],
            arguments: ["tar"]
        )
    }

    /// 把解包出的一个条目移到目标位置，缺少的上层目录随之创建，已有的同名文件或目录被替换。
    static func move(_ source: URL, to destination: URL) throws {
        try FileManager.default.createDirectory(
            at: destination.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )

        if (try? FileManager.default.attributesOfItem(atPath: destination.path)) != nil {
            _ = try FileManager.default.replaceItemAt(destination, withItemAt: source)
        } else {
            try FileManager.default.moveItem(at: source, to: destination)
        }
    }

    /// 在目标所在卷上的临时目录里写好，再替换目标；临时目录无论成败都删除。
    static func replacing(_ destination: URL, write: (URL) async throws -> Void) async throws {
        let staging = try FileManager.default.url(
            for: .itemReplacementDirectory,
            in: .userDomainMask,
            appropriateFor: destination.deletingLastPathComponent(),
            create: true
        )

        defer { try? FileManager.default.removeItem(at: staging) }

        let item = staging.appendingPathComponent(destination.lastPathComponent)
        try await write(item)
        try Task.checkCancellation()

        if FileManager.default.fileExists(atPath: destination.path) {
            _ = try FileManager.default.replaceItemAt(destination, withItemAt: item)
        } else {
            try FileManager.default.moveItem(at: item, to: destination)
        }
    }
}
