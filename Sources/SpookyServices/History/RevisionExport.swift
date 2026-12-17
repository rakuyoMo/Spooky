import Foundation
import SpookyCoreBindings

// MARK: - RevisionExport

/// 把某个版本的文件导出、打成归档或存成补丁，写到本机；服务器仓库的输出由服务器上的 Git 流回本机。
///
/// 输出边读边写进目标所在卷上的临时位置，完成后再替换目标；失败或取消时删除写了一半的内容。
/// 存进仓库根目录的补丁是例外：由仓库所在机器上的 Git 直接写出，服务器仓库的补丁留在服务器上。
public struct RevisionExport: Sendable {
    /// 包住一个提交那一次 `format-patch` 的执行，供调用方在前后记录；参数是提交的完整哈希与这次执行，执行要调用一次。
    public typealias PatchFormatting = @Sendable (
        _ commit: String,
        _ format: () async throws -> Void
    ) async throws -> Void

    /// 归档格式。
    public enum ArchiveFormat: String, Sendable {
        /// zip 归档，访达可以直接打开。
        case zip

        /// tar 归档。
        case tar

        /// 转换为 Rust FFI 归档格式枚举。
        fileprivate var ffiValue: FfiArchiveFormat {
            switch self {
            case .zip:
                .zip

            case .tar:
                .tar
            }
        }
    }

    /// `format-patch` 写进目录时封面信的文件名；后缀与补丁一样写死成 `.patch`。
    package static let coverLetterName = "0000-cover-letter.patch"

    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 创建导出服务，不立即访问仓库。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// `format-patch` 的文件名：“四位序号-标题” 最多 57 个字符，再加上 `.patch`；标题已由 `%f` 整理成 ASCII。
    package static func patchName(_ number: Int, subject: String) -> String {
        exportPatchName(number: UInt32(max(0, number)), subject: subject)
    }

    /// 目标目录里已经有同名文件或目录的条目，按传入的顺序；悬空的符号链接也算。
    ///
    /// - Parameters:
    ///   - paths: 要导出的条目在仓库里的相对路径。
    ///   - folder: 本机上的目标目录。
    public static func existingItems(_ paths: [String], in folder: URL) -> [String] {
        exportExistingItems(paths: paths, folderPath: folder.path)
    }

    /// 把一个版本或其中的部分路径打成归档。
    ///
    /// - Parameters:
    ///   - revision: 提交的完整哈希。
    ///   - paths: 树中存储的路径；为空时归档整棵树。
    ///   - format: 归档格式。
    ///   - destination: 本机上的目标文件。
    public func archive(
        _ revision: String,
        paths: [String] = [],
        format: ArchiveFormat,
        to destination: URL
    ) async throws {
        let ffiFormat = format.ffiValue
        let destinationPath = destination.path

        try await runner.withExportFFI { ffiRunner, token in
            try await exportArchive(
                runner: ffiRunner,
                revision: revision,
                paths: paths,
                format: ffiFormat,
                destinationPath: destinationPath,
                cancelToken: token
            )
        }
    }

    /// 把一个版本的整棵树导出成本机目录，目录结构与仓库一致：先取 tar 归档，再在本机解包。
    ///
    /// - Parameters:
    ///   - revision: 提交的完整哈希。
    ///   - destination: 本机上的目标目录，已存在时整个替换。
    public func export(_ revision: String, to destination: URL) async throws {
        let destinationPath = destination.path

        try await runner.withExportFFI { ffiRunner, token in
            try await exportTree(
                runner: ffiRunner,
                revision: revision,
                destinationPath: destinationPath,
                cancelToken: token
            )
        }
    }

    /// 把一个版本里的若干条目导出进本机的目录，每个条目放在它在仓库里的相对位置上；目标里已有的同名文件或目录被替换。
    ///
    /// - Parameters:
    ///   - revision: 提交的完整哈希。
    ///   - paths: 树中存储的路径，不能为空。
    ///   - folder: 本机上已存在的目标目录。
    public func export(_ revision: String, paths: [String], into folder: URL) async throws {
        let folderPath = folder.path

        try await runner.withExportFFI { ffiRunner, token in
            try await exportItems(
                runner: ffiRunner,
                revision: revision,
                paths: paths,
                folderPath: folderPath,
                cancelToken: token
            )
        }
    }

