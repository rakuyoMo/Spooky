import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - LocalRepository

/// 已验证的本机工作区，使用 Git 返回的根路径作为窗口复用标识。
public struct LocalRepository: Sendable, Hashable {
    /// 工作区根目录的绝对路径。
    public let path: String

    /// 仓库目录名。
    public var name: String { URL(fileURLWithPath: path).lastPathComponent }

    /// 核心命令执行层使用的仓库位置。
    public var location: RepositoryLocation { .local(path: path) }

    /// 使用工作区根目录路径创建已验证仓库记录。
    public init(path: String) {
        self.path = path
    }

    /// 从 Rust FFI 已验证本机工作区记录构造领域服务模型。
    package init(ffi repository: FfiLocalRepository) {
        self.init(path: repository.path)
    }
}

// MARK: - GitVersion

/// Git 版本的数值部分，兼容 Apple Git 的附加版本说明。
public struct GitVersion: Sendable, Equatable, Comparable {
    /// Spooky 1.0.0 所需的最低 Git 版本。
    public static let minimum = Self(major: 2, minor: 41, patch: 0)

    /// 主版本号。
    public let major: Int

    /// 次版本号。
    public let minor: Int

    /// 修订号。
    public let patch: Int

    /// 从 `git --version` 的结构化版本前缀解析数值，忽略厂商后缀。
    public init?(output: Data) {
        guard let parsed = ffiParseGitVersion(output: output) else {
            return nil
        }

        self.init(
            major: Int(parsed.major),
            minor: Int(parsed.minor),
            patch: Int(parsed.patch)
        )
    }

    /// 从 Rust FFI 版本数值结构构造版本。
    package init(ffi version: FfiGitVersion) {
        self.init(
            major: Int(version.major),
            minor: Int(version.minor),
            patch: Int(version.patch)
        )
    }

    /// 用已验证的数值创建版本。
    private init(major: Int, minor: Int, patch: Int) {
        self.major = major
        self.minor = minor
        self.patch = patch
    }

    /// 探测指定路径的本机 Git 程序并返回解析后的版本与去前缀的版本原文；不可执行或输出无效时返回 `nil`。
    public static func probeProgram(at path: String) async -> (version: Self, versionText: String)? {
        guard
            let probed = try? await withRustCancellation({ token in
                await ffiProbeGitProgram(path: path, cancelToken: token)
            })
        else {
            return nil
        }

        return (version: Self(ffi: probed.version), versionText: probed.versionText)
    }

    /// 按数值比较版本，避免把 2.9 当作高于 2.41。
    public static func < (lhs: Self, rhs: Self) -> Bool {
        (lhs.major, lhs.minor, lhs.patch) < (rhs.major, rhs.minor, rhs.patch)
    }
}

// MARK: - RepositoryOpenError

/// 打开工作区时的前置校验错误，命令失败本身使用 ``GitError``。
public enum RepositoryOpenError: Error, Sendable {
    /// 本机工作区必须由绝对路径标识。
    case requiresLocalAbsolutePath

    /// 所选的本机 Git 程序不存在或不可执行。
    case gitUnavailable(path: String)

    /// Git 的版本输出无法解析。
    case invalidGitVersion(GitCommandResult)

    /// 当前 Git 低于产品最低版本，保留版本命令的原始输出。
    case unsupportedGitVersion(GitCommandResult)

    /// Git 没有返回合法的工作区根目录。
    case invalidWorktreeResponse(GitCommandResult)
}

// MARK: - GitRunner + Open

extension GitRunner {
    /// 经 Rust 核心并发读取 Git 版本与工作区根路径，优先报告程序和版本错误。
    public func openLocalRepository() async throws -> LocalRepository {
        let ffiRunner = ffi

        do {
            let repository = try await withRustCancellation { token in
                try await ffiOpenLocalRepository(runner: ffiRunner, cancelToken: token)
            }

            return LocalRepository(ffi: repository)
        } catch {
            throw RustErrorMapping.mapRepositoryOpenError(error)
        }
    }

    /// 经 Rust 核心读取当前执行器对应的 `git --version` 裁剪文本。
    public func localGitVersion() async throws -> String {
        try await remote?.requireBundledWrapper()
        let ffiRunner = ffi

        do {
            return try await withRustCancellation { token in
                try await ffiLocalGitVersion(runner: ffiRunner, cancelToken: token)
            }
        } catch {
            throw RustErrorMapping.mapGitExecutionError(error)
        }
    }

    /// 经 Rust 核心查询指定目录对应的 `--absolute-git-dir`；输出为空时返回 `nil`。
    public func absoluteGitDirectory(at path: String) async throws -> String? {
        try await remote?.requireBundledWrapper()
        let ffiRunner = ffi

        do {
            return try await withRustCancellation { token in
                try await ffiAbsoluteGitDir(runner: ffiRunner, path: path, cancelToken: token)
            }
        } catch {
            throw RustErrorMapping.mapGitExecutionError(error)
        }
    }
}
