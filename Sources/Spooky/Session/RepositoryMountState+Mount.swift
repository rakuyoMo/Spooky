import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - LocalLocationFailure

/// Spooky 挂载仓库目录失败的结构化原因，由表现层渲染到本机位置一行、Show in Finder 的提示与对话框错误区。
struct LocalLocationFailure: Error, Equatable, Sendable {
    /// 结构化原因枚举。
    let reasonKind: LocalLocationFailureReason

    /// 原始输出，如 NetFS 返回的状态码；没有时为 nil。
    let output: String?

    /// 由挂载的失败换成结构化原因：SMB 写系统对状态的说明与状态码；sshfs 保留退出状态与标准错误。
    ///
    /// - Parameter failure: 挂载的失败。
    init(_ failure: RemoteMountFailure) {
        switch failure {
        case .smb(let status):
            reasonKind = .smb(status: status, description: RemoteMountFailure.description(ofSMBStatus: status))
            output = String(status)

        case .sshfs(let status, let standardError):
            reasonKind = .sshfs(status: status, standardError: standardError)
            output = nil

        case .launch(let description):
            reasonKind = .launch(description)
            output = nil
        }
    }

    /// 直接给出结构化原因。
    ///
    /// - Parameters:
    ///   - reasonKind: 结构化原因。
    ///   - output: 原始输出。
    init(reasonKind: LocalLocationFailureReason, output: String? = nil) {
        self.reasonKind = reasonKind
        self.output = output
    }

    /// 直接给出原始文本原因（供测试或底层原样文本构造）。
    ///
    /// - Parameters:
    ///   - reason: 原因说明。
    ///   - output: 原始输出。
    init(reason: String, output: String? = nil) {
        reasonKind = .raw(reason)
        self.output = output
    }
}

// MARK: - Mount

extension RepositoryMountState {
    /// 挂载仓库目录并核对：SMB 挂上后在卷里找到仓库并记下所在的共享；sshfs 挂上后经标记文件核对选定的文件夹。
    ///
    /// 只做挂载与核对，不改这次运行里的本机位置，也不记偏好；SMB 找到的位置记进查找结果。任何结果都不卸载。
    ///
    /// - Parameters:
    ///   - location: 要挂载的本机位置，只有 SMB 与 sshfs 挂载有意义；SMB 带共享时挂它，没有时从共享列表选。
    ///   - host: 主机别名。
    ///   - runner: 仓库的执行器，核对用的标记文件经它写进 B 的 Git 目录。
    ///   - interactive: 用户发起时为 true，允许系统的登录框、共享列表与口令询问。
    /// - Returns: 挂上并核对通过时是要记下的本机位置（SMB 带上所在的共享），否则是失败的原因。
    func mount(
        _ location: ServerLocalLocation,
        host: String,
        runner: GitRunner,
        interactive: Bool
    ) async -> Result<ServerLocalLocation, LocalLocationFailure> {
        guard let path = repository?.path else {
            return .failure(LocalLocationFailure(reasonKind: .notInShare))
        }

        switch location {
        case .smbMount(let share):
            return await mountSMB(path, share: share, host: host, runner: runner, interactive: interactive)

        case .sshfsMount(let folder):
            return await mountSSHFS(path, at: folder, host: host, runner: runner, interactive: interactive)

        case .automatic, .chosenFolder:
            return .success(location)
        }
    }

    /// 按现在的本机位置挂载仓库目录，期间是 “正在挂载”；成功后记下新的本机位置，失败时记下原因。已在挂载时等那一次的结果。
    ///
    /// SMB 有记下的共享时直接挂它；Mount Again 与 Show in Finder 是用户发起的，后台挂载不是。
    ///
    /// - Parameters:
    ///   - host: 主机别名。
    ///   - runner: 仓库的执行器。
    ///   - interactive: 用户发起时为 true，允许询问。
    func mountRepository(host: String, runner: GitRunner, interactive: Bool) async {
        if let mountTask {
            await mountTask.value
            return
        }

        guard let ticket = core.beginMount() else {
            return
        }

        syncScalarStateFromCore()

        let task = Task { [weak self] in
            guard let self else { return }

            await performMountTask(
                ticket: ticket,
                host: host,
                runner: runner,
                interactive: interactive
            )
        }

        mountTask = task
        await task.value

        if mountTask == task {
            mountTask = nil
            syncScalarStateFromCore()
        }
    }

    /// 记下用户设置或挂载成功的本机位置：写进偏好，并改换这次运行里的本机位置。
    ///
    /// sshfs 挂载只在挂上并核对过之后记下，指定文件夹只在核对过之后记下：文件夹此刻就能用，不等后台的查看。
    ///
    /// - Parameter location: 要记下的本机位置。
    func save(_ location: ServerLocalLocation) {
        let probe = core.save(location, persistence: persistence)

        if location.folder != nil {
            if let path = core.repository?.path {
                clearLookup(for: path)
            }

            startObserving()
        }

        syncScalarStateFromCore()

        if let probe {
            executeFolderProbe(probe)
        }
    }

