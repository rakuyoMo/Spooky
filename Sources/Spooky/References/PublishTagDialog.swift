import SpookyKit
import SwiftUI

// MARK: - PublishTagDialog

/// 发布标签：选一个本地标签与一个远端，在远端新建同名标签；选项区可跳过钩子。
struct PublishTagDialog: View {
    /// 发起动作的窗口会话。
    let session: RepositorySession

    /// 预选的标签短名；为 nil 时选按名称排序的最后一个标签。
    let tag: String?

    /// 预选的远端，如标签拖到的远端；为 nil 时选 HEAD 跟踪的远端。
    var preselectedRemote: String? = nil

    /// 关闭 sheet。
    let close: () -> Void

    /// 打开对话框时的仓库；提交时仓库已切换则不执行。
    @State
    private var repository: RepositoryLocation?

    /// 选中的标签短名。
    @State
    private var selectedTag = ""

    /// 选中的远端。
    @State
    private var remote = ""

    /// 跳过钩子只在本次表单生效。
    @State
    private var skipHooks = false

    /// “Local Tag:” 与 “Remote:” 两个下拉，边框相隔 2 pt。
    ///
    /// 两个下拉各收进 3 pt：只收一个时，那一行的高度会由标签文字撑住。
    var body: some View {
        RepositoryDialogLayout(
            session: session,
            title: AppLocalization.text("tag.publish"),
            message: AppLocalization.text("tag.publish.message"),
            submitTitle: AppLocalization.text("tag.publish"),
            error: error,
            helpArticle: .publishTag,
            isValid: !selectedTag.isEmpty && !remote.isEmpty,
            cancel: close,
            submit: submit
        ) {
            RepositoryDialogRows.row(AppLocalization.text("tag.local")) {
                Picker("", selection: $selectedTag) {
                    ForEach(session.tags) { Text($0.name).tag($0.name) }
                }
                .labelsHidden()
                .flexibleButtonSizing()
                .padding(.bottom, -3)
            }

            RepositoryDialogRows.row(AppLocalization.text("sync.remote")) {
                Picker("", selection: $remote) {
                    ForEach(session.orderedRemoteNames, id: \.self) { Text($0).tag($0) }
                }
                .labelsHidden()
                .flexibleButtonSizing()
                .padding(.top, -3)
            }
        } options: {
            DialogFormOption(
                title: AppLocalization.text("sync.skipHooks"),
                help: AppLocalization.text("sync.skipHooks.help"),
                spacing: 4,
                isOn: $skipHooks
            )
        }
        .onAppear(perform: prepare)
    }
}

// MARK: - Actions

extension PublishTagDialog {
    /// 没有本地标签或没有远端时说明原因。
    private var error: String {
        if session.tags.isEmpty {
            return AppLocalization.text("tag.noTags")
        }

        if session.history.snapshot?.remotes.isEmpty ?? true {
            return AppLocalization.text("sync.noRemotes")
        }

        return ""
    }

    /// 预选入口指定的标签与远端；没有指定标签时预选列表里的最后一个标签，没有指定远端时预选当前分支的上游远端，
    /// 再否则是排在最前的远端。
    private func prepare() {
        repository = session.repository
        selectedTag = tag ?? session.tags.last?.name ?? ""

        let remotes = session.orderedRemoteNames
        let head = session.history.branches.first { $0.isLocal && $0.name == session.status?.branch.head }
        let upstream = head?.upstreamRemote.flatMap { remotes.contains($0) ? $0 : nil }

        // 入口预选的远端优先，如标签拖到的远端
        remote = preselectedRemote.flatMap { remotes.contains($0) ? $0 : nil } ?? upstream ?? remotes.first ?? ""
    }

    /// 捕获表单值后开始推送；服务器已断开或仓库已切换时表单保持打开。
    private func submit() {
        let tag = selectedTag
        let remote = remote
        let skipHooks = skipHooks

        guard session.repository == repository else {
            return
        }

        let started = session.performGit(
            { runner, output in
                try await RepositoryTags(runner: runner).publish(tag, to: remote, skipHooks: skipHooks, onOutput: output.receive)
            },
            title: AppLocalization.text("tag.publish"),
            target: .push(remote),
            touchesWorkingCopy: false,
            undo: .publishingTag(tag, to: remote),
            available: { $0.canPublishTag }
        )

        if started {
            close()
        }
    }
}
