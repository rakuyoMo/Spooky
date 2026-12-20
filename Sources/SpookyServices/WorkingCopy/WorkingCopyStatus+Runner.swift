import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - WorkingCopyStatus + Runner

extension GitRunner {
    /// 读取工作区状态。
    ///
    /// - Parameter collapsesUntrackedDirectories: 为 true 时按 Git 的默认把整个未跟踪的目录记成一个以 “/” 结尾的条目，
    ///   供工作区列表显示；默认逐个列出未跟踪的文件，撤销快照与写操作的核对都按文件进行。
    public func status(collapsesUntrackedDirectories: Bool = false) async throws -> WorkingCopyStatus {
        let ffiStatus = try await WorkingCopyOperations(runner: self).withWorkingCopyFFI { token in
            try await workingCopyLoadStatus(
                runner: ffi,
                collapsesUntrackedDirectories: collapsesUntrackedDirectories,
                cancelToken: token
            )
        }

        return WorkingCopyStatus(ffi: ffiStatus)
    }

    /// 暂存区里的全部文件；冲突文件的多个 stage 只列一次。
    public func indexFiles() async throws -> [IndexFile] {
        let files = try await WorkingCopyOperations(runner: self).withWorkingCopyFFI { token in
            try await workingCopyIndexFiles(
                runner: ffi,
                cancelToken: token
            )
        }

        return files.map(IndexFile.init(ffi:))
    }

    /// 被忽略的文件；整个被忽略的目录只列一项，路径以 `/` 结尾，不展开其中的文件。
    public func ignoredFiles() async throws -> [String] {
        try await WorkingCopyOperations(runner: self).withWorkingCopyFFI { token in
            try await workingCopyIgnoredFiles(
                runner: ffi,
                cancelToken: token
            )
        }
    }
}
