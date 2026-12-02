import Foundation
import SpookyMacAdapters

// MARK: - Fetch

extension RepositorySession {
    /// 自动获取一个到期的远端：只在仓库空闲时开始，用户发起的写操作排进来时停下让路；不询问凭据，失败只记进 Activity。
    ///
    /// - Parameters:
    ///   - remote: 要获取的远端。
    ///   - persistence: 读取获取选项、记录获取时刻的持久化端口；省略时使用引擎端口。
    /// - Returns: 是否已开始执行。
    @discardableResult
    func autoFetch(remote: String, persistence: (any PersistencePort)? = nil) -> Bool {
        fetchWithPreferences(
            remote,
            operation: .sync(.autoFetch),
            undo: .unrecorded,
            background: true,
            persistence: persistence ?? engine.persistence
        )
    }

    /// 快速获取：远端取自参数；未指定时按获取对话框的选择获取全部远端，或 HEAD 跟踪的远端。
    ///
    /// - Parameters:
    ///   - remote: 要获取的远端。
    ///   - persistence: 读取获取选项的持久化端口；省略时使用引擎端口。
    func quickFetch(remote: String? = nil, persistence: (any PersistencePort)? = nil) {
        let store = persistence ?? engine.persistence
        let target = remote
            ?? (SyncPreferences.fetchAllRemotes(in: store) ? nil : headBranch?.upstreamRemote)

        fetchWithPreferences(
            target,
            operation: .sync(.quickFetch),
            undo: .unrecorded,
            persistence: store
        )
    }

    /// Fetch All：获取全部远端（跳过设了 skipFetchAll 的），选项与快速获取相同。
    ///
    /// - Parameter persistence: 读取获取选项的持久化端口；省略时使用引擎端口。
    func fetchAll(persistence: (any PersistencePort)? = nil) {
        fetchWithPreferences(
            nil,
            operation: .sync(.fetch),
            undo: .unrecorded,
            persistence: persistence ?? engine.persistence
        )
    }

    /// 每个远端开始获取时调用：另起一条 Activity 记录，并记下这个远端的获取时刻。
    ///
    /// - Parameter persistence: 记录获取时刻的持久化端口；省略时使用引擎端口。
    func fetchingRemote(persistence: (any PersistencePort)? = nil) -> @Sendable (String, WriteContext) -> Void {
        let repository = repository
        let store = persistence ?? engine.persistence

        // 在主线程上读改写，同一仓库先后几个远端的记录不会互相覆盖
        let record: @MainActor (String, Date) -> Void = { remote, date in
            guard let repository else {
                return
            }

            RemoteFetchTimes.record(remote, in: repository, at: date, persistence: store)
        }

        return { remote, context in
            let date = Date()
            context.send(.next(.fetch(remote)))

            Task { await record(remote, date) }
        }
    }

    /// 添加远端，成功后立即获取它；两步各记一条 Activity。
    ///
    /// 添加失败不获取；获取失败、取消或断线时远端已经添加，只报告获取的结果，不再重复添加。
    ///
    /// - Parameters:
    ///   - name: 远端名。
    ///   - url: 远端地址。
    ///   - persistence: 读取获取选项的持久化端口；省略时使用引擎端口。
    ///   - added: 添加成功后、开始获取前调用。
    /// - Returns: 添加是否已开始执行；仓库不可写时不启动，调用方据此保留表单。
    @discardableResult
    func addRemote(
        name: String,
        url: String,
        persistence: (any PersistencePort)? = nil,
        added: (() -> Void)? = nil
    ) -> Bool {
        let store = persistence ?? engine.persistence

        return performGit(
            { runner, output in
                try await RepositoryRemotes(runner: runner).add(name: name, url: url, onOutput: output.receive)
            },
            operation: .remote(.add),
            touchesWorkingCopy: false,
            undo: .addingRemote(name),
            success: { [weak self] in
                added?()
                self?.fetchAddedRemote(name, persistence: store)
            }
        )
    }
}

// MARK: - Private

extension RepositorySession {
    /// 添加远端的写操作结束后获取这个远端；期间换了仓库就不再获取。
    ///
    /// 获取由添加带起，不碰撤销记录，添加仍可撤销。
    private func fetchAddedRemote(_ name: String, persistence: any PersistencePort) {
        guard let repository, let adding = writeTask else {
            return
        }

        Task { [weak self] in
            // 添加在它的任务结束时才离开写队列
            await adding.value

            guard let self, self.repository == repository else {
                return
            }

            fetchWithPreferences(
                name,
                operation: .sync(.fetch),
                undo: .unrecorded,
                persistence: persistence
            )
        }
    }

    /// 跳过对话框的获取共用的写操作：清理与递归子模块读获取对话框保存的偏好，不带全部标签。
    ///
    /// - Parameters:
    ///   - remote: 要获取的远端；nil 表示全部远端，跳过设了 skipFetchAll 的。
    ///   - operation: 结构化操作描述符。
    ///   - undo: 与撤销记录的关系。
    ///   - background: 不由用户直接发起：仓库不空闲时不获取，不询问凭据，失败只记进 Activity。
    ///   - persistence: 读取获取选项、记录获取时刻的持久化端口。
    /// - Returns: 是否已开始执行。
    @discardableResult
    private func fetchWithPreferences(
        _ remote: String?,
        operation: OperationDescriptor,
        undo: UndoRecording,
        background: Bool = false,
        persistence: any PersistencePort
    ) -> Bool {
        let options = SyncPreferences.fetchOptions(in: persistence)
        let fetching = fetchingRemote(persistence: persistence)

        return performGit(
            { runner, output in
                // 后台获取不能弹出输入框，只用已存的凭据
                _ = try await RepositorySync(runner: runner.allowingInteraction(!background))
                    .fetch(
                        remote: remote,
                        prune: options.prune,
                        submodules: options.submodules,
                        onRemote: { fetching($0, output) },
                        onOutput: output.receive
                    )
            },
            operation: operation,
            target: .fetch(remote),
            background: background,
            touchesWorkingCopy: false,
            undo: undo,
            available: { $0.canFetch }
        )
    }
}
