import SpookyDomain
import SpookyMacAdapters
import SpookyServices
import SwiftUI

// MARK: - MergePullRequestDialog

/// 在托管服务上合并：GitHub 选合并方式，GitLab 显示项目的合并策略并可压缩；都可以合并后删除分支。
///
/// 选项按平台能力、项目设置与当前账号权限读取；不能合并时写出原因，主按钮不可用。
struct MergePullRequestDialog: View {
    /// 偏好：上次在 GitHub 上合并请求用的方式，下次合并时预选。
    static let methodKey = "pullRequestMergeMethod"

    /// 发起动作的窗口会话。
    let session: RepositorySession

    /// 要合并的请求。
    let request: PullRequest

    /// 关闭 sheet。
    let close: () -> Void

    /// 读到的合并选项。
    @State
    private var options: PullRequestMergeOptions?

    /// 读取选项的失败。
    @State
    private var failure = ""

    /// 选中的合并方式。
    @State
    private var method = PullRequestMergeMethod.merge

    /// GitLab 合并时压缩。
    @State
    private var squash = false

    /// 合并后删除源分支。
    @State
    private var deletesBranch = false

    /// 标题与说明写出服务与编号；读取选项时内容区是一个小的转圈，读到后是合并方式或策略、压缩与删除分支。
    ///
    /// 读到选项、没有挡住合并的原因且仓库可写时主按钮可用。
    var body: some View {
        let texts = Self.texts(for: request, in: session)

        DialogLayout(
            title: texts.title,
            message: texts.message,
            submitTitle: texts.submit,
            error: error,
            canSubmit: options != nil && options?.block == nil && session.canWrite,
            cancel: close,
            submit: submit
        ) {
            if let options {
                DialogForm {
                    rows(options)
                }
            } else if failure.isEmpty {
                DialogForm {
                    DialogFormRow(label: "") {
                        ProgressView()
                            .controlSize(.small)
                    }
                }
            }
        }
        .task { await loadOptions() }
    }
}

// MARK: - Merge

extension MergePullRequestDialog {
    /// 错误区：读取失败或不能合并的原因，以及服务器已断开；都没有时为 nil。
    private var error: String? {
        let messages = [
            failure.isEmpty ? nil : failure,
            blockMessage,
            session.canWrite ? nil : AppLocalization.text("dialog.blocked"),
        ]

        let text = messages.compactMap(\.self).joined(separator: "\n")
        return text.isEmpty ? nil : text
    }

    /// 不能合并的原因；没有时为 nil。
    private var blockMessage: String? {
        guard let block = options?.block else {
            return nil
        }

        return switch block {
        case .notOpen: AppLocalization.text("pullRequests.block.notOpen")
        case .permission: AppLocalization.text("pullRequests.block.permission")
        case .draft: AppLocalization.text("pullRequests.block.draft")
        case .conflicts: AppLocalization.text("pullRequests.block.conflicts")
        case .checking: AppLocalization.text("pullRequests.block.checking")
        case .policy(let status): AppLocalization.text("pullRequests.block.policy", status)
        }
    }

    /// 标题、说明与主按钮：标题写出账号所在的服务，说明写出请求的编号。
    ///
    /// - Parameters:
    ///   - request: 要合并的请求。
    ///   - session: 窗口会话，按选中远端的服务决定叫 Pull Request 还是 Merge Request。
    static func texts(
        for request: PullRequest,
        in session: RepositorySession
    ) -> (title: String, message: String, submit: String) {
        (
            session.pullRequestText("accept.title", AccountsSettingsView.serviceTitle(request.id.instance)),
            session.pullRequestText("accept.message", request.id.reference),
            session.pullRequestText("accept.submit")
        )
    }

    /// 预选的合并方式：仓库允许上次用的方式时选它，否则选第一种。
    ///
    /// - Parameters:
    ///   - methods: 仓库允许的方式。
    ///   - defaults: 读取偏好的域。
    static func preselectedMethod(
        in methods: [PullRequestMergeMethod],
        defaults: UserDefaults = .standard
    ) -> PullRequestMergeMethod {
        let remembered = defaults.string(forKey: methodKey).flatMap(PullRequestMergeMethod.init(rawValue:))

        guard let remembered, methods.contains(remembered) else {
            return methods.first ?? .merge
        }

        return remembered
    }

