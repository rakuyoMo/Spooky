import SpookyDomain
import SpookyMacAdapters
import SpookyServices
import SwiftUI

// MARK: - PullRequestFormDialog

/// 新建或修改请求：Source、Target 两行各是远端与它的远端分支，下面是标题与描述。
///
/// 表单状态、唯一提交预填、本地冲突预览、同方向查重与提交拦截均委托无头 ``HeadlessCreatePullRequestFormEngine``。
struct PullRequestFormDialog: View {
    /// 发起动作的窗口会话。
    let session: RepositorySession

    /// 要修改的请求；新建时为 nil。
    let request: PullRequest?

    /// 新建时预选的源分支。
    var preselectedBranch: String? = nil

    /// 关闭 sheet。
    let close: () -> Void

    /// 委托 Rust ``HeadlessCreatePullRequestFormEngine`` 的表单状态桥接。
    @State
    private var model = PullRequestFormModel()

    /// 480 宽的对话框骨架：标题与说明写出服务名与目标项目，表单的输入框从输入列开始，右缘与表单的右边距对齐。
    var body: some View {
        let texts = Self.texts(editing: request, instance: instance, project: targetProject, in: session)

        DialogLayout(
            title: texts.title,
            message: texts.message,
            submitTitle: texts.submit,
            error: error,
            canSubmit: canSubmit,
            cancel: close,
            submit: submit
        ) {
            DialogForm {
                DialogFormRow(label: AppLocalization.text("pullRequests.source")) {
                    if let request {
                        fixedSource(request)
                    } else {
                        branchPickers(remote: $model.sourceRemote, branch: $model.sourceBranch)
                    }
                }

                DialogFormRow(label: AppLocalization.text("pullRequests.target")) {
                    branchPickers(remote: $model.targetRemote, branch: $model.targetBranch)
                }

                DialogFormRow(label: AppLocalization.text("pullRequests.titleField")) {
                    TextField("", text: titleBinding, prompt: Text(AppLocalization.text("pullRequests.required")))
                        .frame(maxWidth: .infinity)
                }

                DialogFormRow(label: AppLocalization.text("pullRequests.description"), alignment: .top) {
                    descriptionEditor
                }

                checksStatusSection
            }
        }
        .onAppear(perform: prepare)
        .onDisappear { model.close() }
        .onChange(of: session.pullRequests.target) { prepare() }
        .onChange(of: branchSyncKey) { syncBranches() }
    }
}

// MARK: - Rules

extension PullRequestFormDialog {
    /// 只有唯一差集提交时提供标题与正文，并保留用户已编辑的字段。
    nonisolated static func commitMessagePrefill(
        commits: [HistoryCommit],
        preservesTitle: Bool,
        preservesBody: Bool,
        isCancelled: Bool = false,
        comparisonIsCurrent: Bool = true
    ) -> (title: String?, body: String?)? {
        guard !isCancelled, comparisonIsCurrent, commits.count == 1 else {
            return nil
        }

        let commit = commits[0]

        return (
            preservesTitle ? nil : commit.subject,
            preservesBody ? nil : commit.body ?? ""
        )
    }

    /// 标题、说明与主按钮的文案：写出服务名与目标项目，修改时还写出编号。
    ///
    /// - Parameters:
    ///   - request: 要修改的请求；新建时为 nil。
    ///   - instance: 请求所在的实例；新建时没有所选的账号则为 nil。
    ///   - project: 目标项目的路径。
    ///   - session: 按它选中远端的服务取 Pull Request 或 Merge Request 的叫法。
    static func texts(
        editing request: PullRequest?,
        instance: HostingInstance?,
        project: String,
        in session: RepositorySession
    ) -> (title: String, message: String, submit: String) {
        let service = instance.map(AccountsSettingsView.serviceTitle) ?? ""

        guard let request else {
            return (
                session.pullRequestText("create.title", service),
                session.pullRequestText("create.message", service, project),
                session.pullRequestText("create.submit")
            )
        }

        return (
            session.pullRequestText("edit.title", service, request.id.reference),
            session.pullRequestText("edit.message", request.id.reference, service, project),
            session.pullRequestText("edit.submit")
        )
    }

    /// 两侧是同一个分支：委托 Rust 核心判定。
    ///
    /// - Parameters:
    ///   - source: 新建时选的源远端与分支；修改时不用。
    ///   - target: 选的目标远端与分支。
    ///   - request: 要修改的请求；新建时为 nil。
    static func isIdentical(
        source: (remote: String, branch: String),
        target: (remote: String, branch: String),
        editing request: PullRequest?
    ) -> Bool {
        HeadlessCreatePullRequestFormEngine.isIdenticalBranches(
            sourceRemote: source.remote,
            sourceBranch: source.branch,
            targetRemote: target.remote,
            targetBranch: target.branch,
            editingRequest: request
        )
    }
}

// MARK: - Form

