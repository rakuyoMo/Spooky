import AppKit
import SpookyDomain
import SpookyMacAdapters
import SpookyServices
import SwiftUI

// MARK: - PullRequestListView

/// 请求列表：40 pt 头部的远端下拉、读取转圈、状态筛选与新建按钮，下面是请求或对应不上账号的说明。
///
/// 远端不属于支持的服务时，列表顶部是说明原因的警告条与手动关联的按钮，列表留空；没有账号时说明要登录哪个服务并可打开 Accounts 页。
struct PullRequestListView: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 头部、分隔线与内容。
    var body: some View {
        VStack(spacing: 0) {
            header

            Divider()

            content
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

// MARK: - Layout

extension PullRequestListView {
    /// 列表的状态。
    private var state: RepositoryPullRequestState { session.pullRequests }

    /// 远端下拉、转圈、状态筛选与新建按钮。
    private var header: some View {
        HStack(spacing: 8) {
            Text(AppLocalization.text("sync.remote"))
                .foregroundStyle(.secondary)

            Picker("", selection: Binding(get: { state.remote ?? "" }, set: { selectRemote($0) })) {
                ForEach(state.remotes) { remote in
                    Text(remote.name).tag(remote.name)
                }
            }
            .labelsHidden()
            .pickerStyle(.menu)
            .buttonStyle(.borderless)
            .fixedSize()
            .disabled(state.remotes.isEmpty)
            .accessibilityLabel(AppLocalization.text("sync.remote"))

            if state.isLoading {
                ProgressView()
                    .controlSize(.small)
            }

            Spacer(minLength: 0)

            filterMenu

            Button {
                session.requestPullRequest(.create(sourceBranch: nil))
            } label: {
                Image(systemName: "plus")
                    .frame(width: 16, height: 16)
            }
            .buttonStyle(.borderless)
            .disabled(state.client == nil)
            .help(session.pullRequestText("create.menu"))
            .accessibilityLabel(session.pullRequestText("create.menu"))
        }
        .font(.system(size: 13))
        .padding(.horizontal, 12)
        .frame(height: 40)
    }

    /// 状态筛选下拉：只列打开着的，或者连关闭与已合并的；只列打开着的时图标填色。
    private var filterMenu: some View {
        Menu {
            Toggle(
                AppLocalization.text("pullRequests.filter.open"),
                isOn: Binding(get: { !state.includesClosed }, set: { _ in select(includesClosed: false) })
            )

            Toggle(
                AppLocalization.text("pullRequests.filter.all"),
                isOn: Binding(get: { state.includesClosed }, set: { _ in select(includesClosed: true) })
            )
        } label: {
            Image(
                systemName: state.includesClosed
                    ? "line.3.horizontal.decrease.circle"
                    : "line.3.horizontal.decrease.circle.fill"
            )
        }
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        .disabled(state.client == nil)
        .accessibilityLabel(session.pullRequestText("stateFilter"))
        .help(session.pullRequestText("stateFilter"))
    }

    /// 列表或对应不上时的说明。
    @ViewBuilder
    private var content: some View {
        if state.isLoaded, state.remotes.isEmpty {
            EmptyStateView(
                title: AppLocalization.text("pullRequests.noRemotes.title"),
                message: AppLocalization.text("pullRequests.noRemotes.message"),
                symbol: AppSymbol.pullRequest
            )
        } else if let target = state.target {
            switch target {
            case .resolved(let account, _):
                resolvedContent(account)

            case .noAccount(let instance):
                notice(
                    title: AppLocalization.text("pullRequests.noAccount.title", AccountsSettingsView.serviceTitle(instance)),
                    message: session.pullRequestText("noAccount.message", state.remote ?? "", instance.displayName),
                    action: AppLocalization.text("pullRequests.openAccounts")
                ) { SettingsWindowController.show(.accounts) }

            case .chooseAccount(let accounts, _):
                PullRequestAccountChoice(session: session, accounts: accounts)

            case .unsupported:
                unsupportedBar
                    .frame(maxHeight: .infinity, alignment: .top)
            }
        }
    }

    /// 远端不受支持时列表顶部的警告条：说明原因的文字在窄列表里折行，右侧的关联按钮完整显示。
    private var unsupportedBar: some View {
        HStack(spacing: 8) {
            Text(AppLocalization.text("pullRequests.unsupported.message", state.remote ?? ""))
                .font(.system(size: 12))
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)

            Button(AppLocalization.text("pullRequests.associate"), action: associate)
                .controlSize(.small)
                .fixedSize()
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(AppPalette.color("general_warning_bg_color"))
    }

    /// 请求列表；滚到最后一行时读取下一页。双击请求打开修改对话框，回车不打开；右键菜单只作用于所点的请求。
    private var list: some View {
        List(selection: Binding(get: { state.selectedID }, set: { select($0) })) {
            ForEach(state.items) { request in
                PullRequestRow(
                    request: request,
                    checkState: state.checks.states[request.id],
                    conflictStatus: state.effectiveConflictStatus(for: request)
                )
                .tag(request.id)
                .onDoubleClick { edit(request) }
                .contextMenu { menu(for: request) }
                .onAppear {
                    if request.id == state.items.last?.id {
                        state.loadMore()
                    }
                }
            }
        }
        .listStyle(.inset)
        .alternatingRowBackgrounds(.disabled)
    }

    /// 对应到账号后的内容：令牌缺失、读取失败、空列表或请求列表。
    @ViewBuilder
    private func resolvedContent(_ account: HostingAccount) -> some View {
        if state.client == nil {
            notice(
                title: AppLocalization.text("pullRequests.missingToken.title"),
                message: AppLocalization.text("pullRequests.missingToken.message", account.username),
                action: AppLocalization.text("accounts.reauthenticate")
            ) { SettingsWindowController.show(.accounts) }
        } else if let failure = state.failure {
            // 读取失败时说明原因，已经读到的列表留在下面
            VStack(spacing: 0) {
                failureNotice(failure)

                if !state.items.isEmpty {
                    Divider()
                    list
                }
            }
            .frame(maxHeight: .infinity, alignment: .top)
        } else if state.isLoaded, state.items.isEmpty {
            EmptyStateView(
                title: session.pullRequestText("empty.title"),
                message: session.pullRequestText(state.includesClosed ? "emptyAll.message" : "empty.message"),
                symbol: AppSymbol.pullRequest
            )
        } else {
            list
        }
    }

    /// 读取失败的说明；令牌被拒绝或权限不足时提供重新认证的入口。
    private func failureNotice(_ failure: CoreFailure) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            FailureDetailsView(failure: failure)

            switch state.failureError {
            case .unauthorized, .forbidden:
                Button(AppLocalization.text("accounts.reauthenticate")) { SettingsWindowController.show(.accounts) }

            default:
                EmptyView()
            }
        }
        .padding(20)
    }

    /// 标题、说明与一个按钮的空状态。
    private func notice(title: String, message: String, action: String, perform: @escaping () -> Void) -> some View {
        EmptyStateView(title: title, message: message, symbol: AppSymbol.pullRequest) {
            EmptyStateButton(action, action: perform)
        }
    }
}

