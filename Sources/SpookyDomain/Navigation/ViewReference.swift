import Foundation
import SpookyCoreBindings

// MARK: - ViewReferenceError

/// 解析视图引用失败时返回的结构化错误类别。
public enum ViewReferenceError: Error, Equatable, Sendable {
    /// 输入包含非法空白、控制字符或格式错误的百分号编码。
    case malformedReference

    /// 引用前缀既不是 `repositories` 也不是 `repository`。
    case unknownKind

    /// 仓库位置缺失或格式非法。
    case invalidLocation

    /// 视图名称未知或缺少必需参数。
    case invalidDestination

    /// 从 Rust UniFFI 错误类型还原领域层错误。
    package init(ffi: FfiViewReferenceError) {
        switch ffi {
        case .MalformedReference: self = .malformedReference

        case .UnknownKind: self = .unknownKind

        case .InvalidLocation: self = .invalidLocation

        case .InvalidDestination: self = .invalidDestination
        }
    }
}

// MARK: - ViewReference

/// 窗口里一个可以回到的视图：仓库管理，或某个仓库的某个主视图连同重新打开它所需的选择。
///
/// 后退 / 前进与窗口恢复都以它记下位置。`string` 与 `init?(string:)` 互为逆运算，形如
/// `repository?location=b:/srv/app&view=history&ref=refs/heads/main`；
/// 服务器仓库的位置写作 `<主机别名>:<远端路径>`，本机仓库写绝对路径。
public enum ViewReference: Hashable, Sendable {
    /// 仓库管理。
    case repositories

    /// 一个仓库里的视图。
    case repository(RepositoryLocation, RepositoryDestination)

    /// 文字形式，可以存进窗口恢复的状态，也可以由 `parse(_:)` 或 `init?(string:)` 解析回来。
    public var string: String {
        if case .repositories = self {
            return "repositories"
        }

        return viewReferenceEncode(reference: ffiValue)
    }

    /// 转为 Rust UniFFI 导出的视图引用枚举。
    package var ffiValue: FfiViewReference {
        switch self {
        case .repositories:
            .repositories

        case .repository(let location, let destination):
            .repository(location: location.ffiValue, destination: destination.ffiValue)
        }
    }

    /// 从 Rust UniFFI 导出的视图引用还原领域模型。
    package init(ffi: FfiViewReference) {
        switch ffi {
        case .repositories:
            self = .repositories

        case .repository(let location, let destination):
            self = .repository(RepositoryLocation(ffi: location), RepositoryDestination(ffi: destination))
        }
    }

    /// 解析文字形式；种类、位置或视图无法识别，或视图缺少必需的参数时返回 nil。
    public init?(string: String) {
        guard let parsed = try? Self.parse(string) else {
            return nil
        }

        self = parsed
    }

    /// 解析文字形式；格式、前缀、位置或视图参数非法时抛出结构化 ``ViewReferenceError``。
    ///
    /// - Parameter string: 待解析的视图引用文本。
    public static func parse(_ string: String) throws(ViewReferenceError) -> Self {
        do {
            return try Self(ffi: viewReferenceParse(input: string))
        } catch let error as FfiViewReferenceError {
            throw ViewReferenceError(ffi: error)
        } catch {
            throw .malformedReference
        }
    }
}

// MARK: - RepositoryDestination

/// 仓库窗口里的一个主视图，以及重新打开它所需的选择。
public enum RepositoryDestination: Hashable, Sendable {
    /// 工作区。
    case workingCopy

    /// 历史；`references` 是侧边栏选中的完整引用名，按名称排序，空表示全部历史。
    case history(references: [String])

    /// 一个提交的整页详情，`commit` 是完整哈希。
    case commit(String)

    /// 储藏列表。
    case stashes

    /// 引用日志。
    case reflog

    /// 托管服务上的 Pull Request 或 Merge Request。
    case pullRequests

    /// 分支整理。
    case branchesReview

    /// 仓库设置。
    case settings

    /// 一个远端的设置与远端分支。
    case remote(String)

    /// 一个子模块的状态与配置，`path` 是它在仓库里的相对路径。
    case submodule(path: String)

    /// 一个工作树的详情，`path` 是它在仓库所在机器上的绝对路径。
    case worktree(path: String)

    /// 一个嵌套仓库的只读详情，`path` 是它在当前仓库里的相对路径。
    case nestedRepository(path: String)

    /// 一个文件的历史。
    case fileHistory(path: String)

    /// 某个版本的文件原文或逐行追溯；`revision` 为 nil 时跟随 HEAD。
    case file(path: String, revision: String?, mode: FileContentMode)

    /// 转为 Rust UniFFI 导出的目标视图枚举。
    package var ffiValue: FfiNavRepositoryDestination {
        switch self {
        case .workingCopy:
            .workingCopy

        case .history(let references):
            .history(references: references)

        case .commit(let commit):
            .commit(commit: commit)

        case .stashes:
            .stashes

        case .reflog:
            .reflog

        case .pullRequests:
            .pullRequests

        case .branchesReview:
            .branchesReview

        case .settings:
            .settings

        case .remote(let name):
            .remote(name: name)

        case .submodule(let path):
            .submodule(path: path)

        case .worktree(let path):
            .worktree(path: path)

        case .nestedRepository(let path):
            .nestedRepository(path: path)

        case .fileHistory(let path):
            .fileHistory(path: path)

        case .file(let path, let revision, let mode):
            .file(path: path, revision: revision, mode: mode.ffiValue)
        }
    }

    /// 从 Rust UniFFI 导出的目标视图还原领域模型。
    package init(ffi: FfiNavRepositoryDestination) {
        switch ffi {
        case .workingCopy:
            self = .workingCopy

        case .history(let references):
            self = .history(references: references)

        case .commit(let commit):
            self = .commit(commit)

        case .stashes:
            self = .stashes

        case .reflog:
            self = .reflog

        case .pullRequests:
            self = .pullRequests

        case .branchesReview:
            self = .branchesReview

        case .settings:
            self = .settings

        case .remote(let name):
            self = .remote(name)

        case .submodule(let path):
            self = .submodule(path: path)

        case .worktree(let path):
            self = .worktree(path: path)

        case .nestedRepository(let path):
            self = .nestedRepository(path: path)

        case .fileHistory(let path):
            self = .fileHistory(path: path)

        case .file(let path, let revision, let mode):
            self = .file(path: path, revision: revision, mode: FileContentMode(ffi: mode))
        }
    }

    /// 从解析出的参数还原视图；视图名无法识别或缺少必需的参数时返回 nil。
    public init?(parameters: [String: [String]]) {
        let items = parameters.map { key, values in
            FfiKeyValues(key: key, values: values)
        }

        guard let destination = navigationDestinationFromParameters(parameters: items) else {
            return nil
        }

        self.init(ffi: destination)
    }
}

// MARK: - FileContentMode + FFI

extension FileContentMode {
    /// 转为 Rust UniFFI 导出的文件内容模式枚举。
    fileprivate var ffiValue: FfiNavFileContentMode {
        switch self {
        case .raw: .raw

        case .blame: .blame
        }
    }

    /// 从 Rust UniFFI 导出的文件内容模式还原领域模型。
    fileprivate init(ffi: FfiNavFileContentMode) {
        switch ffi {
        case .raw: self = .raw

        case .blame: self = .blame
        }
    }
}
