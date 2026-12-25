import Foundation
import SpookyCoreBindings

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