// MARK: - Actions

extension PullRequestListView {
    /// 换一个远端。
    private func selectRemote(_ name: String) {
        session.selectPullRequestRemote(name)
    }

    /// 换一种状态筛选。
    private func select(includesClosed: Bool) {
        session.selectPullRequests(includesClosed: includesClosed)
    }

    /// 选中一个请求。
    private func select(_ id: PullRequestID?) {
        session.selectPullRequest(id)
    }

    /// 手动关联选中的远端。
    private func associate() {
        guard let remote = state.remote, let url = state.remoteURL else { return }
        session.requestPullRequest(.associate(remote: remote, url: url))
    }

    /// 一个请求的右键菜单：修改请求、检出、在浏览器中打开与复制链接，各项按对应规则启用。
    @ViewBuilder
    private func menu(for request: PullRequest) -> some View {
        let hasWebURL = PullRequestWebActions.validURL(for: request) != nil

        Button(session.pullRequestText("edit.menu", request.id.reference)) {
            session.requestPullRequest(.edit(request))
        }
        .disabled(!session.canEditPullRequest(request))

        Button(session.pullRequestText("checkout.menu", request.id.reference)) {
            session.requestPullRequest(.checkout(request))
        }
        .disabled(!session.canCheckOutPullRequest(request))

        Divider()

        Button(AppLocalization.text("pullRequests.openInBrowser")) {
            PullRequestWebActions.openInBrowser(request)
        }
        .disabled(!hasWebURL)

        Button(AppLocalization.text("pullRequests.copyURL")) {
            PullRequestWebActions.copyURL(request)
        }
        .disabled(!hasWebURL)
    }

