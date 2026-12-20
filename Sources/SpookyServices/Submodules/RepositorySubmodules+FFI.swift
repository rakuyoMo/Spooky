import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - GitRunner + Submodules FFI

extension GitRunner {
    /// 确认远端包装器就绪，经协作取消执行子模块 FFI 调用，并统一转换服务层错误。
    func withSubmodulesFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await remote?.requireBundledWrapper()
        let ffiRunner = ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapSubmoduleError(error)
        }
    }
}

// MARK: - SubmoduleConfigurationScope + FFI

extension SubmoduleConfigurationScope {
    /// 转换为 Rust FFI 子模块配置作用域。
    var ffiValue: FfiSubmoduleConfigurationScope {
        switch self {
        case .shared: .shared
        case .local: .local
        }
    }
}

// MARK: - SubmoduleOption + FFI

extension SubmoduleOption {
    /// 转换为 Rust FFI 子模块选项枚举。
    var ffiValue: FfiSubmoduleOption {
        switch self {
        case .fetchRecurseSubmodules: .fetchRecurseSubmodules
        case .ignore: .ignore
        case .update: .update
        }
    }
}

// MARK: - SubmoduleSettings + FFI

extension SubmoduleSettings {
    /// 从 Rust FFI 子模块配置段构造领域模型。
    package init(ffi settings: FfiSubmoduleSettings) {
        self.init(
            path: settings.path,
            url: settings.url,
            fetchRecurseSubmodules: settings.fetchRecurseSubmodules,
            ignore: settings.ignore,
            update: settings.update
        )
    }
}

// MARK: - SubmoduleState + FFI

extension SubmoduleState {
    /// 转换为 Rust FFI 子模块检出状态。
    package var ffiValue: FfiSubmoduleState {
        switch self {
        case .unknown: .unknown
        case .uninitialized: .uninitialized
        case .clean: .clean
        case .updated: .updated
        case .unmerged: .unmerged
        }
    }

    /// 从 Rust FFI 子模块检出状态构造领域模型。
    package init(ffi state: FfiSubmoduleState) {
        self =
            switch state {
            case .unknown: .unknown
            case .uninitialized: .uninitialized
            case .clean: .clean
            case .updated: .updated
            case .unmerged: .unmerged
            }
    }
}

// MARK: - SubmoduleProblem + FFI

extension SubmoduleProblem {
    /// 转换为 Rust FFI 子模块问题类型。
    package var ffiValue: FfiSubmoduleProblem {
        switch self {
        case .missingConfiguration: .missingConfiguration
        case .missingPointer: .missingPointer
        }
    }

    /// 从 Rust FFI 子模块问题类型构造领域模型。
    package init(ffi problem: FfiSubmoduleProblem) {
        self =
            switch problem {
            case .missingConfiguration: .missingConfiguration
            case .missingPointer: .missingPointer
            }
    }
}

// MARK: - Submodule + FFI

extension Submodule {
    /// 从 Rust FFI 子模块记录构造领域模型。
    package init(ffi submodule: FfiSubmodule) {
        self.init(
            name: submodule.name,
            path: submodule.path,
            shared: submodule.shared.map(SubmoduleSettings.init(ffi:)),
            local: submodule.local.map(SubmoduleSettings.init(ffi:)),
            pointer: submodule.pointer,
            checkedOut: submodule.checkedOut,
            state: SubmoduleState(ffi: submodule.state),
            problem: submodule.problem.map(SubmoduleProblem.init(ffi:)),
            needsSynchronizing: submodule.needsSynchronizing
        )
    }
}

// MARK: - SubmoduleSummary + FFI

extension SubmoduleSummary {
    /// 从 Rust FFI 子模块概况记录构造领域模型。
    package init(ffi summary: FfiSubmoduleSummary) {
        self.init(
            changes: Int(summary.changes),
            ahead: Int(summary.ahead),
            behind: Int(summary.behind)
        )
    }
}

// MARK: - SubmoduleRevision + FFI

extension SubmoduleRevision {
    /// 转换为 Rust FFI 子模块版本记录。
    package var ffiValue: FfiSubmoduleRevision {
        FfiSubmoduleRevision(
            reference: reference,
            isCurrent: isCurrent
        )
    }

    /// 从 Rust FFI 子模块版本记录构造领域模型。
    package init(ffi revision: FfiSubmoduleRevision) {
        self.init(
            reference: revision.reference,
            isCurrent: revision.isCurrent
        )
    }
}

// MARK: - SubmoduleFileState + FFI

