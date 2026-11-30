import AppKit
import SpookyKit
import SwiftUI

// MARK: - AddRemoteRepositoryView

/// 添加服务器仓库的体检表单；失败时保留输入，错误区写出修复方向与原始输出。
///
/// 主机别名从 `~/.ssh/config` 中选择，也支持手动输入或打开 SSH Hosts 设置管理；
/// 路径可以手填，也可以浏览 B 上的目录；路径不存在或还不是 Git 工作区时换成备选底栏，可以在那里新建仓库再打开。
/// 可以选挂载到本机的方式，仓库打开后记下并挂载。
struct AddRemoteRepositoryView: View {
    /// 验证成功后由窗口协调器保存记录并打开仓库；选了挂载方式时带上要记下并挂载的本机位置。
    let opened: (RepositoryLocation, ServerLocalLocation?) -> Void

    /// 关闭表单而不添加记录。
    let cancelled: () -> Void

    /// SSH 主机别名的候选列表与当前选择。
    @State
    private var hostChoice: AddRemoteHostChoice

    /// B 上工作区的绝对路径。
    @State
    private var path = ""

    /// 正在执行的体检任务，取消表单时一并取消。
    @State
    private var task: Task<Void, Never>?

    /// 体检失败的本地化说明和原始诊断。
    @State
    private var failure: AppFailure?

    /// 体检失败的原因：路径不存在或不是工作区时可以在那里新建仓库。
    @State
    private var failedKind: RemoteConnectionError.Kind?

    /// 正在浏览服务器上的目录。
    @State
    private var isBrowsing = false

    /// 第一次连接时要提醒的 GIT_ 变量；为 nil 时没有提醒。
    @State
    private var environmentWarning: EnvironmentWarning?

    /// 体检通过、等环境变量提醒关掉后再打开的仓库。
    @State
    private var checkedRepository: RepositoryLocation?

    /// 挂载到本机的选择。
    @State
    private var mount = AddRemoteMountChoice()

    /// 对话框骨架：主机别名、路径与挂载到本机几行；体检中底栏左侧写出进度，主按钮与表单不可用，取消照常可用。
    ///
    /// 选 sshfs 时没选能用的文件夹，主按钮不可用。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text("remote.form.title"),
            message: AppLocalization.text("remote.form.help"),
            submitTitle: AppLocalization.text("action.open"),
            alternate: createAlternate,
            error: errorNotice,
            progress: task == nil ? nil : AppLocalization.text("remote.checking"),
            canSubmit: !host.isEmpty
                && path.hasPrefix("/")
                && task == nil
                && mount.isReady,
            cancel: cancel,
            submit: submit
        ) {
            form
        }
        .onDisappear { task?.cancel() }
        .onChange(of: host, initial: true) {
            mount.setHost(host)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            reloadHosts()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) { _ in
            reloadHosts()
        }
        .sheet(isPresented: $isBrowsing) {
            ServerDirectoryBrowser(host: host, path: path) { chosen in
                isBrowsing = false

                if let chosen {
                    path = chosen
                }
            }
        }
        .sheet(item: $environmentWarning, onDismiss: openCheckedRepository) { warning in
            ServerEnvironmentNotice(host: warning.host, variables: warning.variables) {
                environmentWarning = nil
            }
        }
    }

    /// 创建添加服务器仓库表单。
    ///
    /// - Parameters:
    ///   - sshConfigURL: 读取 SSH 主机别名的配置文件位置；测试传入临时文件。
    ///   - opened: 体检通过后打开仓库的回调。
    ///   - cancelled: 取消表单的回调。
    init(
        sshConfigURL: URL = SSHConfigFile.userFile,
        opened: @escaping (RepositoryLocation, ServerLocalLocation?) -> Void,
        cancelled: @escaping () -> Void
    ) {
        self.opened = opened
        self.cancelled = cancelled
        _hostChoice = State(initialValue: AddRemoteHostChoice(url: sshConfigURL))
    }

    /// 错误区的文字：体检失败的修复方向，空一行后是原始输出；没有失败时为 nil。
    static func notice(for failure: AppFailure?) -> String? {
        failure.map { $0.message + "\n\n" + $0.details }
    }

    /// 体检失败后能否在那个路径新建仓库：路径不存在或还不是 Git 工作区时可以。
    static func canCreateRepository(after kind: RemoteConnectionError.Kind?) -> Bool {
        kind == .pathUnavailable || kind == .notWorkingTree
    }
}

