import SpookyKit
import SwiftUI

// MARK: - RenameReferenceDialog

/// 重命名本地分支、远端分支或远端：一个名称框，名字为空、未变、不合法或已被占用时主按钮禁用。
struct RenameReferenceDialog: View {
    /// 要重命名的对象。
    enum Target {
        /// 本地分支或远端分支。
        case branch(RepositoryReference)

        /// 远端。
        case remote(String)
    }

    /// 发起动作的窗口会话。
    let session: RepositorySession

    /// 要重命名的对象。
    let target: Target

    /// 关闭 sheet。
    let close: () -> Void

    /// 打开对话框时的仓库；提交时仓库已切换则不执行。
    @State
    private var repository: RepositoryLocation?

    /// 新名字。
    @State
    private var name = ""

    /// 校验通过后才能提交。
    @State
    private var isValid = false

    /// 校验失败的说明。
    @State
    private var error = ""

    /// 输入时规范化引用名的开关，只作用于本地分支名。
    @AppStorage("cleanRefNames")
    private var cleanNames = true

    /// 一个 “Name:” 输入框，打开时填入原名字。
    var body: some View {
        RepositoryDialogLayout(
            session: session,
            title: AppLocalization.text(keys.title),
            message: AppLocalization.text(keys.message, originalName),
            inputColumn: inputColumn,
            submitTitle: AppLocalization.text("reference.rename"),
            error: error,
            isValid: isValid,
            cancel: close,
            submit: submit
        ) {
            RepositoryDialogRows.row(AppLocalization.text("reference.name")) {
                TextField("", text: $name)
                    .accessibilityIdentifier("reference-name")
            }
        }
        .onAppear {
            repository = session.repository
            name = originalName
        }
        .onChange(of: name) {
            name = Self.normalizedName(name, for: target, cleaning: cleanNames)
        }
        .task(id: name) { await validate() }
    }
}

// MARK: - Actions

extension RenameReferenceDialog {
    /// 标题与说明的文案键：本地分支、远端分支与远端各一组。
    private var keys: (title: String, message: String) {
        switch target {
        case .branch(let reference) where reference.isRemote:
            ("branch.renameRemote", "branch.renameRemote.message")

        case .branch:
            ("branch.rename", "branch.rename.message")

        case .remote:
            ("remote.rename", "remote.rename.message")
        }
    }

    /// 输入列的起点：分支的输入框从 146 开始，远端的从 132 开始。
    private var inputColumn: CGFloat {
        switch target {
        case .branch: 146
        case .remote: 132
        }
    }

    /// 原名字：远端分支去掉远端名前缀。
    private var originalName: String {
        switch target {
        case .branch(let reference): session.remoteParts(of: reference)?.branch ?? reference.name
        case .remote(let remote): remote
        }
    }

    /// 输入时的规范化：只有本地分支按分支规则规范化，远端分支与远端名保持原样，只经校验。
    ///
    /// - Parameters:
    ///   - input: 名称框里的文字。
    ///   - target: 要重命名的对象。
    ///   - cleaning: 设置里是否开启输入时规范化。
    static func normalizedName(_ input: String, for target: Target, cleaning: Bool) -> String {
        guard cleaning, case .branch(let reference) = target, reference.isLocal else {
            return input
        }

        return RepositoryReferences.normalizedBranchName(input)
    }

    /// 名字为空或未变时直接不可提交；其余按 Git 规则校验，并检查同名对象。
    private func validate() async {
        isValid = false

        // 输入停顿期间保留上一次的错误，新结果出来后一次替换；名字为空或未变时没有错误
        guard !name.isEmpty, name != originalName, let runner = session.runner else {
            error = ""
            return
        }

        do {
            try await Task.sleep(for: .milliseconds(150))
            let references = RepositoryReferences(runner: runner)

            switch target {
            case .branch:
                try await references.validate(name: name)

            case .remote:
                try await references.validate(remote: name)
            }

            try Task.checkCancellation()

            if let conflict = conflictMessage() {
                error = conflict
                return
            }

            error = ""
            isValid = true
        } catch {
            if !Task.isCancelled {
                self.error = RepositoryDialogRows.validationMessage(error, in: session)
            }
        }
    }

    /// 新名字已被同类对象占用时的说明。
    private func conflictMessage() -> String? {
        let snapshot = session.history.snapshot

        switch target {
        case .branch(let reference):
            if let parts = session.remoteParts(of: reference) {
                let id = "refs/remotes/" + parts.remote + "/" + name
                let taken = snapshot?.references.contains { $0.id == id } ?? false
                return taken ? AppLocalization.text("branch.remoteExists", name, parts.remote) : nil
            }

            if session.isBranchFolder(name, excluding: reference.id) {
                return AppLocalization.text("branch.groupExists")
            }

            let taken = snapshot?.references.contains { $0.id == "refs/heads/" + name } ?? false
            return taken ? AppLocalization.text("branch.exists", name) : nil

        case .remote:
            let taken = snapshot?.remotes.contains { $0.name == name } ?? false
            return taken ? AppLocalization.text("remote.exists") : nil
        }
    }

    /// 捕获表单值后开始写入；服务器已断开或仓库已切换时表单保持打开。
    private func submit() {
        let name = name
        let title = AppLocalization.text(keys.title)

        guard session.repository == repository else {
            return
        }

        let started: Bool =
            switch target {
            case .branch(let reference):
                if let parts = session.remoteParts(of: reference) {
                    session.performGit(
                        { runner, output in
                            try await RepositoryReferences(runner: runner)
                                .renameRemoteBranch(parts.branch, on: parts.remote, to: name, onOutput: output.receive)
                        },
                        title: title,
                        target: .push(parts.remote),
                        touchesWorkingCopy: false,
                        undo: .renamingRemoteBranch(parts.branch, on: parts.remote, to: name)
                    )
                } else {
                    session.performGit(
                        { runner, _ in try await RepositoryReferences(runner: runner).rename(reference.id, to: name) },
                        title: title,
                        touchesWorkingCopy: false,
                        undo: .reversible
                    )
                }

            case .remote(let remote):
                session.performGit(
                    { runner, _ in try await RepositoryRemotes(runner: runner).rename(remote, to: name) },
                    title: title,
                    touchesWorkingCopy: false,
                    undo: .renamingRemote(remote, to: name),
                    success: { [session] in
                        if session.selectedRemote == remote { session.selectedRemote = name }
                    }
                )
            }

        if started {
            close()
        }
    }
}