    /// 双击请求：能修改时打开修改对话框，否则提示音。
    private func edit(_ request: PullRequest) {
        guard session.canEditPullRequest(request) else {
            NSSound.beep()
            return
        }

        session.requestPullRequest(.edit(request))
    }
}

// MARK: - PullRequestRow

/// 列表的一行：状态图标、标题与 CI/CD 状态的图标，编号与作者，源分支到目标分支，最后是标签。
private struct PullRequestRow: View {
    /// 显示的请求。
    let request: PullRequest

    /// CI/CD 的整体状态；没有检查或流水线、还没读到时为 nil。
    let checkState: PullRequestCheckState?

    /// 当前有效的合并冲突状态。
    let conflictStatus: PullRequestConflictStatus

    /// Settings → General 选的日期格式。
    @AppStorage(CommitDateFormat.key)
    private var dateFormat = CommitDateFormat.absolute

    /// 三行文字；有标签时下面再排一行，一行放不下的标签不显示。
    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            titleLine

            Text(request.id.reference + " · " + request.author.username + " · " + dateFormat.string(from: request.updatedAt))
                .font(.system(size: 11))
                .foregroundStyle(.secondary)

            Text(PullRequestText.branches(of: request))
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)

            if !request.labels.isEmpty {
                PullRequestLabelFlow(lineLimit: 1) {
                    ForEach(request.labels, id: \.name) {
                        PullRequestLabelChip(label: $0)
                    }
                }
                .clipped()
            }
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
    }

    /// 状态图标与标题，图标对着标题的第一行；读到 CI/CD 状态时图标靠右。
    private var titleLine: some View {
        HStack(spacing: 6) {
            HStack(alignment: .top, spacing: 6) {
                PullRequestStateIcon(request: request)

                Text(request.title)
                    .font(.system(size: 13, weight: .semibold))
                    .lineLimit(2)
            }

            if conflictStatus == .conflicts || checkState != nil {
                Spacer(minLength: 0)

                HStack(spacing: 4) {
                    PullRequestConflictIcon(status: conflictStatus)

                    if let checkState {
                        PullRequestCheckIcon(state: checkState)
                            .font(.system(size: 12))
                    }
                }
            }
        }
    }
}

// MARK: - PullRequestAccountChoice

