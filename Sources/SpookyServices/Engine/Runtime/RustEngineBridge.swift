import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - SecretStorePortBridge

/// 将 ``SecretStorePort`` 桥接为 Rust UniFFI 回调接口 ``FfiSecretStorePort``。
package final class SecretStorePortBridge: FfiSecretStorePort, Sendable {
    /// 被包装的跨平台凭据存储端口。
    private let secrets: any SecretStorePort

    /// 使用指定凭据存储端口构造 FFI 回调桥接。
    ///
    /// - Parameter secrets: 跨平台安全凭据存储端口实现。
    package init(secrets: any SecretStorePort) {
        self.secrets = secrets
    }

    /// 读取指定服务与账户的凭据内容。
    package func password(service: String, account: String) -> String? {
        secrets.password(service: service, account: account)
    }

    /// 读取指定服务与账户的凭据内容，严格区分凭据确认不存在与底层读取错误。
    package func readPassword(service: String, account: String) throws -> String? {
        do {
            return try secrets.readPassword(service: service, account: account)
        } catch let error as KeychainError {
            throw EngineFFI.toFfiSecretStoreError(error)
        }
    }

    /// 存入或替换凭据内容，并将 ``KeychainError`` 映射为 ``FfiSecretStoreError``。
    package func setPassword(password: String, service: String, account: String) throws {
        do {
            try secrets.setPassword(password, service: service, account: account)
        } catch let error as KeychainError {
            throw EngineFFI.toFfiSecretStoreError(error)
        }
    }

    /// 仅当目标条目不存在时写入凭据，并将 ``KeychainError`` 映射为 ``FfiSecretStoreError``。
    package func setPasswordIfAbsent(
        password: String,
        service: String,
        account: String
    ) throws -> Bool {
        do {
            return try secrets.setPasswordIfAbsent(password, service: service, account: account)
        } catch let error as KeychainError {
            throw EngineFFI.toFfiSecretStoreError(error)
        }
    }

    /// 删除指定服务与账户的凭据条目。
    package func removePassword(service: String, account: String) {
        secrets.removePassword(service: service, account: account)
    }

    /// 删除指定服务与账户的凭据条目；条目不存在时直接返回，底层失败时抛出 ``FfiSecretStoreError``。
    package func tryRemovePassword(service: String, account: String) throws {
        do {
            try secrets.tryRemovePassword(service: service, account: account)
        } catch let error as KeychainError {
            throw EngineFFI.toFfiSecretStoreError(error)
        }
    }

    /// 仅当目标条目当前值等于 `expectedPassword` 时删除，并将 ``KeychainError`` 映射为 ``FfiSecretStoreError``。
    package func removePasswordIfMatching(
        expectedPassword: String,
        service: String,
        account: String
    ) throws -> Bool {
        do {
            return try secrets.removePasswordIfMatching(
                expectedPassword,
                service: service,
                account: account
            )
        } catch let error as KeychainError {
            throw EngineFFI.toFfiSecretStoreError(error)
        }
    }

    /// 列举指定服务名下的全部账户名；底层失败时抛出 ``FfiSecretStoreError``。
    package func listAccounts(service: String) throws -> [String] {
        do {
            return try secrets.listAccounts(service: service)
        } catch let error as KeychainError {
            throw EngineFFI.toFfiSecretStoreError(error)
        }
    }

    /// 将源服务名下的全部条目迁移到目标服务名下。
    package func moveItems(sourceService: String, destinationService: String) {
        secrets.moveItems(fromService: sourceService, toService: destinationService)
    }

    /// 使指定服务与账户在进程内的缓存失效。
    package func invalidateCachedPassword(service: String, account: String) {
        secrets.invalidateCachedPassword(service: service, account: account)
    }
}

// MARK: - EngineEventSinkBridge

