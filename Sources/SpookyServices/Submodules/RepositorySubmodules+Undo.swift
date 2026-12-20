import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - SubmoduleFileState

/// `.gitmodules` 在索引与工作区里的样子；增删子模块之前记下，撤销时整份换回，各段在文件里的顺序随之复原。
public struct SubmoduleFileState: Sendable, Equatable {
    /// 索引里 stage 0 的一条记录去掉路径后的 “模式 对象”；不在索引里时为 nil。
    package let staged: String?

    /// 工作区里的内容；没有这个文件时为 nil。
    package let content: Data?

    /// 工作区里的全部配置项，按文件中的顺序。
    package let entries: [ConfigEntry]

    /// 创建 `.gitmodules` 文件状态快照。
    package init(staged: String?, content: Data?, entries: [ConfigEntry]) {
        self.staged = staged
        self.content = content
        self.entries = entries
    }
}

// MARK: - SubmoduleAddition

/// 添加子模块之前记下的内容，撤销添加时据此恢复。
public struct SubmoduleAddition: Sendable, Equatable {
    /// 子模块在工作区里的相对路径。
    package let path: String

    /// 添加之前的 `.gitmodules`。
    package let file: SubmoduleFileState

    /// 创建添加子模块的撤销记录。
    package init(path: String, file: SubmoduleFileState) {
        self.path = path
        self.file = file
    }
}

// MARK: - SubmoduleRemoval

/// 删除子模块之前记下的内容，撤销删除时据此恢复。
public struct SubmoduleRemoval: Sendable, Equatable {
    /// 删除会一起删掉的工作区。
    package enum Worktree: Sendable, Equatable {
        /// 检出的子模块仓库：Git 目录不在工作区里，删掉工作区后仍在，HEAD 也记在其中，撤销时据此重新检出。
        case repository(gitDirectory: String)

        /// 没有检出的子模块留下的空目录。
        case directory
    }

    /// 子模块名称。
    package let name: String

    /// 子模块在工作区里的相对路径。
    package let path: String

    /// 索引里的子模块指针；缺少指针的子模块为 nil。
    package let pointer: String?

    /// 删除之前的 `.gitmodules`。
    package let file: SubmoduleFileState

    /// 仓库本地配置里这个子模块的段，按配置文件中的顺序。
    package let localSettings: [ConfigEntry]

    /// 删除会一起删掉的工作区；保留工作区、或路径上本来就没有东西时为 nil。
    package let worktree: Worktree?

    /// 创建删除子模块的撤销记录。
    package init(
        name: String,
        path: String,
        pointer: String?,
        file: SubmoduleFileState,
        localSettings: [ConfigEntry],
        worktree: Worktree?
    ) {
        self.name = name
        self.path = path
        self.pointer = pointer
        self.file = file
        self.localSettings = localSettings
        self.worktree = worktree
    }
}

// MARK: - SubmoduleSettingChange

/// 修改仓库本地配置里子模块的一项设置之前记下的内容，撤销时写回。
public struct SubmoduleSettingChange: Sendable, Equatable {
    /// 写入用的键，如 `submodule.<名称>.url`。
    package let key: String

    /// 修改之前的值；原来没有设置时为 nil。
    package let previous: String?

    /// 修改之后的值；删除这一项时为 nil。
    package let current: String?

    /// 创建子模块设置变更的撤销记录。
    package init(key: String, previous: String?, current: String?) {
        self.key = key
        self.previous = previous
        self.current = current
    }
}

// MARK: - SubmoduleCheckout

/// 在子模块里检出别的版本之前记下的内容，撤销时据此检出回去。
public struct SubmoduleCheckout: Sendable, Equatable {
    /// 子模块的 HEAD。
    package enum Head: Sendable, Equatable {
        /// 停在分支上，值是分支的短名。
        case branch(String)

        /// 分离 HEAD，值是检出的提交。
        case detached(String)
    }

    /// 子模块在工作区里的相对路径。
    package let path: String

    /// 检出之前的 HEAD。
    package let previous: Head

    /// 检出之后应有的 HEAD；撤销前据此核对子模块没有在别处换过版本。
    package let current: Head

    /// 创建子模块版本检出的撤销记录。
    package init(path: String, previous: Head, current: Head) {
        self.path = path
        self.previous = previous
        self.current = current
    }
}

// MARK: - Structure Undo

extension RepositorySubmodules {
    /// 添加子模块之前记下 `.gitmodules`。
    ///
    /// - Parameter path: 要添加的子模块在工作区里的相对路径。
    public func additionRecord(at path: String) async throws -> SubmoduleAddition {
        let record = try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesAdditionRecord(
                runner: ffiRunner,
                path: path,
                cancelToken: token
            )
        }

