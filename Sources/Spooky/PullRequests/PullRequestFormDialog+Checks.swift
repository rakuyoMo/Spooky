import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices
import SwiftUI

/// 新建请求时源分支并入目标分支的冲突预览状态（直接复用无头引擎状态类型）。
typealias MergeConflictPreviewState = HeadlessMergeConflictPreviewState

/// 新建请求时检查 “源 → 目标” 是否已存在打开中请求的查重状态（直接复用无头引擎状态类型）。
typealias DuplicatePullRequestState = HeadlessDuplicatePullRequestState

// MARK: - PullRequestFormModel

/// 封装 ``HeadlessCreatePullRequestFormEngine`` 的薄 `@Observable` 表单状态桥接。
@MainActor
@Observable
final class PullRequestFormModel {
    /// 源远端。
    var sourceRemote = ""

    /// 源分支。
    var sourceBranch = ""

    /// 目标远端。
    var targetRemote = ""

    /// 目标分支。
    var targetBranch = ""

    /// 标题。
    private(set) var title = ""

    /// 描述。
    private(set) var description = ""

    /// 两侧是否为同一分支。
    private(set) var isIdentical = false

    /// 新建模式下源分支并入目标分支的冲突预览状态。
    private(set) var conflictPreviewState = MergeConflictPreviewState.idle

    /// 新建模式下同一 “源 → 目标” 打开中请求的查重状态。
    private(set) var duplicateState = DuplicatePullRequestState.idle

    /// 底层无头引擎是否已完成初始配置。
    private(set) var isConfigured = false

    /// 底层 Rust 表单无头状态机。
    @ObservationIgnored
    private var engine: HeadlessCreatePullRequestFormEngine? = nil

    /// 唯一提交预填任务。
    @ObservationIgnored
    private var prefillTask: Task<Void, Never>? = nil

    /// 本地合并冲突预览任务。
    @ObservationIgnored
    private var conflictTask: Task<Void, Never>? = nil

    /// 同方向打开中请求查重任务。
    @ObservationIgnored
    private var duplicateTask: Task<Void, Never>? = nil

    /// 初始化新建模式表单无头状态机并同步快照。
    func configureCreate(
        sourceRemote: String,
        sourceBranch: String,
        sourceProject: String,
        targetRemote: String,
        targetBranch: String,
        targetProject: String
    ) {
        engine = HeadlessCreatePullRequestFormEngine.create(
            sourceRemote: sourceRemote,
            sourceBranch: sourceBranch,
            sourceProject: sourceProject,
            targetRemote: targetRemote,
            targetBranch: targetBranch,
            targetProject: targetProject
        )
        isConfigured = true
        syncFromEngine(animatingStatus: false)
    }

    /// 初始化编辑模式表单无头状态机并同步快照。
    func configureEdit(
        request: PullRequest,
        targetRemote: String,
        targetProject: String
    ) {
        engine = HeadlessCreatePullRequestFormEngine.edit(
            request: request,
            targetRemote: targetRemote,
            targetProject: targetProject
        )
        isConfigured = true
        syncFromEngine(animatingStatus: false)
    }

    /// 记录用户手动修改标题。
    func setUserTitle(_ value: String) {
        guard let engine else {
            title = value
            return
        }

        engine.setUserTitle(value)
        syncFromEngine(animatingStatus: false)
    }

    /// 记录用户手动修改描述。
    func setUserDescription(_ value: String) {
        guard let engine else {
            description = value
            return
        }

        engine.setUserDescription(value)
        syncFromEngine(animatingStatus: false)
    }

    /// 查询表单当前是否允许提交。
    func canSubmit(canWrite: Bool) -> Bool {
        engine?.canSubmit(canWrite: canWrite) ?? false
    }

