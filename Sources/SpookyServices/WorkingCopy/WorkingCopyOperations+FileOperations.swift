import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - IgnoreFile

/// 忽略规则写入的位置。
public enum IgnoreFile: Sendable {
    /// 仓库根目录的 `.gitignore`，随仓库提交共享。
    case gitignore

    /// git 目录下的 `info/exclude`，只在这份仓库里生效，不随提交共享。
    case exclude

    /// 转换为 Rust FFI 忽略文件枚举。
    package var ffiValue: FfiIgnoreFile {
        switch self {
        case .gitignore:
            .gitignore

        case .exclude:
            .exclude
        }
    }
}

// MARK: - IgnorePatternScope

/// 由所选文件生成忽略规则的方式。
public enum IgnorePatternScope: Sendable {
    /// 只匹配所选的这几项。
    case items

    /// 匹配所有同名的文件或目录。
    case name

    /// 匹配所有扩展名相同的文件。
    case type

    /// 转换为 Rust FFI 忽略规则范围枚举。
    package var ffiValue: FfiIgnorePatternScope {
        switch self {
        case .items:
            .items

        case .name:
            .name

        case .type:
            .type
        }
    }
}

// MARK: - File Operations

extension WorkingCopyOperations {
    /// 文件名的扩展名：最后一个 “.” 之后的部分；没有 “.” 或只以 “.” 开头的隐藏文件没有扩展名。
    public static func pathExtension(of name: String) -> String {
        workingCopyPathExtension(name: name)
    }

    /// 由所选文件生成忽略规则，规则里的通配符与特殊字符都转义成字面值。
    public static func ignorePatterns(for paths: [String], scope: IgnorePatternScope) -> [String] {
        workingCopyIgnorePatterns(paths: paths, scope: scope.ffiValue)
    }

    /// 停止跟踪：从暂存区移除，工作区里的文件保留；提交后这些文件在版本库里表现为删除。
    public func untrack(_ paths: [String]) async throws {
        guard !paths.isEmpty else {
            return
        }

        try await withWorkingCopyFFI { token in
            try await workingCopyUntrack(
                runner: runner.ffi,
                paths: paths,
                cancelToken: token
            )
        }
    }

    /// 移动或重命名一个文件；目标已存在时失败，不覆盖。
    public func move(_ path: String, to destination: String, tracked: Bool) async throws {
        guard path != destination else {
            return
        }

        try await withWorkingCopyFFI { token in
            try await workingCopyMovePath(
                runner: runner.ffi,
                path: path,
                destination: destination,
                tracked: tracked,
                cancelToken: token
            )
        }
    }

    /// 设置或清除 assume-unchanged 标记；路径必须都在暂存区里，否则整批不生效。
    public func setAssumeUnchanged(_ paths: [String], _ assumeUnchanged: Bool) async throws {
        guard !paths.isEmpty else {
            return
        }

        try await withWorkingCopyFFI { token in
            try await workingCopySetAssumeUnchanged(
                runner: runner.ffi,
                paths: paths,
                assumeUnchanged: assumeUnchanged,
                cancelToken: token
            )
        }
    }

    /// 这几个路径里已标为 assume-unchanged 的；不在暂存区里的路径不会出现在结果里。
    public func assumedUnchanged(_ paths: [String]) async throws -> Set<String> {
        guard !paths.isEmpty else {
            return []
        }

        let result = try await withWorkingCopyFFI { token in
            try await workingCopyAssumedUnchanged(
                runner: runner.ffi,
                paths: paths,
                cancelToken: token
            )
        }

        return Set(result)
    }

    /// 这几个路径里 Git 当作二进制的文件；不在暂存区里的路径不会出现在结果里。
    public func binaryPaths(_ paths: [String]) async throws -> Set<String> {
        guard !paths.isEmpty else {
            return []
        }

        let result = try await withWorkingCopyFFI { token in
            try await workingCopyBinaryPaths(
                runner: runner.ffi,
                paths: paths,
                cancelToken: token
            )
        }

        return Set(result)
    }

    /// 把规则追加到忽略文件末尾，已有的同一条规则不重复写入；文件不存在时新建。
    public func addIgnorePatterns(_ patterns: [String], to file: IgnoreFile) async throws {
        guard !patterns.isEmpty else {
            return
        }

        let ffiFile = file.ffiValue

        try await withWorkingCopyFFI { token in
            try await workingCopyAddIgnorePatterns(
                runner: runner.ffi,
                patterns: patterns,
                file: ffiFile,
                cancelToken: token
            )
        }
    }

    /// 把补丁应用到工作区：先由 Git 预检，再核对补丁记录的前像与当前文件一致，都通过才写入。
    public func applyPatch(_ patch: Data) async throws {
        try await withWorkingCopyFFI { token in
            try await workingCopyApplyPatch(
                runner: runner.ffi,
                patch: patch,
                cancelToken: token
            )
        }
    }
}