extension PullRequestFormDialog {
    /// 与所选账号在同一实例上的远端与它们的项目路径。
    var candidates: [(remote: String, project: String)] {
        guard let account = session.pullRequests.account else {
            return []
        }

        return session.pullRequests.remotes.compactMap { remote in
            guard let url = remote.url else { return nil }

            // 选中的远端沿用它对应的项目，手动关联的项目也算
            if remote.name == session.pullRequests.remote, let project = session.pullRequests.project {
                return (remote.name, project)
            }

            return account.instance.projectPath(forRemote: url).map { (remote.name, $0) }
        }
    }

    /// 请求所在的实例：修改时是请求的实例，新建时是所选账号的实例。
    private var instance: HostingInstance? {
        request?.id.instance ?? session.pullRequests.account?.instance
    }

    /// 源远端对应的托管项目路径。
    var sourceProject: String {
        candidates.first { $0.remote == model.sourceRemote }?.project ?? ""
    }

    /// 目标项目的路径：修改时是请求所在的项目，新建时随 Target 的远端变化。
    var targetProject: String {
        if let request {
            return request.id.project
        }

        return candidates.first { $0.remote == model.targetRemote }?.project ?? ""
    }

    /// 当前合并冲突预览状态。
    var currentConflictPreviewState: MergeConflictPreviewState {
        model.conflictPreviewState
    }

    /// 当前重复请求检查状态。
    var currentDuplicateState: DuplicatePullRequestState {
        model.duplicateState
    }

    /// 标题输入绑定：用户编辑后写入底层引擎并保护不被异步预填覆盖。
    private var titleBinding: Binding<String> {
        Binding(
            get: { model.title },
            set: { model.setUserTitle($0) }
        )
    }

    /// 描述输入绑定：用户编辑后写入底层引擎并保护不被异步预填覆盖。
    private var descriptionBinding: Binding<String> {
        Binding(
            get: { model.description },
            set: { model.setUserDescription($0) }
        )
    }

    /// 驱动分支组合同步的组合键：源/目标远端、分支、项目与远端跟踪提交变化时重新同步。
    private var branchSyncKey: String {
        let references = session.history.snapshot?.references ?? []
        let sourceOID = Self.remoteObjectID(remote: model.sourceRemote, branch: model.sourceBranch, in: references) ?? ""
        let targetOID = Self.remoteObjectID(remote: model.targetRemote, branch: model.targetBranch, in: references) ?? ""

        return [
            model.sourceRemote,
            model.sourceBranch,
            sourceProject,
            sourceOID,
            model.targetRemote,
            model.targetBranch,
            targetProject,
            targetOID,
            model.isConfigured ? "1" : "0",
        ]
        .joined(separator: "\u{0}")
    }

    /// 错误区：没有可用的远端、两侧是同一个分支、已存在相同打开中请求，以及服务器已断开；都没有时为 nil。
    private var error: String? {
        let duplicateMessage = request == nil
            ? Self.duplicateErrorMessage(state: model.duplicateState) { key, arguments in
                AppLocalization.text(
                    (session.usesMergeRequests ? "mr." : "pr.") + key,
                    arguments: arguments
                )
            }
            : nil

        let messages = [
            candidates.isEmpty ? AppLocalization.text("pullRequests.noProjects") : nil,
            model.isIdentical ? AppLocalization.text("pullRequests.error.sameBranch") : nil,
            duplicateMessage,
            session.canWrite ? nil : AppLocalization.text("dialog.blocked"),
        ]

        let text = messages.compactMap(\.self).joined(separator: "\n")
        return text.isEmpty ? nil : text
    }

    /// 是否允许提交（委托底层 ``HeadlessCreatePullRequestFormEngine.canSubmit``）。
    private var canSubmit: Bool {
        model.canSubmit(canWrite: session.canWrite)
    }

    /// 占满输入列、高 64 的描述，带边框，回车换行；内容为空时叠上 “Optional” 的占位文字。
    private var descriptionEditor: some View {
        TextEditor(text: descriptionBinding)
            .font(.system(size: 13))
            .frame(maxWidth: .infinity, minHeight: 64, maxHeight: 64)
            .overlay(alignment: .topLeading) {
                if model.description.isEmpty {
                    Text(AppLocalization.text("pullRequests.optional"))
                        .font(.system(size: 13))
                        .foregroundStyle(Color(nsColor: .placeholderTextColor))
                        .padding(.leading, 5)
                        .allowsHitTesting(false)
                        .accessibilityHidden(true)
                }
            }
            .overlay(RoundedRectangle(cornerRadius: 4).stroke(AppPalette.color("general_border_color")))
    }

    /// 修改时的 Source 一行：远端与分支两个下拉平分输入列的宽度，各只有一项，不可改。
    private func fixedSource(_ request: PullRequest) -> some View {
        let project = request.source.project ?? ""
        let remote = candidates.first { $0.project == project }?.remote

        return HStack(spacing: 8) {
            Picker("", selection: .constant(0)) {
                Text(remote.map { $0 + " (" + project + ")" } ?? project).tag(0)
            }
            .labelsHidden()

            Picker("", selection: .constant(0)) {
                Text(request.source.branch).tag(0)
            }
            .labelsHidden()
        }
        .flexibleButtonSizing()
        .frame(maxWidth: .infinity)
        .disabled(true)
    }