    /// 按服务给出的选项行：GitHub 是宽 180 的合并方式下拉，GitLab 是项目的合并策略与压缩；勾选框都在输入列。
    @ViewBuilder
    private func rows(_ options: PullRequestMergeOptions) -> some View {
        if let strategy = options.projectMergeMethod {
            DialogFormRow(label: AppLocalization.text("pullRequests.mergeStrategy")) {
                Text(Self.strategyTitle(strategy))
            }

            if options.allowsSquashOption {
                DialogFormOption(
                    title: AppLocalization.text("pullRequests.squash"),
                    isOn: $squash
                )
                .disabled(options.requiresSquash)
            }
        } else {
            DialogFormRow(label: AppLocalization.text("pullRequests.mergeType")) {
                Picker("", selection: $method) {
                    ForEach(options.methods, id: \.self) { method in
                        Text(Self.methodTitle(method)).tag(method)
                    }
                }
                .labelsHidden()
                .flexibleButtonSizing()
                .frame(width: 180)
            }
        }

        DialogFormOption(
            title: AppLocalization.text("pullRequests.deleteBranch"),
            isOn: $deletesBranch
        )
        .disabled(!options.canDeleteSourceBranch)
    }

    /// 读取合并选项，按默认值预选：GitHub 的方式取上次用的，压缩与删除分支按项目设置。
    private func loadOptions() async {
        guard let client = session.pullRequests.client else {
            return
        }

        do {
            let options = try await session.activities.recordHosting(
                operation: .hosting(.loadMergeOptions),
                repository: session.repository
            ) {
                try await client.mergeOptions(for: request)
            }

            let canDeleteSourceBranch: Bool =
                if options.canDeleteSourceBranch {
                    (try? await client.canDeleteSourceBranch(of: request)) ?? false
                } else {
                    false
                }

            // 转圈一行换成 1–3 行选项，对话框高度随之同步变化
            DialogAnimation.perform {
                self.options = options
                method = Self.preselectedMethod(in: options.methods)
                squash = options.squashesByDefault
                deletesBranch = Self.deleteBranchDefault(
                    projectDefault: options.deletesSourceBranchByDefault,
                    canDeleteSourceBranch: options.canDeleteSourceBranch && canDeleteSourceBranch
                )
            }
        } catch {
            failure = AppFailure(error: error, opening: false, location: nil).details
        }
    }

    /// 合并开始后关闭；GitHub 记住这次用的方式。
    private func submit() {
        guard let options else {
            return
        }

        // GitLab 按项目的合并策略合并，只决定是否压缩；GitHub 用选中的方式
        let usesStrategy = options.projectMergeMethod != nil
        let chosen: PullRequestMergeMethod = usesStrategy ? (squash ? .squash : .merge) : method

        guard session.mergePullRequest(request, method: chosen, deletesSourceBranch: deletesBranch) else {
            return
        }

        // 下次在 GitHub 上合并时预选这次用的方式
        if !usesStrategy {
            UserDefaults.standard.set(method.rawValue, forKey: Self.methodKey)
        }

        close()
    }
}

// MARK: - Merge Defaults

extension MergePullRequestDialog {
    /// 项目默认开启且源分支可删除时才预选删除分支。
    nonisolated static func deleteBranchDefault(projectDefault: Bool, canDeleteSourceBranch: Bool) -> Bool {
        projectDefault && canDeleteSourceBranch
    }
}

// MARK: - Merge Titles

extension MergePullRequestDialog {
    /// GitHub 合并方式的名称。
    fileprivate static func methodTitle(_ method: PullRequestMergeMethod) -> String {
        AppLocalization.text("pullRequests.method." + method.rawValue)
    }

    /// GitLab 项目合并策略的名称；认不出的写出原值。
    fileprivate static func strategyTitle(_ strategy: String) -> String {
        guard ["merge", "rebase_merge", "ff"].contains(strategy) else {
            return strategy
        }

        return AppLocalization.text("pullRequests.strategy." + strategy)
    }
}

// MARK: - AssociateRemoteDialog

/// 把远端手动关联到一个账号与项目：别名、克隆地址与实例不一致时使用。
///
/// 持久化保存失败时保留所选账号与输入的项目路径、不关闭对话框且不触发虚假成功刷新，修复磁盘后可直接点击重试。
struct AssociateRemoteDialog: View {
    /// 手动关联对话框的可观察表单状态，负责输入保留与失败后直接重试。
    @MainActor
    @Observable
    final class FormState {
        /// 选中的账号。
        var account: UUID? = nil

