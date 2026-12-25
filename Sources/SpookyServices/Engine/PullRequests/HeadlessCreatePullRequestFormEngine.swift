import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessMergeConflictPreviewState

/// 新建 / 编辑请求表单中的本地合并冲突预览状态，对应 Rust ``FfiMergeConflictPreviewState``。
public enum HeadlessMergeConflictPreviewState: Sendable, Equatable, Hashable {
    /// 空闲。
    case idle

    /// 正在计算。
    case checking

    /// 可干净合并。
    case clean

    /// 无新增改动。
    case unchanged

    /// 存在冲突文件列表。
    case conflicts([String])

    /// 无法计算或失败。
    case unavailable

    /// 从 Rust FFI 状态构造。
    package init(ffi: FfiMergeConflictPreviewState) {
        switch ffi {
        case .idle: self = .idle
        case .checking: self = .checking
        case .clean: self = .clean
        case .unchanged: self = .unchanged
        case .conflicts(let files): self = .conflicts(files)
        case .unavailable: self = .unavailable
        }
    }
}

// MARK: - HeadlessDuplicatePullRequestState

/// 新建请求表单中的同方向打开中请求查重状态，对应 Rust ``FfiDuplicatePullRequestState``。
public enum HeadlessDuplicatePullRequestState: Sendable, Equatable {
    /// 空闲。
    case idle

    /// 查重进行中。
    case checking

    /// 已存在重复的打开中请求。
    case found(PullRequest)

    /// 不存在重复请求。
    case absent

    /// 查重失败（放行提交）。
    case failed

    /// 转换为 Rust FFI 查重状态枚举。
    package var ffiValue: FfiDuplicatePullRequestState {
        switch self {
        case .idle: .idle
        case .checking: .checking
        case .found(let request): .found(request: request.ffi)
        case .absent: .absent
        case .failed: .failed
        }
    }

    /// 从 Rust FFI 状态构造。
    package init(ffi: FfiDuplicatePullRequestState) {
        switch ffi {
        case .idle: self = .idle
        case .checking: self = .checking
        case .found(let request): self = .found(PullRequest(ffi: request))
        case .absent: self = .absent
        case .failed: self = .failed
        }
    }
}

// MARK: - HeadlessCreatePullRequestBranchInput

/// 表单分支组合更新输入，对应 Rust ``FfiCreatePullRequestBranchInput``。
public struct HeadlessCreatePullRequestBranchInput: Sendable, Equatable, Hashable {
    /// 源分支远端名。
    public let sourceRemote: String

    /// 源分支名。
    public let sourceBranch: String

    /// 源项目路径。
    public let sourceProject: String

    /// 源分支提交哈希。
    public let sourceOID: String

    /// 目标分支远端名。
    public let targetRemote: String

    /// 目标分支名。
    public let targetBranch: String

    /// 目标项目路径。
    public let targetProject: String

    /// 目标分支提交哈希。
    public let targetOID: String

    /// 转换为 Rust FFI 分支更新输入记录。
    package var ffiValue: FfiCreatePullRequestBranchInput {
        FfiCreatePullRequestBranchInput(
            sourceRemote: sourceRemote,
            sourceBranch: sourceBranch,
            sourceProject: sourceProject,

            // swiftformat:disable acronyms
            sourceOid: sourceOID,
            targetRemote: targetRemote,
            targetBranch: targetBranch,
            targetProject: targetProject,
            targetOid: targetOID
            // swiftformat:enable acronyms
        )
    }

    /// 创建分支组合更新输入。
    public init(
        sourceRemote: String,
        sourceBranch: String,
        sourceProject: String,
        sourceOID: String,
        targetRemote: String,
        targetBranch: String,
        targetProject: String,
        targetOID: String
    ) {
        self.sourceRemote = sourceRemote
        self.sourceBranch = sourceBranch
        self.sourceProject = sourceProject
        self.sourceOID = sourceOID
        self.targetRemote = targetRemote
        self.targetBranch = targetBranch
        self.targetProject = targetProject
        self.targetOID = targetOID
    }
}

// MARK: - HeadlessCreatePullRequestComparisonTicket

/// 新建请求表单比较与冲突预览任务票据。
public struct HeadlessCreatePullRequestComparisonTicket: Sendable {
    /// 底层 Rust 票据。
    package let ffi: FfiCreatePullRequestComparisonTicket

    /// 对应的比较指纹键。
    public var comparisonKey: String {
        ffi.comparisonKey()
    }

    /// 本次任务代次。
    public var generation: UInt64 {
        ffi.generation()
    }

