import SpookyKit
import SwiftUI

// MARK: - DeleteReferencesDialog

/// 删除本地分支、远端分支、标签或远端前的确认；本地分支可选同时删除跟踪的远端分支与强制删除，标签可选同时从远端删除。
struct DeleteReferencesDialog: View {
    /// 要删除的对象。
    enum Target {
        /// 本地分支。
        case branches([RepositoryReference])

        /// 远端分支。
        case remoteBranches([RepositoryReference])

        /// 本地标签的短名。
        case tags([String])

        /// 远端名。
        case remotes([String])
    }

    /// 发起动作的窗口会话。
    let session: RepositorySession

    /// 要删除的对象。
    let target: Target

    /// 关闭 sheet。
    let close: () -> Void

    /// 打开对话框时的仓库；提交时仓库已切换则不执行。
    @State
    private var repository: RepositoryLocation?

    /// 同时删除跟踪的远端分支，只用于一个跟踪远端分支的本地分支。
    @State
    private var deletesUpstream = false

    /// 强制删除未完全合并的分支。
    @State
    private var force = false

    /// 同时从远端删除标签。
    @State
    private var deletesRemoteTags = false

    /// 从哪个远端删除标签。
    @State
    private var remote = ""

    /// 确认说明与按对象出现的勾选项；勾选项紧贴头部，下方留 20。
    var body: some View {
        RepositoryDialogLayout(
            session: session,
            title: AppLocalization.text(keys.title),
            message: message,
            formInsets: (0, 20),
            submitTitle: AppLocalization.text(keys.submit),
            error: "",
            isValid: true,
            cancel: close,
            submit: submit
        ) {
            options
        }
        .onAppear {
            repository = session.repository
            remote = session.history.snapshot?.remotes.first?.name ?? ""
        }
    }
}

// MARK: - Layout

extension DeleteReferencesDialog {
    /// 本地分支的两个勾选项，或标签的远端选项；其余对象没有内容区。
    ///
    /// 本地分支的强制删除在上、不带说明，删除跟踪的远端分支在下，说明写出要删的远端分支。
    @ViewBuilder
    private var options: some View {
        switch target {
        case .branches:
            DialogFormOption(title: AppLocalization.text("branch.forceDelete"), isOn: $force)

            if let upstream = trackedUpstream {
                DialogFormOption(
                    title: AppLocalization.text("branch.deleteUpstream"),
                    help: AppLocalization.text("branch.deleteUpstream.help", upstream),
                    isOn: $deletesUpstream
                )
            }

        case .tags:
            if let remotes = session.history.snapshot?.remotes, !remotes.isEmpty {
                DialogFormOption(
                    title: AppLocalization.text("tag.deleteRemote"),
                    help: AppLocalization.text("tag.deleteRemote.help"),
                    isOn: $deletesRemoteTags
                )

                RepositoryDialogRows.row(AppLocalization.text("sync.remote")) {
                    Picker("", selection: $remote) {
                        ForEach(remotes) { Text($0.name).tag($0.name) }
                    }
                    .labelsHidden()
                    .flexibleButtonSizing()
                    .frame(maxWidth: 350, alignment: .leading)
                    .disabled(!deletesRemoteTags)
                }
            }

        case .remoteBranches, .remotes:
            EmptyView()
        }
    }

    /// 标题与主按钮的文案键：单个与多个各一组；本地分支与标签的主按钮与标题相同，远端分支的主按钮与本地分支的相同。
    private var keys: (title: String, submit: String) {
        switch target {
        case .branches(let items):
            items.count == 1 ? ("branch.delete", "branch.delete") : ("branch.deleteMultiple", "branch.deleteMultiple")

        case .remoteBranches(let items):
            items.count == 1
                ? ("branch.deleteRemote", "branch.delete")
                : ("branch.deleteRemoteMultiple", "branch.deleteMultiple")

        case .tags(let items):
            items.count == 1 ? ("tag.delete", "tag.delete") : ("tag.deleteMultiple", "tag.deleteMultiple")

        case .remotes(let items):
            items.count == 1
                ? ("remote.delete", "remote.delete.submit")
                : ("remote.deleteMultiple", "remote.deleteMultiple.submit")
        }
    }