        return SubmoduleAddition(ffi: record)
    }

    /// 撤销添加子模块：删掉它，子模块的 Git 目录留在仓库里，再把 `.gitmodules` 整份换回添加之前。
    ///
    /// - Throws: 子模块里有改动或未跟踪的文件时抛出 ``SubmoduleError/localModifications``，不做任何改动。
    public func undoAdd(_ addition: SubmoduleAddition) async throws {
        let ffiAddition = addition.ffiValue

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesUndoAdd(
                runner: ffiRunner,
                addition: ffiAddition,
                cancelToken: token
            )
        }
    }

    /// 删除子模块之前记下撤销要用的内容：指针、`.gitmodules`、本地配置里的段，以及会一起删掉的工作区。
    ///
    /// - Parameters:
    ///   - submodule: 要删除的子模块。
    ///   - keepsWorkingTree: 删除时保留工作区里的文件。
    public func removalRecord(of submodule: Submodule, keepsWorkingTree: Bool) async throws -> SubmoduleRemoval {
        let name = submodule.name
        let path = submodule.path

        let record = try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesRemovalRecord(
                runner: ffiRunner,
                name: name,
                path: path,
                keepsWorkingTree: keepsWorkingTree,
                cancelToken: token
            )
        }

        return SubmoduleRemoval(ffi: record)
    }

    /// 撤销删除子模块：重新检出删掉的工作区，写回索引里的指针，把 `.gitmodules` 整份换回删除之前，再写回本地配置里的段。
    public func undoDelete(_ removal: SubmoduleRemoval) async throws {
        let ffiRemoval = removal.ffiValue

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesUndoDelete(
                runner: ffiRunner,
                removal: ffiRemoval,
                cancelToken: token
            )
        }
    }

    /// 撤销把子模块移到 `newPath`：从新路径移回原路径，移动时同时改了名称的再改回原名。
    ///
    /// - Parameters:
    ///   - submodule: 移动之前的子模块。
    ///   - newPath: 移动到的路径。
    ///   - renamesSubmodule: 移动时是否把名称改成了新路径。
    public func undoMove(_ submodule: Submodule, to newPath: String, renamesSubmodule: Bool) async throws {
        let name = submodule.name
        let path = submodule.path

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesUndoMove(
                runner: ffiRunner,
                name: name,
                path: path,
                newPath: newPath,
                renamesSubmodule: renamesSubmodule,
                cancelToken: token
            )
        }
    }

    /// 撤销把子模块改名为 `newName`：改回原名；前提是新名称的子模块还在原来的路径上，原名称空着。
    ///
    /// - Parameters:
    ///   - submodule: 改名之前的子模块。
    ///   - newName: 改成的名称。
    public func undoRename(_ submodule: Submodule, to newName: String) async throws {
        let name = submodule.name
        let path = submodule.path

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesUndoRename(
                runner: ffiRunner,
                name: name,
                path: path,
                newName: newName,
                cancelToken: token
            )
        }
    }
}

// MARK: - Setting Undo

extension RepositorySubmodules {
    /// 修改本地配置里的子模块地址之前记下原值；新值与原值相同时返回 nil。
    ///
    /// - Parameters:
    ///   - submodule: 子模块。
    ///   - url: 新地址。
    public func localURLChange(of submodule: Submodule, to url: String) async throws -> SubmoduleSettingChange? {
        let name = submodule.name

        let change = try await runner.withSubmodulesFFI { ffiRunner, token in
            // swiftformat:disable:next acronyms
            try await ffiSubmodulesLocalUrlChange(
                runner: ffiRunner,
                name: name,
                url: url,
                cancelToken: token
            )
        }

        return change.map(SubmoduleSettingChange.init(ffi:))
    }

    /// 修改或删除本地配置里子模块的一个选项之前记下原值；新值与原值相同时返回 nil。
    ///
    /// - Parameters:
    ///   - option: 选项。
    ///   - submodule: 子模块。
    ///   - value: 新值；nil 表示删除。
    public func localOptionChange(
        _ option: SubmoduleOption,
        of submodule: Submodule,
        to value: String?
    ) async throws -> SubmoduleSettingChange? {
        let name = submodule.name
        let ffiOption = option.ffiValue

        let change = try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesLocalOptionChange(
                runner: ffiRunner,
                name: name,
                option: ffiOption,
                value: value,
                cancelToken: token
            )
        }

        return change.map(SubmoduleSettingChange.init(ffi:))
    }

    /// 撤销修改本地配置里子模块的一项设置：写回原值，原来没有设置的删掉；前提是这一项仍是修改之后的值。
    public func undoSettingChange(_ change: SubmoduleSettingChange) async throws {
        let ffiChange = change.ffiValue

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesUndoSettingChange(
                runner: ffiRunner,
                change: ffiChange,
                cancelToken: token
            )
        }
    }
}

// MARK: - Revision Undo

extension RepositorySubmodules {
    /// 在子模块里检出别的版本之前记下子模块的 HEAD，以及检出之后应有的 HEAD。
    ///
    /// - Parameters:
    ///   - revision: 要检出的分支或标签。
    ///   - submodule: 已检出的子模块。
    public func checkoutRecord(
        of revision: SubmoduleRevision,
        in submodule: Submodule
    ) async throws -> SubmoduleCheckout {
        let path = submodule.path
        let ffiRevision = revision.ffiValue

        let record = try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesCheckoutRecord(
                runner: ffiRunner,
                path: path,
                revision: ffiRevision,
                cancelToken: token
            )
        }

        return SubmoduleCheckout(ffi: record)
    }

    /// 撤销在子模块里检出别的版本：检出回原来的分支，原来是分离 HEAD 的以分离 HEAD 检出原来的提交。
    public func undoCheckout(_ checkout: SubmoduleCheckout) async throws {
        let ffiCheckout = checkout.ffiValue

        try await runner.withSubmodulesFFI { ffiRunner, token in
            try await ffiSubmodulesUndoCheckout(
                runner: ffiRunner,
                checkout: ffiCheckout,
                cancelToken: token
            )
        }
    }
}