// MARK: - Private

extension AddRemoteRepositoryView {
    /// 当前选中或手动输入的主机别名。
    private var host: String {
        hostChoice.host
    }

    /// 弹出菜单的绑定：选 “管理 SSH 主机…” 打开设置页并保持原选择，其余同步到选择状态并带动表单高度变化。
    private var hostSelection: Binding<String> {
        Binding(
            get: { hostChoice.selectedTag },
            set: { tag in
                guard tag != AddRemoteHostChoice.manageTag else {
                    SettingsWindowController.show(.sshHosts)
                    return
                }

                DialogAnimation.perform {
                    hostChoice.select(tag)
                }
            }
        )
    }

    /// 主机别名、路径与挂载到本机几行；选 “其他…” 时下方展开手动输入框，路径可以浏览 B 上的目录，
    /// 选 sshfs 时多出挂载到的文件夹一行。体检进行中禁用。
    private var form: some View {
        DialogForm {
            hostRows

            DialogFormRow(label: AppLocalization.text("remote.path")) {
                HStack(spacing: 8) {
                    TextField("", text: $path)
                        .accessibilityIdentifier("remote-path")

                    Button(AppLocalization.text("clone.browse")) { isBrowsing = true }
                        .disabled(host.isEmpty)
                }
            }

            DialogFormRow(label: AppLocalization.text("remote.mount")) {
                AddRemoteMountPopUp(
                    items: mount.items,
                    selected: .method(mount.method),
                    open: mount.detect,
                    select: selectMount
                )
                .fixedSize()
                .disabled(host.isEmpty)
            }

            if mount.method == .sshfsMount {
                LocalLocationDialog.folderRow("localLocation.mountAt", folder: mount.mountFolder) {
                    LocalLocationDialog.chooseDirectory(from: mount.mountFolder, canCreate: true) {
                        mount.selectMountFolder($0)
                    }
                }
            }
        }
        .disabled(task != nil)
    }

    /// 主机别名选择行，以及选 “其他…” 时在输入列下方展开的手动输入框。
    @ViewBuilder
    private var hostRows: some View {
        DialogFormRow(label: AppLocalization.text("remote.host")) {
            Picker("", selection: hostSelection) {
                ForEach(hostChoice.aliases, id: \.self) { alias in
                    Text(alias).tag(alias)
                }

                if !hostChoice.aliases.isEmpty {
                    Divider()
                }

                Text(AppLocalization.text("remote.host.other")).tag(AddRemoteHostChoice.otherTag)

                Divider()

                Text(AppLocalization.text("sshHosts.manage")).tag(AddRemoteHostChoice.manageTag)
            }
            .labelsHidden()
            .accessibilityIdentifier("remote-host-picker")
        }

        if hostChoice.usesCustomHost {
            DialogFormField {
                TextField("", text: $hostChoice.host, prompt: Text(AppLocalization.text("remote.host.placeholder")))
                    .accessibilityIdentifier("remote-host")
            }
        }
    }

    /// 错误区的文字：选 sshfs 时挂载到的文件夹不空的说明在先，其次是体检失败的说明。
    private var errorNotice: String? {
        if mount.method == .sshfsMount, let problem = mount.mountFolderProblem {
            return problem
        }

        return Self.notice(for: failure)
    }

    /// 路径不存在或还不是工作区时的备选按钮：在那里新建仓库；其余时候为 nil。
    private var createAlternate: (title: String, action: () -> Void)? {
        guard Self.canCreateRepository(after: failedKind) else {
            return nil
        }

        return (title: AppLocalization.text("bookmarks.noRepository.create"), action: createRepository)
    }

