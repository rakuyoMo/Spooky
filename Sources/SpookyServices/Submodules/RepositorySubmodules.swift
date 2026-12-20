import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - SubmoduleConfigurationScope

/// 子模块设置写在哪里。
public enum SubmoduleConfigurationScope: Sendable, Hashable {
    /// `.gitmodules`，随仓库提交、与他人共享。
    case shared

    /// 仓库本地配置，只影响这一份工作区，优先于 `.gitmodules`。
    case local
}

// MARK: - SubmoduleOption

/// 子模块详情里可以修改的三个选项。
public enum SubmoduleOption: String, Sendable, CaseIterable {
    /// 父仓库获取时是否连带获取，见 ``SubmoduleFetchMode``。
    case fetchRecurseSubmodules

    /// 父仓库状态里忽略哪些改动，见 ``SubmoduleIgnoreMode``。
    case ignore

    /// 更新的方式，见 ``SubmoduleUpdateStrategy``。
    case update
}

// MARK: - RepositorySubmodules

/// 父仓库的子模块：读取清单与状态，执行添加、更新、移动、删除等操作。
///
/// 全部逻辑委托给 Rust 核心；子模块里的命令与父仓库共用执行器、连接与写队列。
public struct RepositorySubmodules: Sendable {
    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 创建子模块服务，不立即执行命令。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 读取全部子模块，按路径排序；配置不完整的子模块同样列出，并标出原因。
    public func list() async throws -> [Submodule] {
        let items = try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesList(runner: ffiRunner, cancelToken: token)
        }

        return items.map(Submodule.init(ffi:))
    }

    /// 读取已检出子模块的工作区概况；检出的提交与指针不同时另数出两者之间的提交。
    ///
    /// - Parameter submodule: 已检出的子模块。
    public func summary(of submodule: Submodule) async throws -> SubmoduleSummary {
        let state = submodule.state.ffiValue
        let path = submodule.path
        let pointer = submodule.pointer

        let value = try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesSummary(
                runner: ffiRunner,
                path: path,
                state: state,
                pointer: pointer,
                cancelToken: token
            )
        }

        return SubmoduleSummary(ffi: value)
    }

    /// 子模块仓库里远端的地址：优先 origin，没有时取第一个远端；没有远端时为 nil。
    ///
    /// - Parameter submodule: 已检出的子模块。
    public func remoteURL(of submodule: Submodule) async throws -> String? {
        let path = submodule.path

        return try await runner.withSubmodulesFFI { ffiRunner, token in
            // swiftformat:disable:next acronyms
            try await ffiSubmodulesRemoteUrl(runner: ffiRunner, path: path, cancelToken: token)
        }
    }

    /// 子模块里可以检出的本地分支与标签，分支在前，各自按名称排序；当前版本是 HEAD 停在的分支，或分离 HEAD 所在的标签。
    ///
    /// - Parameter submodule: 已检出的子模块。
    public func revisions(of submodule: Submodule) async throws -> [SubmoduleRevision] {
        let path = submodule.path
        let checkedOut = submodule.checkedOut

        let items = try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesRevisions(
                runner: ffiRunner,
                path: path,
                checkedOut: checkedOut,
                cancelToken: token
            )
        }

        return items.map(SubmoduleRevision.init(ffi:))
    }

    /// 子模块里称呼一个提交的名字：HEAD 停在分支上时是这个分支名；分离 HEAD 时是指向这个提交、按名称排在最前的标签名；都没有时为 nil。
    ///
    /// - Parameters:
    ///   - submodule: 已检出的子模块。
    ///   - commit: 要称呼的提交，如检出的版本或父仓库记录的指针。
    public func revisionName(of submodule: Submodule, commit: String) async throws -> String? {
        let path = submodule.path

        return try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesRevisionName(
                runner: ffiRunner,
                path: path,
                commit: commit,
                cancelToken: token
            )
        }
    }

    /// 本仓库作为子模块时父仓库工作区的绝对路径；不是子模块时为 nil。
    public func superproject() async throws -> String? {
        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesSuperproject(runner: ffiRunner, cancelToken: token)
        }
    }
}