    /// 包装底层票据。
    package init(ffi: FfiCreatePullRequestComparisonTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessCreatePullRequestDuplicateTicket

/// 新建请求表单查重任务票据。
public struct HeadlessCreatePullRequestDuplicateTicket: Sendable {
    /// 底层 Rust 票据。
    package let ffi: FfiCreatePullRequestDuplicateTicket

    /// 对应的查重指纹键。
    public var duplicateKey: String {
        ffi.duplicateKey()
    }

    /// 本次任务代次。
    public var generation: UInt64 {
        ffi.generation()
    }

    /// 包装底层票据。
    package init(ffi: FfiCreatePullRequestDuplicateTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessCreatePullRequestBranchUpdateOutcome

/// 更新表单分支组合后需要执行的异步任务票据集合。
public struct HeadlessCreatePullRequestBranchUpdateOutcome: Sendable {
    /// 比较与冲突预览任务票据（无需重算时为 `nil`）。
    public let comparisonTicket: HeadlessCreatePullRequestComparisonTicket?

    /// 同方向重复请求查重票据（无需重算时为 `nil`）。
    public let duplicateTicket: HeadlessCreatePullRequestDuplicateTicket?

    /// 从 Rust FFI 结果构造。
    package init(ffi: FfiCreatePullRequestBranchUpdateOutcome) {
        comparisonTicket = ffi.comparisonTicket.map(HeadlessCreatePullRequestComparisonTicket.init(ffi:))
        duplicateTicket = ffi.duplicateTicket.map(HeadlessCreatePullRequestDuplicateTicket.init(ffi:))
    }
}

// MARK: - HeadlessCreatePullRequestFormSnapshot

/// 新建 / 编辑 Pull Request 表单只读快照，对应 Rust ``FfiCreatePullRequestFormSnapshot``。
public struct HeadlessCreatePullRequestFormSnapshot: Sendable, Equatable {
    /// 是否为编辑模式。
    public let isEditing: Bool

    /// 源分支远端名。
    public let sourceRemote: String

    /// 源分支名。
    public let sourceBranch: String

    /// 源项目路径。
    public let sourceProject: String

    /// 目标分支远端名。
    public let targetRemote: String

    /// 目标分支名。
    public let targetBranch: String

    /// 目标项目路径。
    public let targetProject: String

    /// 当前标题。
    public let title: String

    /// 当前描述。
    public let description: String

    /// 用户是否手动编辑过标题。
    public let titleWasEdited: Bool

    /// 用户是否手动编辑过描述。
    public let descriptionWasEdited: Bool

    /// 标题是否来自唯一提交自动预填。
    public let titleWasAutoFilled: Bool

    /// 描述是否来自唯一提交自动预填。
    public let descriptionWasAutoFilled: Bool

    /// 本地合并冲突预览状态。
    public let conflictPreview: HeadlessMergeConflictPreviewState

    /// 同方向打开中请求查重状态。
    public let duplicateState: HeadlessDuplicatePullRequestState

    /// 两侧是否为同一分支。
    public let isIdentical: Bool

    /// 当前提交比较指纹键。
    public let commitComparisonKey: String

    /// 当前重复请求查重指纹键。
    public let duplicateCheckKey: String

    /// 从 Rust FFI 表单快照构造。
    package init(ffi: FfiCreatePullRequestFormSnapshot) {
        isEditing = ffi.isEditing
        sourceRemote = ffi.sourceRemote
        sourceBranch = ffi.sourceBranch
        sourceProject = ffi.sourceProject
        targetRemote = ffi.targetRemote
        targetBranch = ffi.targetBranch
        targetProject = ffi.targetProject
        title = ffi.title
        description = ffi.description
        titleWasEdited = ffi.titleWasEdited
        descriptionWasEdited = ffi.descriptionWasEdited
        titleWasAutoFilled = ffi.titleWasAutoFilled
        descriptionWasAutoFilled = ffi.descriptionWasAutoFilled
        conflictPreview = HeadlessMergeConflictPreviewState(ffi: ffi.conflictPreview)
        duplicateState = HeadlessDuplicatePullRequestState(ffi: ffi.duplicateState)
        isIdentical = ffi.isIdentical
        commitComparisonKey = ffi.commitComparisonKey
        duplicateCheckKey = ffi.duplicateCheckKey
    }
}

// MARK: - HeadlessCreatePullRequestFormEngine

/// 新建 / 编辑 Pull Request 表单无头状态机：薄桥接至 Rust ``FfiCreatePullRequestFormEngine``。
@MainActor
public final class HeadlessCreatePullRequestFormEngine {
    /// 底层 Rust 表单状态机。
    package let ffi: FfiCreatePullRequestFormEngine

    /// 当前表单只读快照。
    public var snapshot: HeadlessCreatePullRequestFormSnapshot {
        HeadlessCreatePullRequestFormSnapshot(ffi: ffi.snapshot())
    }

    /// 两侧是否为同一分支。
    public var isIdentical: Bool {
        ffi.isIdentical()
    }

    /// 使用既有 Rust 表单状态机构造无头封装。
    package init(ffi: FfiCreatePullRequestFormEngine) {
        self.ffi = ffi
    }

    /// 判断新建 / 编辑请求表单是否允许提交（委托 Rust 核心规则）。
    public nonisolated static func canSubmitForm(
        hasBranches: Bool,
        title: String,
        isIdentical: Bool,
        canWrite: Bool,
        duplicateState: HeadlessDuplicatePullRequestState,
        isEditing: Bool
    ) -> Bool {
        ffiPrCanSubmitForm(
            hasBranches: hasBranches,
            title: title,
            isIdentical: isIdentical,
            canWrite: canWrite,
            duplicateState: duplicateState.ffiValue,
            isEditing: isEditing
        )
    }

    /// 判断新建 / 编辑请求表单源与目标是否为同一分支（委托 Rust 核心规则）。
    public nonisolated static func isIdenticalBranches(
        sourceRemote: String,
        sourceBranch: String,
        targetRemote: String,
        targetBranch: String,
        editingRequest: PullRequest?
    ) -> Bool {
        ffiPrIsIdenticalBranches(
            sourceRemote: sourceRemote,
            sourceBranch: sourceBranch,
            targetRemote: targetRemote,
            targetBranch: targetBranch,
            editingRequest: editingRequest?.ffi
        )
    }

    /// 创建新建模式表单状态机。
    public static func create(
        sourceRemote: String,
        sourceBranch: String,
        sourceProject: String,
        targetRemote: String,
        targetBranch: String,
        targetProject: String
    ) -> HeadlessCreatePullRequestFormEngine {
        HeadlessCreatePullRequestFormEngine(
            ffi: FfiCreatePullRequestFormEngine.newCreate(
                sourceRemote: sourceRemote,
                sourceBranch: sourceBranch,
                sourceProject: sourceProject,
                targetRemote: targetRemote,
                targetBranch: targetBranch,
                targetProject: targetProject
            )
        )
    }

    /// 创建编辑模式表单状态机。
    public static func edit(
        request: PullRequest,
        targetRemote: String,
        targetProject: String
    ) -> HeadlessCreatePullRequestFormEngine {
        HeadlessCreatePullRequestFormEngine(
            ffi: FfiCreatePullRequestFormEngine.newEdit(
                request: request.ffi,
                targetRemote: targetRemote,
                targetProject: targetProject
            )
        )
    }

    /// 当前表单是否允许提交。
    public func canSubmit(canWrite: Bool) -> Bool {
        ffi.canSubmit(canWrite: canWrite)
    }

    /// 用户手动修改标题。
    public func setUserTitle(_ title: String) {
        ffi.setUserTitle(title: title)
    }

    /// 用户手动修改描述。
    public func setUserDescription(_ description: String) {
        ffi.setUserDescription(description: description)
    }

    /// 更新分支组合并返回需要执行的异步任务票据。
    public func updateBranches(
        _ input: HeadlessCreatePullRequestBranchInput
    ) -> HeadlessCreatePullRequestBranchUpdateOutcome {
        HeadlessCreatePullRequestBranchUpdateOutcome(
            ffi: ffi.updateBranches(input: input.ffiValue)
        )
    }

    /// 缺少客户端时标记查重失败（放行提交）。
    public func markDuplicateCheckUnavailable(
        ticket: HeadlessCreatePullRequestDuplicateTicket
    ) {
        ffi.markDuplicateCheckUnavailable(ticket: ticket.ffi)
    }

    /// 异步执行唯一提交预填。
    public func executeCommitPrefill(
        ticket: HeadlessCreatePullRequestComparisonTicket,
        runner: GitRunner
    ) async {
        do {
            try await runner.remote?.requireBundledWrapper()
        } catch {
            return
        }

        let ffiEngine = ffi
        let ffiTicket = ticket.ffi
        let ffiRunner = runner.ffi

        try? await withRustCancellation { token in
            await ffiEngine.executeCommitPrefill(
                ticket: ffiTicket,
                runner: ffiRunner,
                cancelToken: token
            )
        }
    }

    /// 异步执行本地合并冲突预览。
    public func executeConflictPreview(
        ticket: HeadlessCreatePullRequestComparisonTicket,
        runner: GitRunner
    ) async {
        do {
            try await runner.remote?.requireBundledWrapper()
        } catch {
            return
        }

        let ffiEngine = ffi
        let ffiTicket = ticket.ffi
        let ffiRunner = runner.ffi

        try? await withRustCancellation { token in
            await ffiEngine.executeConflictPreview(
                ticket: ffiTicket,
                runner: ffiRunner,
                cancelToken: token
            )
        }
    }

    /// 异步执行同方向打开中请求查重。
    public func executeDuplicateCheck(
        ticket: HeadlessCreatePullRequestDuplicateTicket,
        client: HostingClient
    ) async {
        let ffiEngine = ffi
        let ffiTicket = ticket.ffi
        let ffiClient = client.ffi

        try? await withRustCancellation { token in
            await ffiEngine.executeDuplicateCheck(
                ticket: ffiTicket,
                client: ffiClient,
                cancelToken: token
            )
        }
    }

    /// 关闭表单并取消在途异步任务。
    public func close() {
        ffi.close()
    }
}