/// 同一实例上有多个账号时选一个，选定后记在这个远端地址上；保存失败时呈现错误说明且保留当前选择。
struct PullRequestAccountChoice: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 候选账号。
    let accounts: [HostingAccount]

    /// 选中的账号。
    @State
    private var selection: UUID?

    /// 保存关联失败时的错误说明。
    @State
    private var saveError: String?

    /// 视图出现时冻结的该远端原关联观察基准，防止并发改写被静默覆盖。
    @State
    private var expectedBase: PullRequestAssociation?

    /// 说明的空状态，按钮行的位置上是账号下拉与下方的确认按钮；列表栏窄，两者上下排。
    var body: some View {
        EmptyStateView(
            title: AppLocalization.text("pullRequests.chooseAccount.title"),
            message: AppLocalization.text("pullRequests.chooseAccount.message", session.pullRequests.remote ?? ""),
            symbol: "person.2"
        ) {
            VStack(spacing: 8) {
                Picker(AppLocalization.text("pullRequests.account"), selection: $selection) {
                    ForEach(accounts) { account in
                        Text(account.username).tag(Optional(account.id))
                    }
                }

                EmptyStateButton(AppLocalization.text("pullRequests.chooseAccount.submit")) {
                    saveSelection()
                }
                .disabled(!isSelectionValid)

                if let saveError {
                    Text(saveError)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .onAppear {
            selection = accounts.first?.id

            if let url = session.pullRequests.remoteURL {
                expectedBase = PullRequestAssociations.load(from: session.engine.persistence)[url]
            }
        }
        .onChange(of: accounts) { _, latest in
            if let current = selection, !latest.contains(where: { $0.id == current }) {
                selection = nil
            }
        }
        .onChange(of: selection) { saveError = nil }
    }

    /// 当前选中的账号是否仍存在于有效账号列表中。
    private var isSelectionValid: Bool {
        guard let selection else {
            return false
        }

        return accounts.contains { $0.id == selection }
    }

    /// 保存选中的账号关联并刷新请求列表；持久化异常或账号已移除时展示错误并刷新状态供重新选择。
    private func saveSelection() {
        var state = SelectionSaveState(
            selection: selection,
            expectedBase: expectedBase,
            saveError: saveError
        )
        let handlers = SelectionSaveHandlers(
            reloadAccounts: {
                session.pullRequests.accounts.reload()
                session.engine.credentials.reloadScopes()
            },
            refreshPendingState: {
                session.engine.refreshPendingPersistenceState()
            },
            reloadCredentials: {
                session.engine.credentials.reloadScopes()
            },
            reloadPullRequests: {
                session.reloadPullRequests()
            }
        )

        Self.performSaveSelection(
            state: &state,
            remoteURL: session.pullRequests.remoteURL,
            accounts: accounts,
            persistence: session.engine.persistence,
            handlers: handlers
        )

        selection = state.selection
        expectedBase = state.expectedBase
        saveError = state.saveError
    }
}

extension PullRequestAccountChoice {
    /// 账号选择器保存操作读写的可变界面状态。
    struct SelectionSaveState {
        /// 当前选中的账号标识。
        var selection: UUID? = nil

        /// 当前远端冻结的原关联观察基准。
        var expectedBase: PullRequestAssociation? = nil

        /// 最近一次保存失败的错误说明。
        var saveError: String? = nil
    }

    /// 账号选择器保存及错误恢复所需的外部刷新回调集合。
    struct SelectionSaveHandlers {
        /// 账号失效时重新加载账号列表与凭据作用域。
        var reloadAccounts: () -> Void

        /// 刷新待持久化状态横幅。
        var refreshPendingState: () -> Void

        /// 重新加载 Git 凭据作用域。
        var reloadCredentials: () -> Void

        /// 保存成功后刷新 Pull Request 列表。
        var reloadPullRequests: () -> Void
    }

    /// 执行账号选择的保存与错误恢复编排（供视图与单元测试共用，避免无谓建窗）。
    @discardableResult
    static func performSaveSelection(
        state: inout SelectionSaveState,
        remoteURL: String?,
        accounts: [HostingAccount],
        persistence: any PersistencePort,
        handlers: SelectionSaveHandlers
    ) -> Bool {
        guard
            let selected = state.selection,
            accounts.contains(where: { $0.id == selected }),
            let url = remoteURL
        else {
            state.selection = nil
            state.saveError = AppLocalization.text("pullRequests.associate.noAccounts")
            handlers.reloadAccounts()
            return false
        }

        do {
            _ = try PullRequestAssociations.set(
                PullRequestAssociation(account: selected),
                basedOn: state.expectedBase,
                for: url,
                in: persistence
            )
            state.saveError = nil
            handlers.refreshPendingState()
            handlers.reloadCredentials()
            handlers.reloadPullRequests()
            return true
        } catch {
            switch error {
            case PullRequestAssociationError.staleBaseline:
                // 仅表单基准过期：不清空其他远端的待写关联，仅刷新当前远端基准。
                state.expectedBase = PullRequestAssociations.load(from: persistence)[url]
                handlers.reloadCredentials()

            case PullRequestAssociationError.replayConflict:
                // 仅清理当前远端的离线重放冲突项，完整保留其他远端尚未落盘的待写项并同步凭据与待写状态。
                (persistence as? FilePersistenceStore)?.clearPendingAssociation(forRemote: url)
                state.expectedBase = PullRequestAssociations.load(from: persistence)[url]
                handlers.reloadCredentials()
                handlers.refreshPendingState()

            case PullRequestAssociationError.invalidAccount:
                state.selection = nil
                handlers.reloadAccounts()

            default:
                break
            }

            state.saveError = AppFailure(error: error, opening: false, location: nil, writing: true).message
            return false
        }
    }
}

// MARK: - PullRequestText

/// 请求的几处共用写法。
enum PullRequestText {
    /// 源分支到目标分支；来自 Fork 时源分支前写出项目路径。
    static func branches(of request: PullRequest) -> String {
        source(of: request) + " → " + request.target.branch
    }

    /// 源分支；来自 Fork 时写成 `项目:分支`。
    static func source(of request: PullRequest) -> String {
        request.isFromFork ? (request.source.project ?? "?") + ":" + request.source.branch : request.source.branch
    }
}
