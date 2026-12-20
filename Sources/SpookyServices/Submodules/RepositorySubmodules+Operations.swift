import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Operations

extension RepositorySubmodules {
    /// 添加子模块：克隆到工作区里的路径，登记进 `.gitmodules` 并暂存子模块指针。
    ///
    /// - Parameters:
    ///   - url: 子模块仓库的地址。
    ///   - path: 工作区里的相对路径，必须不存在或是空目录。
    ///   - reusesGitDirectory: 父仓库的 Git 目录里已有同名子模块的 Git 目录时直接复用它。
    ///   - onOutput: 克隆进度。
    /// - Throws: 已有同名 Git 目录且没有选择复用时抛出 ``SubmoduleError/gitDirectoryExists(name:)``。
    public func add(
        url: String,
        path: String,
        reusesGitDirectory: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesAdd(
                runner: ffiRunner,
                url: url,
                path: path,
                reusesGitDirectory: reusesGitDirectory,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 删掉父仓库 Git 目录里某个名称的子模块 Git 目录，之后添加同名子模块时会重新克隆。
    ///
    /// - Parameter name: 子模块名称。
    public func removeGitDirectory(named name: String) async throws {
        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesRemoveGitDirectory(
                runner: ffiRunner,
                name: name,
                cancelToken: token
            )
        }
    }

    /// 初始化子模块：把 `.gitmodules` 里的地址等设置复制进仓库本地配置。
    ///
    /// - Parameter submodules: 要初始化的子模块。
    public func initialize(_ submodules: [Submodule]) async throws {
        let paths = submodules.map(\.path)

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesInitialize(
                runner: ffiRunner,
                paths: paths,
                cancelToken: token
            )
        }
    }

    /// 更新子模块：没有初始化的先初始化，再检出指针所指的提交。
    ///
    /// - Parameters:
    ///   - submodules: 要更新的子模块；nil 表示全部子模块。
    ///   - recursive: 连同嵌套的子模块一起更新。
    ///   - onOutput: 克隆与检出进度。
    public func update(
        _ submodules: [Submodule]?,
        recursive: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let paths = submodules?.map(\.path)
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesUpdate(
                runner: ffiRunner,
                paths: paths,
                recursive: recursive,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 同步子模块的地址：按 `.gitmodules` 改写本地配置与子模块仓库里远端的地址。
    ///
    /// - Parameter submodules: 要同步的子模块；nil 表示全部子模块。
    public func synchronize(_ submodules: [Submodule]?) async throws {
        let paths = submodules?.map(\.path)

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesSynchronize(
                runner: ffiRunner,
                paths: paths,
                cancelToken: token
            )
        }
    }

    /// 修改子模块的地址，`.gitmodules` 的改动不自动暂存。
    ///
    /// - Parameters:
    ///   - url: 新地址。
    ///   - submodule: 子模块。
    ///   - scope: 写进 `.gitmodules` 还是仓库本地配置。
    public func setURL(
        _ url: String,
        for submodule: Submodule,
        in scope: SubmoduleConfigurationScope
    ) async throws {
        let name = submodule.name
        let ffiScope = scope.ffiValue

        try await runner.withSubmodulesFFI { ffiRunner, token in
            // swiftformat:disable:next acronyms
            try await ffiSubmodulesSetUrl(
                runner: ffiRunner,
                name: name,
                url: url,
                scope: ffiScope,
                cancelToken: token
            )
        }
    }

    /// 修改或删除子模块的一个选项；删除没有设置的选项不算失败。
    ///
    /// - Parameters:
    ///   - option: 选项。
    ///   - value: 配置值；nil 表示删除，此后按 Git 的默认值处理。
    ///   - submodule: 子模块。
    ///   - scope: 写进 `.gitmodules` 还是仓库本地配置。
    public func set(
        _ option: SubmoduleOption,
        to value: String?,
        for submodule: Submodule,
        in scope: SubmoduleConfigurationScope
    ) async throws {
        let name = submodule.name
        let ffiOption = option.ffiValue
        let ffiScope = scope.ffiValue

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesSetOption(
                runner: ffiRunner,
                name: name,
                option: ffiOption,
                value: value,
                scope: ffiScope,
                cancelToken: token
            )
        }
    }

