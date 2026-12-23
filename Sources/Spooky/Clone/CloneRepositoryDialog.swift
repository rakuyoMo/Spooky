import SpookyMacAdapters
import SwiftUI

// MARK: - CloneRepositoryDialog

/// 克隆远端仓库：地址、克隆到的机器与目录、服务器仓库挂载方式，以及初始化子模块与 LFS 克隆两个勾选框。
///
/// 点 Clone 先在目标所在的机器上检查能否连上远端，连不上时在错误区写出原因、对话框不关；
/// 连上后对话框关闭，克隆在后台进行。
struct CloneRepositoryDialog: View {
    /// 校验克隆地址与浏览远端目录的服务。
    let hostEngine: HostEngine

    /// 关闭对话框。
    let close: () -> Void

    /// 开始克隆，并附带服务器仓库可选的本机挂载配置。
    let submit: (RepositoryClone, ServerLocalLocation?) -> Void

    /// 远端地址。
    @State
    private var url: String

    /// 目标机器与目录的选择状态。
    @State
    private var directoryChoice: HostDirectoryChoice

    /// 远端仓库挂载到这台 Mac 的选择状态。
    @State
    private var mount: AddRemoteMountChoice

    /// 克隆后初始化并检出子模块，默认勾上。
    @State
    private var submodules = true

    /// 克隆后取出 LFS 文件。
    @State
    private var lfs = false

    /// 正在进行的连接检查，取消对话框时一并取消。
    @State
    private var task: Task<Void, Never>? = nil

    /// 连接检查失败的说明与原始输出；改了地址或目标后清除。
    @State
    private var failure: AppFailure? = nil

    /// 地址、目标、挂载方式与两个勾选框；检查连接时底栏写出进度，表单与主按钮不可用。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text("clone.title"),
            message: AppLocalization.text("clone.message"),
            submitTitle: AppLocalization.text("clone.submit"),
            error: errorNotice,
            progress: task == nil ? nil : AppLocalization.text("accounts.validating"),
            helpArticle: .clone,
            canSubmit: canSubmit,
            cancel: cancel,
            submit: start
        ) {
            form
        }
        .sheet(isPresented: $directoryChoice.isBrowsing) {
            if let host = directoryChoice.directory.host {
                ServerDirectoryBrowser(
                    host: host,
                    path: directoryChoice.directory.path,
                    hosts: hostEngine
                ) { chosen in
                    directoryChoice.isBrowsing = false

                    if let chosen {
                        directoryChoice.setRemotePath(chosen)
                    }
                }
            }
        }
        .onChange(of: url) { failure = nil }
        .onChange(of: directoryChoice.directory) { failure = nil }
        .onChange(of: directoryChoice.directory.host ?? "", initial: true) {
            // 手填主机别名变更导致挂载方式重置时，一并动画收起 sshfs 挂载文件夹行
            DialogAnimation.perform {
                mount.setHost(directoryChoice.directory.host ?? "")
            }
        }
        .onDisappear {
            task?.cancel()
            directoryChoice.cancelTasks()
        }
    }

    /// 预填地址，如拖进来的 URL。
    ///
    /// - Parameters:
    ///   - url: 预填的远端地址。
    ///   - parent: 默认克隆到的目录，默认为偏好里的克隆目录。
    ///   - hosts: 菜单里列出的服务器主机别名。
    ///   - hostEngine: 校验克隆地址、读取远端主目录与浏览目录的主机服务。
    ///   - mounter: 远端挂载方式检测器。
    ///   - close: 关闭对话框。
    ///   - submit: 开始克隆，服务器目标一并传入挂载配置。
    init(
        url: String = "",
        parent: RepositoryLocation = .local(path: CloneDirectory.current),
        hosts: [String],
        hostEngine: HostEngine = HostEngine(),
        mounter: RemoteMounter = .live(transport: TransportRuntime()),
        close: @escaping () -> Void,
        submit: @escaping (RepositoryClone, ServerLocalLocation?) -> Void
    ) {
        _url = State(initialValue: url)

        _directoryChoice = State(
            initialValue: HostDirectoryChoice(
                directory: parent,
                localDefaultPath: CloneDirectory.current,
                hosts: hosts,
                hostEngine: hostEngine
            )
        )

        _mount = State(initialValue: AddRemoteMountChoice(mounter: mounter))
        self.hostEngine = hostEngine
        self.close = close
        self.submit = submit
    }
}

// MARK: - Private