    /// 每个提交存成一个补丁文件，文件名与 `format-patch` 写进目录时相同：四位序号加整理过的标题。
    ///
    /// 合并提交没有补丁，不写文件，序号仍按传入的位置计。
    /// 仓库的 `format.coverLetter` 为真时，另写一封 `0000-cover-letter.patch`，补丁标题随之编号；
    /// 每个提交都重写它，留下的是最后一个提交生成的。
    ///
    /// - Parameters:
    ///   - commits: 提交的完整哈希，按传入顺序编号；调用方按从旧到新传入。
    ///   - omitsPrefixes: 补丁里的路径不带 `a/`、`b/` 前缀。
    ///   - directory: 本机上的目标目录，同名文件被替换。
    ///   - formatting: 包住每个提交那一次 `format-patch`；合并提交不执行，也不经过它。默认直接执行。
    /// - Returns: 实际写入的文件；写了封面信时它只出现一次，排在最前。
    public func savePatches(
        _ commits: [String],
        omitsPrefixes: Bool,
        to directory: URL,
        formatting: PatchFormatting = { _, format in try await format() }
    ) async throws -> [URL] {
        let plan = try await runner.withExportFFI { ffiRunner, token in
            try await exportPreparePatchPlan(
                runner: ffiRunner,
                commits: commits,
                checkCoverLetter: true,
                cancelToken: token
            )
        }

        let directoryPath = directory.path
        var saved: [URL] = []

        for item in plan.items {
            // 取消后不再执行后面的提交，已写好的补丁保留。
            try Task.checkCancellation()

            let destination = directory.appendingPathComponent(item.fileName)
            var wroteCoverLetter = false

            try await formatting(item.commit) {
                let coverPath = try await runner.withExportFFI { ffiRunner, token in
                    try await exportSaveSinglePatchToDirectory(
                        runner: ffiRunner,
                        item: item,
                        omitsPrefixes: omitsPrefixes,
                        directoryPath: directoryPath,
                        writeCoverLetter: plan.coverLetter,
                        cancelToken: token
                    )
                }

                wroteCoverLetter = coverPath != nil
            }

            // 每个提交都重写同一封封面信，只记一次并排在最前。
            if wroteCoverLetter {
                let coverURL = directory.appendingPathComponent(Self.coverLetterName)

                if !saved.contains(coverURL) {
                    saved.insert(coverURL, at: 0)
                }
            }

            saved.append(destination)
        }

        return saved
    }

    /// 每个提交存成一个补丁文件，由仓库所在机器上的 Git 直接写进仓库根目录；服务器仓库的补丁写在服务器上。
    ///
    /// - Parameters:
    ///   - commits: 提交的完整哈希，按传入顺序编号；调用方按从旧到新传入。
    ///   - omitsPrefixes: 补丁里的路径不带 `a/`、`b/` 前缀。
    ///   - formatting: 包住每个提交那一次 `format-patch`；合并提交不执行，也不经过它。默认直接执行。
    /// - Returns: 实际写入的文件在仓库所在机器上的路径；写了封面信时它只出现一次，排在最前。
    public func savePatchesToRepositoryRoot(
        _ commits: [String],
        omitsPrefixes: Bool,
        formatting: PatchFormatting = { _, format in try await format() }
    ) async throws -> [String] {
        let plan = try await runner.withExportFFI { ffiRunner, token in
            try await exportPreparePatchPlan(
                runner: ffiRunner,
                commits: commits,
                checkCoverLetter: false,
                cancelToken: token
            )
        }

        var saved: [String] = []

        for item in plan.items {
            // 取消后不再执行后面的提交，已写好的补丁保留。
            try Task.checkCancellation()

            var paths: [String] = []

            try await formatting(item.commit) {
                paths = try await runner.withExportFFI { ffiRunner, token in
                    try await exportSaveSinglePatchToRepositoryRoot(
                        runner: ffiRunner,
                        item: item,
                        omitsPrefixes: omitsPrefixes,
                        cancelToken: token
                    )
                }
            }

            // 每个提交都重写同一封封面信，路径只留第一次出现的位置。
            for path in paths where !saved.contains(path) {
                saved.append(path)
            }
        }

        return saved
    }
}