    /// 表单未在体检时重新读取 SSH 配置，同步最新的主机别名列表。
    private func reloadHosts() {
        guard task == nil else {
            return
        }

        DialogAnimation.perform {
            _ = hostChoice.reload()
        }
    }

    /// 取消体检并关闭表单。
    private func cancel() {
        task?.cancel()
        cancelled()
    }

    /// 体检通过才加入最近记录；取消和失败会关闭本次连接。
    private func submit() {
        failure = nil
        failedKind = nil
        let location = RepositoryLocation.remote(host: host, path: path)

        // 服务器位置创建的执行器总带有 SSH 连接。
        guard let remote = GitRunner(location: location).remote else { return }

        task = Task {
            await remote.setCallbackHandler { request in
                await RemoteCallbackPresenter.shared.respond(to: request)
            }

            do {
                let repository = try await remote.open()
                let variables = await remote.environment?.gitVariables ?? []
                try Task.checkCancellation()
                task = nil

                // 第一次连接时先提醒 B 的非交互环境里会改变 Git 行为的变量，关掉提醒后再打开
                guard variables.isEmpty else {
                    checkedRepository = repository.location
                    environmentWarning = EnvironmentWarning(host: host, variables: variables)
                    return
                }

                opened(repository.location, mount.location)
            } catch {
                await remote.close()
                guard !Task.isCancelled else { return }
                failure = AppFailure(error: error, opening: true, location: location)
                failedKind = (error as? RemoteConnectionError)?.kind
                task = nil
            }
        }
    }

    /// 环境变量提醒关掉后打开体检通过的仓库。
    private func openCheckedRepository() {
        guard let checkedRepository else {
            return
        }

        self.checkedRepository = nil
        opened(checkedRepository, mount.location)
    }

    /// 换挂载方式时挂载到的文件夹一行随对话框高度一起动画。
    private func selectMount(_ item: AddRemoteMountChoice.Item) {
        DialogAnimation.perform {
            mount.select(item)
        }
    }

    /// 在 B 上的这个路径执行 `git init`，目录不存在时一并建出，成功后照常体检并打开。
    private func createRepository() {
        let location = RepositoryLocation.remote(host: host, path: path)
        failure = nil
        failedKind = nil

        task = Task {
            _ = await RemoteConnection.presentingHost(host)

            do {
                try await RepositoryCreation.initialize(location)
                try Task.checkCancellation()
                task = nil
                submit()
            } catch {
                guard !Task.isCancelled else { return }
                failure = AppFailure(error: error, opening: false, location: location, writing: true)
                task = nil
            }
        }
    }
}

// MARK: - EnvironmentWarning

/// 环境变量提醒的内容：B 的非交互环境里设置的 GIT_ 变量。
private struct EnvironmentWarning: Identifiable {
    /// 每次提醒的独立标识。
    let id = UUID()

    /// 主机别名。
    let host: String

    /// 设置了的 GIT_ 变量名。
    let variables: [String]
}

// MARK: - ServerEnvironmentNotice

/// 服务器的非交互环境设置了 GIT_ 变量时的提醒：它们会改变 Spooky 在服务器上执行的每条 Git 命令查找仓库与读取配置的方式。
///
/// 提示版的对话框骨架，底栏只有 Close，↩ 与 ⎋ 都关掉它。
struct ServerEnvironmentNotice: View {
    /// 主机别名。
    let host: String

    /// 设置了的 GIT_ 变量名。
    let variables: [String]

    /// 关掉提醒。
    let close: () -> Void

    /// 标题与说明，说明写出主机与变量名。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text("remote.environment.title"),
            message: AppLocalization.text(
                "remote.environment.message",
                host,
                variables.formatted(.list(type: .and))
            ),
            submitTitle: AppLocalization.text("action.close"),
            cancel: nil,
            submit: close
        )
    }
}