    /// 远端下拉与它的远端分支下拉，平分输入列的宽度；修改时远端固定为请求的目标项目。
    private func branchPickers(remote: Binding<String>, branch: Binding<String>) -> some View {
        HStack(spacing: 8) {
            Picker("", selection: remote) {
                ForEach(candidates, id: \.remote) { candidate in
                    Text(candidate.remote + " (" + candidate.project + ")").tag(candidate.remote)
                }
            }
            .labelsHidden()
            .disabled(request != nil)

            Picker("", selection: branch) {
                ForEach(branches(of: remote.wrappedValue), id: \.self) { name in
                    Text(name).tag(name)
                }
            }
            .labelsHidden()
        }
        .flexibleButtonSizing()
        .frame(maxWidth: .infinity)
    }

    /// 远端的远端分支短名，不含 HEAD 这类符号引用。
    private func branches(of remote: String) -> [String] {
        let prefix = "refs/remotes/" + remote + "/"

        return (session.history.snapshot?.references ?? [])
            .filter { $0.id.hasPrefix(prefix) && $0.symbolicTarget == nil }
            .map { String($0.id.dropFirst(prefix.count)) }
    }

    /// 初始化表单底层无头引擎：修改时填入请求现有内容；新建时按预选 / 当前分支与默认分支初始化。
    private func prepare() {
        let selected = session.pullRequests.remote ?? candidates.first?.remote ?? ""

        guard !selected.isEmpty, !model.isConfigured else {
            return
        }

        if let request {
            model.configureEdit(
                request: request,
                targetRemote: selected,
                targetProject: request.id.project
            )
            syncBranches()
            return
        }

        let branch = preselectedBranch ?? session.status?.branch.head ?? ""
        let upstream = session.history.branches.first { $0.isLocal && $0.name == branch }?.upstreamRemote
        let remotes = candidates.map(\.remote)

        let sourceRemote = upstream.flatMap { remotes.contains($0) ? $0 : nil } ?? selected
        let sourceBranch = branches(of: sourceRemote).contains(branch) ? branch : ""
        let snapshot = session.history.snapshot
        let remote = snapshot?.remotes.first { $0.name == selected }
        let fallback = remote.flatMap { snapshot?.defaultBranch(for: $0) }
            .map { String($0.dropFirst(("refs/remotes/" + selected + "/").count)) }
        let targetBranch = fallback ?? branches(of: selected).first ?? ""

        let sourceProj = candidates.first { $0.remote == sourceRemote }?.project ?? ""
        let targetProj = candidates.first { $0.remote == selected }?.project ?? ""

        model.configureCreate(
            sourceRemote: sourceRemote,
            sourceBranch: sourceBranch,
            sourceProject: sourceProj,
            targetRemote: selected,
            targetBranch: targetBranch,
            targetProject: targetProj
        )

        syncBranches()
    }

    /// 将当前选中的分支组合与引用哈希同步至 Rust 表单引擎，并按返回的票据驱动异步检查。
    private func syncBranches() {
        guard model.isConfigured else {
            return
        }

        let references = session.history.snapshot?.references ?? []
        let sourceOID = Self.remoteObjectID(remote: model.sourceRemote, branch: model.sourceBranch, in: references) ?? ""
        let targetOID = Self.remoteObjectID(remote: model.targetRemote, branch: model.targetBranch, in: references) ?? ""

        let input = HeadlessCreatePullRequestBranchInput(
            sourceRemote: model.sourceRemote,
            sourceBranch: model.sourceBranch,
            sourceProject: sourceProject,
            sourceOID: sourceOID,
            targetRemote: model.targetRemote,
            targetBranch: model.targetBranch,
            targetProject: targetProject,
            targetOID: targetOID
        )

        model.updateBranches(
            input: input,
            runner: session.runner,
            client: session.pullRequests.client
        )
    }

    /// 新建或修改；请求开始后关闭。
    private func submit() {
        let title = model.title.trimmingCharacters(in: .whitespaces)

        if let request {
            if session.updatePullRequest(request, title: title, body: model.description, targetBranch: model.targetBranch) {
                close()
            }

            return
        }

        let projects = Dictionary(candidates.map { ($0.remote, $0.project) }, uniquingKeysWith: { first, _ in first })

        guard let source = projects[model.sourceRemote], let target = projects[model.targetRemote] else {
            return
        }

        let draft = PullRequestDraft(
            sourceProject: source,
            sourceBranch: model.sourceBranch,
            targetProject: target,
            targetBranch: model.targetBranch,
            title: title,
            body: model.description
        )

        if session.createPullRequest(draft) {
            close()
        }
    }
}