extension SubmoduleFileState {
    /// 转换为 Rust FFI `.gitmodules` 文件状态快照。
    var ffiValue: FfiSubmoduleFileState {
        FfiSubmoduleFileState(
            staged: staged,
            content: content,
            entries: entries.map { FfiConfigEntry(key: $0.key, value: $0.value) }
        )
    }

    /// 从 Rust FFI `.gitmodules` 文件状态快照构造服务模型。
    init(ffi state: FfiSubmoduleFileState) {
        self.init(
            staged: state.staged,
            content: state.content,
            entries: state.entries.map { ConfigEntry(key: $0.key, value: $0.value) }
        )
    }
}

// MARK: - SubmoduleAddition + FFI

extension SubmoduleAddition {
    /// 转换为 Rust FFI 添加子模块撤销记录。
    var ffiValue: FfiSubmoduleAddition {
        FfiSubmoduleAddition(
            path: path,
            file: file.ffiValue
        )
    }

    /// 从 Rust FFI 添加子模块撤销记录构造服务模型。
    init(ffi addition: FfiSubmoduleAddition) {
        self.init(
            path: addition.path,
            file: SubmoduleFileState(ffi: addition.file)
        )
    }
}

// MARK: - SubmoduleRemoval + FFI

extension SubmoduleRemoval.Worktree {
    /// 转换为 Rust FFI 子模块删除工作区状态。
    var ffiValue: FfiSubmoduleRemovalWorktree {
        switch self {
        case .repository(let gitDirectory):
            .repository(gitDirectory: gitDirectory)

        case .directory:
            .directory
        }
    }

    /// 从 Rust FFI 子模块删除工作区状态构造服务模型。
    init(ffi worktree: FfiSubmoduleRemovalWorktree) {
        self =
            switch worktree {
            case .repository(let gitDirectory):
                .repository(gitDirectory: gitDirectory)

            case .directory:
                .directory
            }
    }
}

extension SubmoduleRemoval {
    /// 转换为 Rust FFI 删除子模块撤销记录。
    var ffiValue: FfiSubmoduleRemoval {
        FfiSubmoduleRemoval(
            name: name,
            path: path,
            pointer: pointer,
            file: file.ffiValue,
            localSettings: localSettings.map { FfiConfigEntry(key: $0.key, value: $0.value) },
            worktree: worktree?.ffiValue
        )
    }

    /// 从 Rust FFI 删除子模块撤销记录构造服务模型。
    init(ffi removal: FfiSubmoduleRemoval) {
        self.init(
            name: removal.name,
            path: removal.path,
            pointer: removal.pointer,
            file: SubmoduleFileState(ffi: removal.file),
            localSettings: removal.localSettings.map { ConfigEntry(key: $0.key, value: $0.value) },
            worktree: removal.worktree.map(Worktree.init(ffi:))
        )
    }
}

// MARK: - SubmoduleSettingChange + FFI

extension SubmoduleSettingChange {
    /// 转换为 Rust FFI 子模块设置变更撤销记录。
    var ffiValue: FfiSubmoduleSettingChange {
        FfiSubmoduleSettingChange(
            key: key,
            previous: previous,
            current: current
        )
    }

    /// 从 Rust FFI 子模块设置变更撤销记录构造服务模型。
    init(ffi change: FfiSubmoduleSettingChange) {
        self.init(
            key: change.key,
            previous: change.previous,
            current: change.current
        )
    }
}

// MARK: - SubmoduleCheckout + FFI

extension SubmoduleCheckout.Head {
    /// 转换为 Rust FFI 子模块 HEAD 位置。
    var ffiValue: FfiSubmoduleHead {
        switch self {
        case .branch(let name):
            .branch(name: name)

        case .detached(let commit):
            .detached(commit: commit)
        }
    }

    /// 从 Rust FFI 子模块 HEAD 位置构造服务模型。
    init(ffi head: FfiSubmoduleHead) {
        self =
            switch head {
            case .branch(let name):
                .branch(name)

            case .detached(let commit):
                .detached(commit)
            }
    }
}

extension SubmoduleCheckout {
    /// 转换为 Rust FFI 子模块检出撤销记录。
    var ffiValue: FfiSubmoduleCheckout {
        FfiSubmoduleCheckout(
            path: path,
            previous: previous.ffiValue,
            current: current.ffiValue
        )
    }

    /// 从 Rust FFI 子模块检出撤销记录构造服务模型。
    init(ffi checkout: FfiSubmoduleCheckout) {
        self.init(
            path: checkout.path,
            previous: Head(ffi: checkout.previous),
            current: Head(ffi: checkout.current)
        )
    }
}