    /// 单个对象写出名字；多个本地分支写成 “所选分支”，其余多个对象写出个数。
    private var message: String {
        switch target {
        case .branches(let items):
            items.count == 1
                ? AppLocalization.text("branch.delete.message", items[0].name)
                : AppLocalization.text("branch.deleteMultiple.message")

        case .remoteBranches(let items):
            items.count == 1
                ? AppLocalization.text("branch.deleteRemote.message", items[0].name)
                : AppLocalization.text("branch.deleteRemoteMultiple.message", items.count)

        case .tags(let items):
            items.count == 1
                ? AppLocalization.text("tag.delete.message", items[0])
                : AppLocalization.text("tag.deleteMultiple.message", items.count)

        case .remotes(let items):
            items.count == 1
                ? AppLocalization.text("remote.delete.message", items[0])
                : AppLocalization.text("remote.deleteMultiple.message", items.count)
        }
    }

    /// 只删一个本地分支、且它跟踪的远端分支仍然存在时，那个远端分支的名字。
    private var trackedUpstream: String? {
        guard
            case .branches(let items) = target,
            items.count == 1,
            let remote = items[0].upstreamRemote,
            remote != ".",
            let branch = items[0].upstreamBranch?.dropFirst("refs/heads/".count),
            let upstream = items[0].upstream,
            session.history.branches.contains(where: { $0.id == upstream })
        else {
            return nil
        }

        return remote + "/" + branch
    }
}

// MARK: - Actions

extension DeleteReferencesDialog {
    /// 捕获选项后开始删除；服务器已断开或仓库已切换时表单保持打开。
    private func submit() {
        guard session.repository == repository, start() else {
            return
        }

        close()
    }

    /// 按对象开始删除，返回是否已开始执行。
    private func start() -> Bool {
        let title = AppLocalization.text(keys.title)

        switch target {
        case .branches(let items):
            return session.deleteBranches(
                items.map(\.id),
                force: force,
                deletingUpstream: deletesUpstream && trackedUpstream != nil
            )

        case .remoteBranches(let items):
            // 按所属远端分组，每个远端一次推送
            let groups = Dictionary(grouping: items.compactMap(session.remoteParts(of:)), by: \.remote)
                .mapValues { $0.map { "refs/heads/" + $0.branch } }

            return session.performGit(
                { runner, output in
                    for (remote, branches) in groups.sorted(by: { $0.key < $1.key }) {
                        try await RepositoryReferences(runner: runner)
                            .deleteRemoteBranches(branches, on: remote, onOutput: output.receive)
                    }
                },
                title: title,
                target: .push(groups.count == 1 ? groups.keys.first : nil),
                touchesWorkingCopy: false,
                available: { $0.canDeleteRemoteBranches(items) }
            )

        case .tags(let names):
            let remote = deletesRemoteTags && !remote.isEmpty ? remote : nil

            return session.performGit(
                { runner, output in
                    let tags = RepositoryTags(runner: runner)
                    try await tags.delete(names)

                    if let remote {
                        try await tags.deleteRemote(names, on: remote, onOutput: output.receive)
                    }
                },
                title: title,
                target: remote.map { .push($0) },
                touchesWorkingCopy: false,
                undo: remote == nil ? .reversible : .irreversible
            )

        case .remotes(let names):
            let order = session.history.snapshot?.remotes.map(\.name) ?? []

            return session.performGit(
                { runner, _ in
                    for name in names {
                        try await RepositoryRemotes(runner: runner).remove(name)
                    }
                },
                title: AppLocalization.text(keys.submit),
                touchesWorkingCopy: false,
                undo: .removingRemotes(names),
                success: { [session] in
                    guard let selected = session.selectedRemote, names.contains(selected) else {
                        return
                    }

                    // 删掉了选中的远端：选中同一分组里的下一个远端，没有时选上一个，一个都不剩时回到历史
                    if let neighbor = Self.neighbor(of: selected, removing: names, in: order) {
                        session.selectedRemote = neighbor
                    } else {
                        session.activeView = .history
                        session.onActiveViewChange?()
                    }
                }
            )
        }
    }
}

// MARK: - Helpers

extension DeleteReferencesDialog {
    /// 删掉一组远端后接替选中的远端：侧边栏顺序里选中项之后第一个没被删的，没有时取之前最近的一个。
    ///
    /// - Parameters:
    ///   - selected: 被删掉的选中远端。
    ///   - removed: 这次删掉的远端。
    ///   - order: 删除前侧边栏里远端的顺序。
    static func neighbor(of selected: String, removing removed: [String], in order: [String]) -> String? {
        guard let index = order.firstIndex(of: selected) else {
            return nil
        }

        let remaining = { (name: String) in !removed.contains(name) }

        return order[(index + 1)...].first(where: remaining)
            ?? order[..<index].last(where: remaining)
    }
}