    /// 同步分支组合至 Rust 表单引擎，并按返回的异步票据执行预填、冲突预览与查重。
    func updateBranches(
        input: HeadlessCreatePullRequestBranchInput,
        runner: GitRunner?,
        client: HostingClient?
    ) {
        guard let engine else {
            return
        }

        let outcome = engine.updateBranches(input)
        syncFromEngine(animatingStatus: true)

        if let ticket = outcome.comparisonTicket {
            prefillTask?.cancel()
            conflictTask?.cancel()

            if let runner {
                prefillTask = Task { [weak self] in
                    await engine.executeCommitPrefill(ticket: ticket, runner: runner)
                    self?.syncFromEngine(animatingStatus: false)
                }

                conflictTask = Task { [weak self] in
                    await engine.executeConflictPreview(ticket: ticket, runner: runner)
                    self?.syncFromEngine(animatingStatus: true)
                }
            } else {
                prefillTask = nil
                conflictTask = nil
                applyStatusChange(conflict: .unavailable, duplicate: duplicateState, animating: true)
            }
        }

        if let ticket = outcome.duplicateTicket {
            duplicateTask?.cancel()

            if let client {
                duplicateTask = Task { [weak self] in
                    await engine.executeDuplicateCheck(ticket: ticket, client: client)
                    self?.syncFromEngine(animatingStatus: true)
                }
            } else {
                duplicateTask = nil
                engine.markDuplicateCheckUnavailable(ticket: ticket)
                syncFromEngine(animatingStatus: true)
            }
        }
    }

    /// 关闭对话框时取消所有在途检查任务并关闭底层无头引擎。
    func close() {
        prefillTask?.cancel()
        prefillTask = nil
        conflictTask?.cancel()
        conflictTask = nil
        duplicateTask?.cancel()
        duplicateTask = nil
        engine?.close()
    }

    /// 从底层引擎拉取只读快照并刷新全部镜像字段。
    private func syncFromEngine(animatingStatus: Bool) {
        guard let snapshot = engine?.snapshot else {
            return
        }

        sourceRemote = snapshot.sourceRemote
        sourceBranch = snapshot.sourceBranch
        targetRemote = snapshot.targetRemote
        targetBranch = snapshot.targetBranch
        title = snapshot.title
        description = snapshot.description
        isIdentical = snapshot.isIdentical

        applyStatusChange(
            conflict: snapshot.conflictPreview,
            duplicate: snapshot.duplicateState,
            animating: animatingStatus
        )
    }

    /// 按需在对话框动画中更新冲突预览与查重状态。
    private func applyStatusChange(
        conflict: MergeConflictPreviewState,
        duplicate: DuplicatePullRequestState,
        animating: Bool
    ) {
        guard conflictPreviewState != conflict || duplicateState != duplicate else {
            return
        }

        if animating {
            DialogAnimation.perform {
                conflictPreviewState = conflict
                duplicateState = duplicate
            }
        } else {
            conflictPreviewState = conflict
            duplicateState = duplicate
        }
    }
}

// MARK: - Check Rules

extension PullRequestFormDialog {
    /// 判断当前表单是否允许提交：委托 Rust 核心规则。
    nonisolated static func canSubmitForm(
        hasBranches: Bool,
        title: String,
        isIdentical: Bool,
        canWrite: Bool,
        duplicateState: DuplicatePullRequestState,
        isEditing: Bool
    ) -> Bool {
        HeadlessCreatePullRequestFormEngine.canSubmitForm(
            hasBranches: hasBranches,
            title: title,
            isIdentical: isIdentical,
            canWrite: canWrite,
            duplicateState: duplicateState,
            isEditing: isEditing
        )
    }

    /// 存在重复打开中请求时生成错误区提示文案；其余状态返回 nil。
    nonisolated static func duplicateErrorMessage(
        state: DuplicatePullRequestState,
        format: (String, [any CVarArg]) -> String
    ) -> String? {
        guard case .found(let existing) = state else {
            return nil
        }

        return format("duplicate.exists", [existing.id.reference, existing.title])
    }

    /// 格式化冲突文件列表摘要：不超过 3 项时以逗号连接，超过 3 项时展示前 3 项并统计剩余数量。
    nonisolated static func conflictFilesSummary(_ files: [String]) -> String {
        guard files.count > 3 else {
            return files.joined(separator: ", ")
        }

        let leading = files.prefix(3).joined(separator: ", ")
        let remaining = files.count - 3

        return AppLocalization.text("pullRequests.form.conflicts.more", leading, remaining)
    }

