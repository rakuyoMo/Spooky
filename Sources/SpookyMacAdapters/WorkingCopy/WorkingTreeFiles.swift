import Foundation
import SpookyDomain

extension GitRunner {
    /// 暂存区里的全部文件；冲突文件的多个 stage 只列一次
    public func indexFiles() async throws -> [IndexFile] {
        try IndexFile.parse(lsFilesVerbose: try await run(["ls-files", "-z", "-v"]))
    }

    /// 被忽略的文件；整个被忽略的目录只列一项，路径以 `/` 结尾，不展开其中的文件
    public func ignoredFiles() async throws -> [String] {
        let output = try await run([
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
        ])

        return try IndexFile.paths(nulTerminated: output)
    }
}