    /// 在子模块里获取全部远端，不连带获取更深一层的子模块。
    ///
    /// - Parameters:
    ///   - submodule: 已检出的子模块。
    ///   - prunes: 删掉远端已删除分支的远端跟踪分支。
    ///   - onOutput: 获取进度。
    public func fetch(
        _ submodule: Submodule,
        prunes: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let path = submodule.path
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesFetch(
                runner: ffiRunner,
                path: path,
                prunes: prunes,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 在子模块里检出一个分支，或以分离 HEAD 检出一个标签。
    ///
    /// - Parameters:
    ///   - revision: 子模块里的分支或标签。
    ///   - submodule: 已检出的子模块。
    public func checkout(_ revision: SubmoduleRevision, in submodule: Submodule) async throws {
        let path = submodule.path
        let ffiRevision = revision.ffiValue

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesCheckout(
                runner: ffiRunner,
                path: path,
                revision: ffiRevision,
                cancelToken: token
            )
        }
    }

    /// 移动子模块到工作区里的新路径，`.gitmodules` 的路径随之更新并暂存；可以同时把名称改成新路径。
    ///
    /// - Parameters:
    ///   - submodule: 配置完整的子模块。
    ///   - newPath: 新的相对路径，上级目录不存在时先建出来。
    ///   - renamesSubmodule: 同时把子模块名称改成新路径。
    public func move(_ submodule: Submodule, to newPath: String, renamesSubmodule: Bool) async throws {
        let name = submodule.name
        let path = submodule.path

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesMove(
                runner: ffiRunner,
                name: name,
                path: path,
                newPath: newPath,
                renamesSubmodule: renamesSubmodule,
                cancelToken: token
            )
        }
    }

    /// 修改子模块名称：改两处配置里的段名，并把父仓库 Git 目录里的子模块 Git 目录搬到新名称下。
    ///
    /// - Parameters:
    ///   - submodule: 配置完整的子模块。
    ///   - newName: 新名称。
    /// - Throws: 新名称已被别的子模块或 Git 目录占用时抛出 ``SubmoduleError/nameInUse(_:)``。
    public func rename(_ submodule: Submodule, to newName: String) async throws {
        let name = submodule.name
        let path = submodule.path

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesRename(
                runner: ffiRunner,
                name: name,
                path: path,
                newName: newName,
                cancelToken: token
            )
        }
    }

    /// 删除子模块；本地配置里的段一并删除，父仓库 Git 目录里的子模块 Git 目录保留，重新添加时可以复用。
    ///
    /// - Parameters:
    ///   - submodule: 子模块，配置不完整的同样可以删除。
    ///   - keepsWorkingTree: 只删除配置与指针，保留工作区里的文件。
    ///   - force: 子模块里有本地改动时仍然删除。
    /// - Throws: 有本地改动且没有强制时抛出 ``SubmoduleError/localModifications``。
    public func delete(_ submodule: Submodule, keepsWorkingTree: Bool, force: Bool) async throws {
        let name = submodule.name
        let path = submodule.path
        let problem = submodule.problem?.ffiValue

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesDelete(
                runner: ffiRunner,
                name: name,
                path: path,
                problem: problem,
                keepsWorkingTree: keepsWorkingTree,
                force: force,
                cancelToken: token
            )
        }
    }

    /// 修复配置不完整的子模块：缺少配置时按子模块仓库的远端地址补上 `.gitmodules` 的段并初始化，
    /// 缺少指针时按 `.gitmodules` 重新添加，工作区里没有仓库时重新克隆。
    ///
    /// - Parameters:
    ///   - submodule: 配置不完整的子模块。
    ///   - onOutput: 克隆进度。
    /// - Throws: 找不到可用的远端地址时抛出 ``SubmoduleError/missingRemoteURL``。
    public func repair(
        _ submodule: Submodule,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let name = submodule.name
        let path = submodule.path
        let problem = submodule.problem?.ffiValue
        let sharedURL = submodule.shared?.url
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesRepair(
                runner: ffiRunner,
                name: name,
                path: path,
                problem: problem,

                // swiftformat:disable:next acronyms
                sharedUrl: sharedURL,
                sink: sink,
                cancelToken: token
            )
        }
    }
}