        /// 项目路径。
        var project = ""

        /// 最近一次保存关联失败的错误说明。
        var saveError: String? = nil

        /// 最近一次成功保存关联的持久化处置结果。
        private(set) var lastDisposition: PersistenceDisposition? = nil

        /// 打开对话框时冻结的原手动关联观察基准，用于提交时校验并发修改。
        var expectedBase: PullRequestAssociation? = nil

        /// 构造表单状态。
        init(
            account: UUID? = nil,
            project: String = "",
            expectedBase: PullRequestAssociation? = nil
        ) {
            self.account = account
            self.project = project
            self.expectedBase = expectedBase
        }

        /// 按当前账号列表、远端地址与已有关联预填默认值并冻结观察基准；
        /// 原关联指向的账号若已被移除，保留 `expectedBase` 但仅预选仍有效的账号（无可用账号时为 nil）。
        func prepare(
            accounts: [HostingAccount],
            remoteURL: String,
            currentAssociation: PullRequestAssociation? = nil
        ) {
            expectedBase = currentAssociation

            let existingAccount = currentAssociation.flatMap { current in
                accounts.contains { $0.id == current.account } ? current.account : nil
            }

            account = existingAccount ?? accounts.first?.id

            if let existingProject = currentAssociation?.project, !existingProject.isEmpty {
                project = existingProject
            } else {
                // 预填地址里的路径，别名写法的地址同样能取到
                let path = RemoteConfiguration.webURL(for: remoteURL)?.path(percentEncoded: false) ?? ""
                project = path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            }
        }

        /// 同步最新有效账号列表：若当前所选账号已被移除则清空选择，同时完整保留用户已填的项目路径。
        func syncAccounts(_ accounts: [HostingAccount]) {
            guard let selected = account else {
                return
            }

            if !accounts.contains(where: { $0.id == selected }) {
                account = nil
            }
        }

        /// 当前选中的账号是否仍存在于给定的有效账号列表中。
        func hasValidSelection(in accounts: [HostingAccount]) -> Bool {
            guard let account else {
                return false
            }

            return accounts.contains { $0.id == account }
        }

        /// 组合当前错误区文案：无账号或所选账号失效提示、仓库只读提示与最近一次保存失败说明。
        func errorMessage(accounts: [HostingAccount], canWrite: Bool) -> String? {
            let accountIssue: String? =
                if accounts.isEmpty || (account != nil && !hasValidSelection(in: accounts)) {
                    AppLocalization.text("pullRequests.associate.noAccounts")
                } else {
                    nil
                }

            let messages = [
                accountIssue,
                canWrite ? nil : AppLocalization.text("dialog.blocked"),
                saveError,
            ]

            let text = messages.compactMap(\.self).joined(separator: "\n")
            return text.isEmpty ? nil : text
        }

        /// 组合当前错误区文案：无账号提示、仓库只读提示与最近一次保存失败说明。
        func errorMessage(hasAccounts: Bool, canWrite: Bool) -> String? {
            let messages = [
                hasAccounts ? nil : AppLocalization.text("pullRequests.associate.noAccounts"),
                canWrite ? nil : AppLocalization.text("dialog.blocked"),
                saveError,
            ]

            let text = messages.compactMap(\.self).joined(separator: "\n")
            return text.isEmpty ? nil : text
        }

        /// 已选账号仍在有效账号列表中、项目路径含分组与仓库两段且当前可写时可提交。
        func canSubmit(accounts: [HostingAccount], canWrite: Bool) -> Bool {
            hasValidSelection(in: accounts) && project.split(separator: "/").count >= 2 && canWrite
        }

        /// 已选账号、项目路径含分组与仓库两段且当前可写时可提交（上次保存失败后仍可直接重试）。
        func canSubmit(canWrite: Bool) -> Bool {
            account != nil && project.split(separator: "/").count >= 2 && canWrite
        }