/// 将 Rust ``FfiEngineEventSink`` 回调安全转发到 `@MainActor` 分发器。
package final class EngineEventSinkBridge: FfiEngineEventSink, Sendable {
    /// 在主线程接收增量领域事件的回调。
    private let handler: @MainActor @Sendable (CoreEngineDeltaEvent) -> Void

    /// 创建事件接收端桥接。
    ///
    /// - Parameter handler: 在 `@MainActor` 上处理引擎增量事件的闭包。
    package init(handler: @escaping @MainActor @Sendable (CoreEngineDeltaEvent) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 引擎发出的事件；主线程回调同步执行，后台线程回调切回主线程。
    package func onEvent(event: FfiEngineEvent) {
        let mapped = EngineFFI.fromFFI(event)

        if Thread.isMainThread {
            MainActor.assumeIsolated {
                handler(mapped)
            }
        } else {
            Task { @MainActor [handler] in
                handler(mapped)
            }
        }
    }
}

// MARK: - WorktreeReaderBridge

/// 将异步工作树读取闭包桥接为 Rust ``FfiWorktreeReader``，支持按请求编号取消。
package final class WorktreeReaderBridge: FfiWorktreeReader, Sendable {
    /// 异步读取指定仓库工作树的闭包。
    private let reader: @Sendable (RepositoryLocation, Bool) async throws -> [Worktree]

    /// 进行中的工作树读取任务表，按 `requestID` 索引以便取消。
    private let tasks = Mutex<[UInt64: Task<Void, Never>]>([:])

    /// 构造工作树读取器桥接。
    ///
    /// - Parameter reader: 异步读取工作树列表的闭包。
    package init(reader: @escaping @Sendable (RepositoryLocation, Bool) async throws -> [Worktree]) {
        self.reader = reader
    }

    // swiftformat:disable acronyms

    /// 启动一次异步工作树读取并通过响应器回传结果。
    package func listWorktrees(
        requestId requestID: UInt64,
        location: FfiEngineRepositoryLocation,
        allowsInteraction: Bool,
        responder: FfiWorktreeReadResponder
    ) {
        let mappedLocation = EngineFFI.fromFFI(location)

        tasks.withLock { table in
            table[requestID] = Task { [self] in
                await execute(
                    requestID: requestID,
                    location: mappedLocation,
                    allowsInteraction: allowsInteraction,
                    responder: responder
                )
            }
        }
    }

    /// 取消对应请求编号关联的工作树读取任务。
    package func cancel(requestId requestID: UInt64) {
        tasks.withLock { $0.removeValue(forKey: requestID) }?.cancel()
    }

    // swiftformat:enable acronyms

    /// 执行读取并回传结果或错误。
    private func execute(
        requestID: UInt64,
        location: RepositoryLocation,
        allowsInteraction: Bool,
        responder: FfiWorktreeReadResponder
    ) async {
        defer {
            tasks.withLock { _ = $0.removeValue(forKey: requestID) }
        }

        guard !Task.isCancelled else {
            responder.fail(message: "cancelled")
            return
        }

        do {
            let items = try await reader(location, allowsInteraction)

            if Task.isCancelled {
                responder.fail(message: "cancelled")
            } else {
                responder.succeed(worktrees: items.map(EngineFFI.toFFI))
            }
        } catch {
            responder.fail(message: error.localizedDescription)
        }
    }
}

// MARK: - WorktreeFinishListenerBridge

/// 将工作树读取收尾闭包桥接为 ``FfiWorktreeFinishListener``。
package final class WorktreeFinishListenerBridge: FfiWorktreeFinishListener, Sendable {
    /// 收尾回调闭包。
    private let listener: @Sendable (RepositoryLocation) -> Void

    /// 构造工作树读取收尾监听桥接。
    ///
    /// - Parameter listener: 接收仓库位置的收尾闭包。
    package init(listener: @escaping @Sendable (RepositoryLocation) -> Void) {
        self.listener = listener
    }

    /// 将工作树读取结束事件转发给宿主回调。
    package func onFinish(location: FfiEngineRepositoryLocation) {
        listener(EngineFFI.fromFFI(location))
    }
}

// MARK: - CopyNameFormatterBridge

/// 将本地化副本命名格式化闭包桥接为 ``FfiCopyNameFormatter``。
package final class CopyNameFormatterBridge: FfiCopyNameFormatter, Sendable {
    /// 命名格式化闭包。
    private let formatter: @Sendable (String) -> String

    /// 构造主题副本命名格式化桥接。
    ///
    /// - Parameter formatter: 根据源主题名生成副本名称的闭包。
    package init(formatter: @escaping @Sendable (String) -> String) {
        self.formatter = formatter
    }

    /// 返回源主题名对应的副本名。
    package func formatCopyName(name: String) -> String {
        formatter(name)
    }
}

// MARK: - OAuthRenewerBridge

/// 将异步 OAuth 续期闭包桥接为 Rust ``FfiOAuthRenewer``。
package final class OAuthRenewerBridge: FfiOAuthRenewer, Sendable {
    /// 异步执行刷新令牌换取新令牌的闭包。
    private let renewer: @Sendable (HostingInstance, String) async throws -> OAuthToken

    /// 进行中的续期任务表，按 `requestID` 索引。
    private let tasks = Mutex<[UInt64: Task<Void, Never>]>([:])

    /// 构造 OAuth 续期器桥接。
    ///
    /// - Parameter renewer: 异步换取新令牌的闭包。
    package init(renewer: @escaping @Sendable (HostingInstance, String) async throws -> OAuthToken) {
        self.renewer = renewer
    }

    // swiftformat:disable acronyms

    /// 启动异步续期任务并通过响应器回传令牌或错误。
    package func renew(
        requestId requestID: UInt64,
        instance: FfiHostingInstance,
        refreshToken: String,
        responder: FfiOAuthRenewResponder
    ) {
        let mappedInstance = EngineFFI.fromFFI(instance)

        tasks.withLock { table in
            table[requestID] = Task { [self] in
                await execute(
                    requestID: requestID,
                    instance: mappedInstance,
                    refreshToken: refreshToken,
                    responder: responder
                )
            }
        }
    }

    /// 取消对应请求编号关联的续期任务。
    package func cancel(requestId requestID: UInt64) {
        tasks.withLock { $0.removeValue(forKey: requestID) }?.cancel()
    }

    // swiftformat:enable acronyms

    /// 执行续期并映射返回结果或错误。
    private func execute(
        requestID: UInt64,
        instance: HostingInstance,
        refreshToken: String,
        responder: FfiOAuthRenewResponder
    ) async {
        defer {
            tasks.withLock { _ = $0.removeValue(forKey: requestID) }
        }

        guard !Task.isCancelled else {
            responder.fail(error: .Cancelled)
            return
        }

        do {
            let token = try await renewer(instance, refreshToken)

            if Task.isCancelled {
                responder.fail(error: .Cancelled)
            } else {
                responder.succeed(token: EngineFFI.toFFI(token))
            }
        } catch {
            responder.fail(error: EngineFFI.toFfiHostingError(error))
        }
    }
}

// MARK: - EngineClockBridge

/// 将可控时钟闭包桥接为 Rust ``FfiEngineClock``。
package final class EngineClockBridge: FfiEngineClock, Sendable {
    /// 返回当前时刻的闭包。
    private let clock: @Sendable () -> Date

    /// 构造引擎时钟桥接。
    ///
    /// - Parameter clock: 返回当前时刻的闭包。
    package init(clock: @escaping @Sendable () -> Date) {
        self.clock = clock
    }

    /// 返回当前 Unix 秒时间戳。
    package func nowEpochSecs() -> Double {
        clock().timeIntervalSince1970
    }
}