    /// 经标记文件核对本机文件夹就是 B 上的仓库目录：在仓库的 Git 目录里临时放一个随机命名的文件，经文件夹看得到才算，随后删掉。
    ///
    /// - Parameters:
    ///   - folder: 本机文件夹。
    ///   - runner: 仓库的执行器。
    /// - Returns: 没通过时是说明选的文件夹不是这个仓库的原因；通过时为 nil。
    func verify(_ folder: URL, runner: GitRunner) async -> LocalLocationFailure? {
        guard let repository else {
            return nil
        }

        let mount = RemoteMount(remotePath: repository.path, localURL: folder)

        if await RemoteMountLocator.verify(repository.path, through: mount, runner: runner) {
            return nil
        }

        return LocalLocationFailure(
            reasonKind: .folderRejected(
                abbreviatedPath: HomePath.abbreviated(folder.path),
                repositoryDisplayPath: repository.displayPath
            )
        )
    }

    /// 打开仓库、连上 B 之后在后台挂载一次：先查找或查看是否已经挂着，没有时检测可用条件，可用才挂载；不询问，失败只记下原因。
    ///
    /// 仓库开着时卷被推出，不再自动挂载。
    ///
    /// - Parameters:
    ///   - host: 主机别名。
    ///   - runner: 仓库的执行器。
    func mountInBackground(host: String, runner: GitRunner) {
        guard let plan = core.takeBackgroundMountPlan() else {
            return
        }

        Task {
            if case .smbMount = plan.location {
                await waitForSearch(of: plan.repository.path)
            }

            let sshfsIsVolumeRoot: Bool =
                if case .sshfsMount(let folder) = plan.location {
                    await Self.isVolumeRoot(folder)
                } else {
                    false
                }

            let supportedMethods = await mounter.methods(host)

            guard
                core.evaluateBackgroundMountEligibility(
                    supportedMethods: Array(supportedMethods),
                    sshfsFolderIsVolumeRoot: sshfsIsVolumeRoot
                )
            else {
                return
            }

            await mountRepository(host: host, runner: runner.allowingInteraction(false), interactive: false)
        }
    }
}

// MARK: - Private

extension RepositoryMountState {
    /// 执行一次受票据保护的挂载尝试并结算到状态机与本地镜像字段。
    private func performMountTask(
        ticket: HeadlessMountTicket,
        host: String,
        runner: GitRunner,
        interactive: Bool
    ) async {
        let result = await mount(ticket.location, host: host, runner: runner, interactive: interactive)

        let headlessResult: HeadlessMountResult =
            switch result {
            case .success(let mounted):
                .success(mounted)

            case .failure(let failure):
                .failure(
                    HeadlessLocalLocationFailureRecord(
                        reasonKind: failure.reasonKind,
                        output: failure.output
                    )
                )
            }

        let outcome = core.finishMount(
            ticket: ticket,
            result: headlessResult,
            persistence: persistence
        )

        if case .saved(let savedLocation, let probe) = outcome {
            if savedLocation.folder != nil {
                if let path = repository?.path {
                    clearLookup(for: path)
                }

                startObserving()
            }

            if let probe {
                executeFolderProbe(probe)
            }
        }

        syncScalarStateFromCore()
    }

    /// 挂载 SMB 共享，再按自动查找的办法在挂着的卷里找这个仓库；找不到时算失败，卷保持挂载。
    private func mountSMB(
        _ path: String,
        share: URL?,
        host: String,
        runner: GitRunner,
        interactive: Bool
    ) async -> Result<ServerLocalLocation, LocalLocationFailure> {
        if case .failure(let failure) = await mounter.mountSMB(host, share, interactive) {
            return .failure(LocalLocationFailure(failure))
        }

        guard let found = await makeLocator(host).locate(path, runner: runner) else {
            return .failure(LocalLocationFailure(reasonKind: .notInShare))
        }

        if repository?.path == path {
            record(found)
        }

        let remount = await Task.detached { RemoteMountLocator.remountURL(of: found.localURL) }.value

        return .success(.smbMount(share: remount ?? share))
    }

    /// 用 sshfs 挂到选定的文件夹，再经标记文件核对它就是 B 上的这个仓库。
    private func mountSSHFS(
        _ path: String,
        at folder: URL,
        host: String,
        runner: GitRunner,
        interactive: Bool
    ) async -> Result<ServerLocalLocation, LocalLocationFailure> {
        var handler: RemoteCallbackHandler? = nil

        // 用户发起时经 askpass 询问私钥口令
        if interactive {
            handler = callbackHandler
        }

        if case .failure(let failure) = await mounter.mountSSHFS(host, path, folder, handler) {
            return .failure(LocalLocationFailure(failure))
        }

        if let failure = await verify(folder, runner: runner) {
            return .failure(failure)
        }

        return .success(.sshfsMount(folder: folder))
    }
}