        /// 保存关联并刷新凭据作用域与请求列表；失败时保留输入、记录错误、按错因同步状态且不关闭对话框。
        @discardableResult
        func submit(
            remoteURL: String,
            accounts: [HostingAccount]? = nil,
            persistence: any PersistencePort,
            onSaved: () -> Void,
            onInvalidAccount: () -> Void = { },
            onReplayConflictCleared: () -> Void = { },
            close: () -> Void
        ) -> Bool {
            if let accounts {
                syncAccounts(accounts)
            }

            guard let account else {
                saveError = AppLocalization.text("pullRequests.associate.noAccounts")
                onInvalidAccount()
                return false
            }

            let path = project.split(separator: "/").joined(separator: "/")

            do {
                lastDisposition = try PullRequestAssociations.set(
                    PullRequestAssociation(account: account, project: path),
                    basedOn: expectedBase,
                    for: remoteURL,
                    in: persistence
                )
                saveError = nil
                close()
                onSaved()
                return true
            } catch {
                switch error {
                case PullRequestAssociationError.staleBaseline:
                    // 仅表单基准过期：绝不清空 `hostingAssociations` 待写队列，仅刷新当前远端基准供重新确认。
                    expectedBase = PullRequestAssociations.load(from: persistence)[remoteURL]

                case PullRequestAssociationError.replayConflict:
                    // 仅清理当前远端的离线重放冲突项，完整保留其他远端尚未落盘的待写项并同步待写状态。
                    (persistence as? FilePersistenceStore)?.clearPendingAssociation(forRemote: remoteURL)
                    expectedBase = PullRequestAssociations.load(from: persistence)[remoteURL]
                    onReplayConflictCleared()

                case PullRequestAssociationError.invalidAccount:
                    self.account = nil
                    onInvalidAccount()

                default:
                    break
                }

                saveError = AppFailure(error: error, opening: false, location: nil, writing: true).message
                return false
            }
        }
    }

    /// 发起动作的窗口会话。
    let session: RepositorySession

    /// 远端名。
    let remote: String

    /// 远端的获取地址，关联记在它上面。
    let url: String

    /// 关闭 sheet。
    let close: () -> Void

    /// 表单状态。
    @State
    private var form = FormState()

    /// 账号下拉与项目路径，从输入列开始，项目路径占满输入列。
    ///
    /// 还没有账号、仓库暂不可写或保存失败时，错误区写出原因。
    var body: some View {
        let activeAccounts = session.pullRequests.accounts.items

        DialogLayout(
            title: AppLocalization.text("pullRequests.associate.title"),
            message: AppLocalization.text("pullRequests.associate.message", remote),
            submitTitle: AppLocalization.text("pullRequests.associate.submit"),
            error: form.errorMessage(
                accounts: activeAccounts,
                canWrite: session.canWrite
            ),
            canSubmit: form.canSubmit(accounts: activeAccounts, canWrite: session.canWrite),
            cancel: close,
            submit: submit
        ) {
            DialogForm {
                DialogFormRow(label: AppLocalization.text("pullRequests.account")) {
                    Picker("", selection: $form.account) {
                        ForEach(activeAccounts) { account in
                            Text(account.username + " – " + account.instance.displayName).tag(Optional(account.id))
                        }
                    }
                    .labelsHidden()
                }

                DialogFormRow(label: AppLocalization.text("pullRequests.project")) {
                    TextField("", text: $form.project, prompt: Text(verbatim: "group/project"))
                }
            }
        }
        .onAppear {
            let current = PullRequestAssociations.load(from: session.engine.persistence)[url]
            form.prepare(
                accounts: activeAccounts,
                remoteURL: url,
                currentAssociation: current
            )
        }
        .onChange(of: activeAccounts) { _, latest in
            form.syncAccounts(latest)
        }
        .onChange(of: form.account) {
            form.saveError = nil
        }
        .onChange(of: form.project) {
            form.saveError = nil
        }
    }

    /// 保存关联并重新读取。
    private func submit() {
        form.submit(
            remoteURL: url,
            accounts: session.pullRequests.accounts.items,
            persistence: session.engine.persistence,
            onSaved: {
                session.engine.refreshPendingPersistenceState()
                session.engine.credentials.reloadScopes()
                session.reloadPullRequests()
            },
            onInvalidAccount: {
                session.pullRequests.accounts.reload()
                session.engine.credentials.reloadScopes()
            },
            onReplayConflictCleared: {
                session.engine.credentials.reloadScopes()
                session.engine.refreshPendingPersistenceState()
            },
            close: close
        )
    }
}