extension CloneRepositoryDialog {
    /// 地址、目标机器与目录、服务器挂载选项及子模块 / LFS 选项。
    private var form: some View {
        DialogForm {
            DialogFormRow(label: AppLocalization.text("clone.url")) {
                TextField("", text: $url.animation(DialogAnimation.current))
                    .accessibilityIdentifier("clone-url")
            }

            HostDirectoryRows.rows(label: AppLocalization.text("clone.to"), choice: directoryChoice) {
                mount.setHost(directoryChoice.directory.host ?? "")
            }

            // 仅在选中服务器目标时展示挂载选项，切回本机后隐藏
            if let host = directoryChoice.directory.host {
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

            // 两个勾选框与上一行相隔 10，彼此相隔 8
            DialogFormOption(title: AppLocalization.text("clone.submodules"), isOn: $submodules)
                .padding(.top, 2)

            DialogFormOption(title: AppLocalization.text("clone.lfs"), isOn: $lfs)
        }
        .disabled(task != nil)
    }

    /// 克隆的目标：目录下以仓库名命名的新目录；地址取不出仓库名或目录不完整时为 nil。
    private var destination: RepositoryLocation? {
        CloneTarget.destination(url: url, parent: directoryChoice.directory)
    }

    /// 地址或目标的问题；地址还没填时不提示。
    private var problem: String? {
        CloneTarget.problem(url: url, parent: directoryChoice.directory)
    }

    /// 主按钮是否可用：目标有效、无校验问题、未在检查连接，且服务器 sshfs 挂载已就绪。
    private var canSubmit: Bool {
        destination != nil
            && problem == nil
            && task == nil
            && (directoryChoice.directory.host == nil || mount.isReady)
    }

    /// 错误区显示的提示：服务器使用 sshfs 时优先展示挂载文件夹问题，否则显示连接失败或目标校验问题。
    private var errorNotice: String? {
        if
            directoryChoice.directory.host != nil,
            mount.method == .sshfsMount,
            let mountProblem = mount.mountFolderProblem
        {
            return mountProblem
        }

        return CloneTarget.notice(for: failure) ?? problem
    }

    /// 取消连接检查与主目录读取并关闭对话框。
    private func cancel() {
        task?.cancel()
        directoryChoice.cancelTasks()
        close()
    }

    /// 切换挂载方式时伴随对话框高度同步动画。
    private func selectMount(_ item: AddRemoteMountChoice.Item) {
        DialogAnimation.perform {
            mount.select(item)
        }
    }

    /// 先检查能否连上远端；连上后关闭对话框并提交克隆与挂载配置。
    private func start() {
        guard let destination else {
            return
        }

        let clone = RepositoryClone(
            url: url,
            destination: destination,
            options: CloneOptions(recurseSubmodules: submodules, lfs: lfs)
        )

        failure = nil

        task = Task {
            do {
                try await hostEngine.checkClone(clone)
            } catch {
                task = nil

                // 取消检查时只恢复表单，不写错误
                if !(error is CancellationError || ((error as? GitError)?.isCancelled ?? false)) {
                    failure = AppFailure(error: error, opening: false, location: destination, writing: false)
                }

                return
            }

            task = nil

            let localLocation = directoryChoice.directory.host == nil ? nil : mount.location

            close()
            submit(clone, localLocation)
        }
    }
}

// MARK: - CloneTarget

/// 克隆对话框的目标与校验，放在视图外便于测试。
enum CloneTarget {
    /// 目录下以地址里的仓库名命名的新目录；地址认不出远端或不合法、取不出仓库名、主机别名为空或目录不是绝对路径时为 nil。
    static func destination(url: String, parent: RepositoryLocation) -> RepositoryLocation? {
        guard
            isRemoteAddress(url),
            (try? RepositoryReferences.validate(url: url)) != nil,
            let name = RepositoryClone.directoryName(for: url),
            parent.path.hasPrefix("/"),
            parent.host?.isEmpty != true
        else {
            return nil
        }

        let path = (parent.path.hasSuffix("/") ? parent.path : parent.path + "/") + name

        guard let host = parent.host else {
            return .local(path: path)
        }

        return .remote(host: host, path: path)
    }

    /// 地址或目标的问题：地址不合法、服务器目录不是绝对路径、本机目标已存在且不是空目录；
    /// 地址还没填或认不出远端时为 nil，此时 Clone 不可用、错误区不写字。
    static func problem(url: String, parent: RepositoryLocation) -> String? {
        guard isRemoteAddress(url) else {
            return nil
        }

        guard (try? RepositoryReferences.validate(url: url)) != nil, RepositoryClone.directoryName(for: url) != nil else {
            return AppLocalization.text("clone.error.invalidURL")
        }

        guard parent.path.isEmpty || parent.path.hasPrefix("/") else {
            return AppLocalization.text("hostError.absolutePath.help")
        }

        // 服务器上的目标由 B 上的 Git 检查，本机的在这里先拦下
        guard
            parent.host == nil,
            let destination = destination(url: url, parent: parent),
            let contents = try? FileManager.default.contentsOfDirectory(atPath: destination.path)
        else {
            return localFileProblem(url: url, parent: parent)
        }

        return contents.isEmpty ? nil : AppLocalization.text("clone.error.exists", destination.path)
    }

    /// 连接检查失败时错误区的文字：原因与 Git 原文，没有失败时为 nil。
    ///
    /// 刷新失败的恢复说明讲的是重新读取仓库，克隆时不适用，不写进错误区。
    static func notice(for failure: AppFailure?) -> String? {
        guard let failure else {
            return nil
        }

        let reason = failure.message
            .replacingOccurrences(of: AppLocalization.text("error.refreshHelp"), with: "")
            .trimmingCharacters(in: .whitespacesAndNewlines)

        return [reason, failure.details]
            .filter { !$0.isEmpty }
            .joined(separator: "\n\n")
    }

    /// 地址能否认作远端：带协议的地址（如 `https://`、`ssh://`、`file://`）、scp 写法的 `[用户@]主机:路径`，或绝对路径。
    ///
    /// - Parameter url: 填写的地址。
    static func isRemoteAddress(_ url: String) -> Bool {
        if url.contains("://") || url.hasPrefix("/") {
            return true
        }

        // scp 写法：第一个冒号前有主机名，且没有斜杠
        guard let colon = url.firstIndex(of: ":"), colon != url.startIndex else {
            return false
        }

        return !url[..<colon].contains("/")
    }

    /// 本机目标是已有的文件时的问题。
    private static func localFileProblem(url: String, parent: RepositoryLocation) -> String? {
        guard parent.host == nil, let destination = destination(url: url, parent: parent) else {
            return nil
        }

        return FileManager.default.fileExists(atPath: destination.path)
            ? AppLocalization.text("clone.error.exists", destination.path)
            : nil
    }
}
