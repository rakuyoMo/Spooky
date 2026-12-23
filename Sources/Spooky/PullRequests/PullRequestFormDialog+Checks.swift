import SpookyMacAdapters
import SwiftUI

// MARK: - MergeConflictPreviewState

/// 新建请求时源分支并入目标分支的冲突预览状态。
enum MergeConflictPreviewState: Equatable, Sendable {
    /// 空闲或条件未满足，尚未触发冲突预览。
    case idle

    /// 正在计算合并冲突预览。
    case checking

    /// 可以干净合并，没有代码冲突。
    case clean

    /// 源分支相对目标分支没有需要合并的新增改动。
    case unchanged

    /// 检测到代码冲突，附带冲突文件路径列表。
    case conflicts([String])

    /// 仓库不可读或检查失败，不阻断创建且不显示噪音错误。
    case unavailable
}

// MARK: - DuplicatePullRequestState

/// 新建请求时检查 “源 → 目标” 是否已存在打开中请求的查重状态。
enum DuplicatePullRequestState: Equatable, Sendable {
    /// 空闲或条件未满足，尚未开始查重。
    case idle

    /// 正在查询托管服务是否存在重复请求。
    case checking

    /// 已存在匹配当前源分支与目标分支的打开中请求。
    case found(PullRequest)

    /// 确认不存在重复的打开中请求。
    case absent

    /// 查重请求失败，不阻断创建，交由服务端在提交时兜底。
    case failed
}

// MARK: - Check Rules

extension PullRequestFormDialog {
    /// 判断当前表单是否允许提交；新建模式下查重中或已存在重复请求时禁止提交，冲突预览不阻断创建。
    nonisolated static func canSubmitForm(
        hasBranches: Bool,
        title: String,
        isIdentical: Bool,
        canWrite: Bool,
        duplicateState: DuplicatePullRequestState,
        isEditing: Bool
    ) -> Bool {
        let hasTitle = !title.trimmingCharacters(in: .whitespaces).isEmpty

        guard hasBranches, hasTitle, !isIdentical, canWrite else {
            return false
        }

        // 编辑模式不做新建查重拦截，保持原有提交条件
        guard !isEditing else {
            return true
        }

        switch duplicateState {
        case .checking, .found:
            return false

        case .idle, .absent, .failed:
            return true
        }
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
        case .clean:
            .clean

        case .unchanged:
            .unchanged

        case .conflicts(let files):
            .conflicts(files)

        case .unavailable:
            .unavailable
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

// MARK: - Check Tasks & Status

extension PullRequestFormDialog {
    /// 源与目标的远端及分支是否均已选齐。
    var hasSelectedBranches: Bool {
        !currentSource.remote.isEmpty
            && !currentSource.branch.isEmpty
            && !currentTarget.remote.isEmpty
            && !currentTarget.branch.isEmpty
    }

    /// 源远端对应的托管项目路径。
    var sourceProject: String {
        candidates.first { $0.remote == currentSource.remote }?.project ?? ""
    }

    /// 查重任务的监听键，由源项目、源分支、目标项目与目标分支组成。
    var duplicateCheckKey: String {
        [sourceProject, currentSource.branch, targetProject, currentTarget.branch]
            .joined(separator: "\u{0}")
    }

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
        case .checking, .clean, .unchanged, .conflicts:
            true

        case .idle, .unavailable:
            false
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

    /// 新建模式下按 `commitComparisonKey` 异步执行合并冲突预览，杜绝过期结果倒灌。
    func loadConflictPreview() async {
        let key = commitComparisonKey

        guard
            request == nil,
            hasSelectedBranches,
            !isIdentical,
            let references = session.history.snapshot?.references,
            let sourceID = Self.remoteObjectID(
                remote: currentSource.remote,
                branch: currentSource.branch,
                in: references
            ),
            let targetID = Self.remoteObjectID(
                remote: currentTarget.remote,
                branch: currentTarget.branch,
                in: references
            )
        else {
            setConflictPreviewState(.idle)
            return
        }

        guard let runner = session.runner else {
            setConflictPreviewState(.unavailable)
            return
        }

        setConflictPreviewState(.checking)

        do {
            let preview = try await RepositoryPullRequests(runner: runner)
                .previewMerge(base: targetID, head: sourceID)

            // 提交引用已变化或任务已取消时丢弃过期预览
            guard !Task.isCancelled, commitComparisonKey == key else {
                return
            }

            setConflictPreviewState(Self.conflictPreviewState(from: preview))
        } catch {
            guard !Task.isCancelled, commitComparisonKey == key else {
                return
            }

            setConflictPreviewState(.unavailable)
        }
    }

    /// 新建模式下按 `duplicateCheckKey` 查询是否已存在相同方向的打开中请求。
    func loadDuplicateCheck() async {
        let key = duplicateCheckKey

        guard
            request == nil,
            hasSelectedBranches,
            !isIdentical,
            !sourceProject.isEmpty,
            !targetProject.isEmpty
        else {
            setDuplicateState(.idle)
            return
        }

        guard let client = session.pullRequests.client else {
            setDuplicateState(.failed)
            return
        }

        setDuplicateState(.checking)

        do {
            let existing = try await client.findOpenPullRequest(
                sourceProject: sourceProject,
                sourceBranch: currentSource.branch,
                targetProject: targetProject,
                targetBranch: currentTarget.branch
            )

            // 分支组合已变化或任务已取消时丢弃过期结果
            guard !Task.isCancelled, duplicateCheckKey == key else {
                return
            }

            setDuplicateState(existing.map(DuplicatePullRequestState.found) ?? .absent)
        } catch {
            guard !Task.isCancelled, duplicateCheckKey == key else {
                return
            }

            setDuplicateState(.failed)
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