    /// 将仓库层返回的合并预览结果映射为表单状态。
    nonisolated static func conflictPreviewState(from preview: MergePreview) -> MergeConflictPreviewState {
        switch preview {
        case .clean: .clean
        case .unchanged: .unchanged
        case .conflicts(let files): .conflicts(files)
        case .unavailable: .unavailable
        }
    }

    /// 按远端名与分支名查找对应远端跟踪引用的提交对象标识。
    nonisolated static func remoteObjectID(
        remote: String,
        branch: String,
        in references: [RepositoryReference]
    ) -> String? {
        guard !remote.isEmpty, !branch.isEmpty else {
            return nil
        }

        let targetID = "refs/remotes/\(remote)/\(branch)"
        return references.first { $0.id == targetID }?.objectID
    }
}

// MARK: - Status Layout

extension PullRequestFormDialog {
    /// 放在 `DialogForm` 末尾的检查状态区，按 `isDialogFormStatus` 容器规范随状态平滑展开或收起。
    var checksStatusSection: some View {
        let visible = request == nil && (showsConflictStatus || showsDuplicateChecking)

        return VStack(alignment: .leading, spacing: 8) {
            if request == nil {
                if showsConflictStatus {
                    conflictStatusRow
                }

                if showsDuplicateChecking {
                    duplicateStatusRow
                }
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.top, visible ? 20 : 0)
        .frame(maxWidth: .infinity, alignment: .leading)
        .font(.system(size: 12))
        .foregroundStyle(.secondary)
        .containerValue(\.isDialogFormStatus, true)
    }

    /// 当前是否需要渲染冲突预览状态行。
    private var showsConflictStatus: Bool {
        switch currentConflictPreviewState {
        case .checking, .clean, .unchanged, .conflicts: true
        case .idle, .unavailable: false
        }
    }

    /// 当前是否需要渲染查重进行中提示行。
    private var showsDuplicateChecking: Bool {
        currentDuplicateState == .checking
    }

    /// 冲突预览对应的状态行。
    @ViewBuilder
    private var conflictStatusRow: some View {
        switch currentConflictPreviewState {
        case .checking:
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                ProgressView()
                    .controlSize(.small)
                    .frame(width: 18, height: 18)

                Text(AppLocalization.text("pullRequests.form.conflicts.checking"))
            }

        case .clean:
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                statusIcon("checkmark.circle.fill", color: .green)
                Text(AppLocalization.text("pullRequests.form.conflicts.clean"))
            }

        case .unchanged:
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                statusIcon("minus.circle", color: .secondary)
                Text(AppLocalization.text("pullRequests.form.conflicts.unchanged"))
            }

        case .conflicts(let files):
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                statusIcon("exclamationmark.triangle.fill", color: .orange)

                VStack(alignment: .leading, spacing: 2) {
                    Text(conflictTitle(for: files))
                        .foregroundStyle(.primary)

                    if !files.isEmpty {
                        Text(Self.conflictFilesSummary(files))
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .help(files.joined(separator: "\n"))

        case .idle, .unavailable:
            EmptyView()
        }
    }

    /// 查重进行中的状态行。
    private var duplicateStatusRow: some View {
        HStack(alignment: .firstTextBaseline, spacing: 4) {
            ProgressView()
                .controlSize(.small)
                .frame(width: 18, height: 18)

            Text(session.pullRequestText("duplicate.checking"))
        }
    }

    /// 冲突数量对应的本地化标题。
    private func conflictTitle(for files: [String]) -> String {
        files.count == 1
            ? AppLocalization.text("pullRequests.form.conflicts.found.one")
            : AppLocalization.text("pullRequests.form.conflicts.found", files.count)
    }

    /// 18 × 18 的状态图标，不参与辅助功能朗读。
    private func statusIcon(_ name: String, color: Color) -> some View {
        Image(systemName: name)
            .font(.system(size: 14))
            .foregroundStyle(color)
            .frame(width: 18, height: 18)
            .accessibilityHidden(true)
    }
}
