import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestFormDialog

/// 新建或修改请求：Source、Target 两行各是远端与它的远端分支，下面是标题与描述。
///
/// 远端只列出与所选账号在同一实例上的，源与目标在不同项目时就是来自 Fork 的请求。
/// 修改时 Source 一行与目标远端不可改，只改目标分支、标题与描述。
struct PullRequestFormDialog: View {
    /// 发起动作的窗口会话。
    let session: RepositorySession

    /// 要修改的请求；新建时为 nil。
    let request: PullRequest?

    /// 新建时预选的源分支。
    var preselectedBranch: String? = nil

    /// 关闭 sheet。
    let close: () -> Void

    /// 源远端。
    @State
    private var sourceRemote = ""

    /// 源分支。
    @State
    private var sourceBranch = ""

    /// 目标远端。
    @State
    private var targetRemote = ""

    /// 目标分支。
    @State
    private var targetBranch = ""

    /// 标题。
    @State
    private var title = ""

    /// 描述。
    @State
    private var description = ""

    /// 标题是否由用户直接编辑。
    @State
    private var titleWasEdited = false

    /// 描述是否由用户直接编辑。
    @State
    private var descriptionWasEdited = false

    /// 标题与描述是否来自上一次自动预填。
    @State
    private var titleWasAutoFilled = false

    /// 描述是否来自上一次自动预填。
    @State
    private var descriptionWasAutoFilled = false

    /// 标题与描述是否正在由自动预填逻辑更新。
    @State
    private var isApplyingCommitMessage = false

    /// 新建模式下源分支并入目标分支的冲突预览状态。
    @State
    private var conflictPreviewState = MergeConflictPreviewState.idle

    /// 新建模式下同一 “源 → 目标” 打开中请求的查重状态。
    @State
    private var duplicateState = DuplicatePullRequestState.idle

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
                        branchPickers(remote: $sourceRemote, branch: $sourceBranch)
                    }
                }

                DialogFormRow(label: AppLocalization.text("pullRequests.target")) {
                    branchPickers(remote: $targetRemote, branch: $targetBranch)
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
        .onChange(of: session.pullRequests.target) { prepare() }
        .onChange(of: commitComparisonKey) { clearStaleCommitMessage() }
        .task(id: commitComparisonKey) { await loadSingleCommitMessage() }
        .task(id: commitComparisonKey) { await loadConflictPreview() }
        .task(id: duplicateCheckKey) { await loadDuplicateCheck() }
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

    /// 两侧是同一个分支：新建时是同一远端的同名分支，修改时是同一项目的请求把目标分支选成了源分支。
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
        guard !target.branch.isEmpty else {
            return false
        }

        guard let request else {
            return source.remote == target.remote && source.branch == target.branch
        }

        return !request.isFromFork && target.branch == request.source.branch
    }
}

// MARK: - Commit Message

extension PullRequestFormDialog {
    /// 标题输入绑定：用户编辑后不再被异步提交信息覆盖。
    private var titleBinding: Binding<String> {
        Binding(
            get: { title },
            set: {
                title = $0

                if !isApplyingCommitMessage {
                    titleWasEdited = true
                }
            }
        )
    }

    /// 描述输入绑定：用户编辑后不再被异步提交信息覆盖。
    private var descriptionBinding: Binding<String> {
        Binding(
            get: { description },
            set: {
                description = $0

                if !isApplyingCommitMessage {
                    descriptionWasEdited = true
                }
            }
        )
    }

    /// 源分支与目标分支引用，变化时取消前一次提交信息读取与冲突预览。
    var commitComparisonKey: String {
        let references = session.history.snapshot?.references ?? []
        let sourceID = Self.remoteObjectID(remote: sourceRemote, branch: sourceBranch, in: references) ?? ""
        let targetID = Self.remoteObjectID(remote: targetRemote, branch: targetBranch, in: references) ?? ""

        return [sourceRemote, sourceBranch, sourceID, targetRemote, targetBranch, targetID]
            .joined(separator: "\u{0}")
    }

    /// 分支变化时清掉旧差集自动填入的内容。
    private func clearStaleCommitMessage() {
        guard request == nil else {
            return
        }

        if titleWasAutoFilled, !titleWasEdited {
            title = sourceBranch
            titleWasAutoFilled = false
        }

        if descriptionWasAutoFilled, !descriptionWasEdited {
            description = ""
            descriptionWasAutoFilled = false
        }
    }

    /// 按源与目标分支的实际提交差集预填唯一提交的信息。
    private func loadSingleCommitMessage() async {
        let comparisonKey = commitComparisonKey

        guard
            request == nil,
            let runner = session.runner,
            let references = session.history.snapshot?.references,
            !sourceBranch.isEmpty,
            !targetBranch.isEmpty
        else {
            return
        }

        let sourceReference = "refs/remotes/\(sourceRemote)/\(sourceBranch)"
        let targetReference = "refs/remotes/\(targetRemote)/\(targetBranch)"

        guard
            let source = references.first(where: { $0.id == sourceReference })?.objectID,
            let target = references.first(where: { $0.id == targetReference })?.objectID
        else {
            return
        }

        do {
            let page = try await RevisionComparison(runner: runner, base: target, target: source)
                .commits(limit: 2)

            guard
                let prefill = Self.commitMessagePrefill(
                    commits: page.commits,
                    preservesTitle: titleWasEdited,
                    preservesBody: descriptionWasEdited,
                    isCancelled: Task.isCancelled,
                    comparisonIsCurrent: commitComparisonKey == comparisonKey
                )
            else {
                return
            }

            isApplyingCommitMessage = true

            if let title = prefill.title {
                self.title = title
                titleWasAutoFilled = true
            }

            if let body = prefill.body {
                description = body
                descriptionWasAutoFilled = !body.isEmpty
            }

            isApplyingCommitMessage = false
        } catch {
            return
        }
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

    /// 目标项目的路径：修改时是请求所在的项目，新建时随 Target 的远端变化。
    var targetProject: String {
        if let request {
            return request.id.project
        }

        return candidates.first { $0.remote == targetRemote }?.project ?? ""
    }

    /// 两侧是同一个分支。
    var isIdentical: Bool {
        Self.isIdentical(
            source: (sourceRemote, sourceBranch),
            target: (targetRemote, targetBranch),
            editing: request
        )
    }

    /// 当前选中的源远端与源分支。
    var currentSource: (remote: String, branch: String) {
        (sourceRemote, sourceBranch)
    }

    /// 当前选中的目标远端与目标分支。
    var currentTarget: (remote: String, branch: String) {
        (targetRemote, targetBranch)
    }

    /// 当前合并冲突预览状态。
    var currentConflictPreviewState: MergeConflictPreviewState {
        conflictPreviewState
    }

    /// 当前重复请求检查状态。
    var currentDuplicateState: DuplicatePullRequestState {
        duplicateState
    }

    /// 错误区：没有可用的远端、两侧是同一个分支、已存在相同打开中请求，以及服务器已断开；都没有时为 nil。
    private var error: String? {
        let duplicateMessage = request == nil
            ? Self.duplicateErrorMessage(state: duplicateState) { key, arguments in
                AppLocalization.text(
                    (session.usesMergeRequests ? "mr." : "pr.") + key,
                    arguments: arguments
                )
            }
            : nil

        let messages = [
            candidates.isEmpty ? AppLocalization.text("pullRequests.noProjects") : nil,
            isIdentical ? AppLocalization.text("pullRequests.error.sameBranch") : nil,
            duplicateMessage,
            session.canWrite ? nil : AppLocalization.text("dialog.blocked"),
        ]

        let text = messages.compactMap(\.self).joined(separator: "\n")
        return text.isEmpty ? nil : text
    }

    /// 两侧分支都选了、标题不全是空白、两侧不是同一个分支、仓库可写，且新建时未处于查重中或存在重复请求时才能提交。
    private var canSubmit: Bool {
        let hasBranches = !targetBranch.isEmpty && (request != nil || !sourceBranch.isEmpty)

        return Self.canSubmitForm(
            hasBranches: hasBranches,
            title: title,
            isIdentical: isIdentical,
            canWrite: session.canWrite,
            duplicateState: duplicateState,
            isEditing: request != nil
        )
    }

    /// 占满输入列、高 64 的描述，带边框，回车换行；内容为空时叠上 “Optional” 的占位文字。
    private var descriptionEditor: some View {
        TextEditor(
            text: descriptionBinding
        )
        .font(.system(size: 13))
        .frame(maxWidth: .infinity, minHeight: 64, maxHeight: 64)
        .overlay(alignment: .topLeading) {
            if description.isEmpty {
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

    /// 在对话框动画里更新冲突预览状态。
    func setConflictPreviewState(_ next: MergeConflictPreviewState) {
        guard conflictPreviewState != next else {
            return
        }

        DialogAnimation.perform {
            conflictPreviewState = next
        }
    }

    /// 在对话框动画里更新查重状态。
    func setDuplicateState(_ next: DuplicatePullRequestState) {
        guard duplicateState != next else {
            return
        }

        DialogAnimation.perform {
            duplicateState = next
        }
    }

    /// 修改时的 Source 一行：远端与分支两个下拉平分输入列的宽度，各只有一项，不可改；有远端对应源项目时写 “远端 (项目)”，否则只写项目路径。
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

    /// 修改时填入请求现有的内容；新建时源分支取预选或当前分支，目标取选中远端的默认分支。
    ///
    /// 请求视图还在读取时没有候选，读完后再填一次；已经填过的不再改动。
    private func prepare() {
        let selected = session.pullRequests.remote ?? candidates.first?.remote ?? ""

        guard !selected.isEmpty, targetRemote.isEmpty else {
            return
        }

        if let request {
            targetRemote = selected
            targetBranch = request.target.branch
            title = request.title
            description = request.body
            return
        }

        let branch = preselectedBranch ?? session.status?.branch.head ?? ""
        let upstream = session.history.branches.first { $0.isLocal && $0.name == branch }?.upstreamRemote
        let remotes = candidates.map(\.remote)

        sourceRemote = upstream.flatMap { remotes.contains($0) ? $0 : nil } ?? selected
        sourceBranch = branches(of: sourceRemote).contains(branch) ? branch : ""
        targetRemote = selected

        let snapshot = session.history.snapshot
        let remote = snapshot?.remotes.first { $0.name == selected }
        let fallback = remote.flatMap { snapshot?.defaultBranch(for: $0) }
            .map { String($0.dropFirst(("refs/remotes/" + selected + "/").count)) }
        targetBranch = fallback ?? branches(of: selected).first ?? ""
        title = sourceBranch
    }

    /// 新建或修改；请求开始后关闭。
    private func submit() {
        let title = title.trimmingCharacters(in: .whitespaces)

        if let request {
            if session.updatePullRequest(request, title: title, body: description, targetBranch: targetBranch) { close() }
            return
        }

        let projects = Dictionary(candidates.map { ($0.remote, $0.project) }, uniquingKeysWith: { first, _ in first })

        guard let source = projects[sourceRemote], let target = projects[targetRemote] else {
            return
        }

        let draft = PullRequestDraft(
            sourceProject: source,
            sourceBranch: sourceBranch,
            targetProject: target,
            targetBranch: targetBranch,
            title: title,
            body: description
        )

        if session.createPullRequest(draft) { close() }
    }
}
