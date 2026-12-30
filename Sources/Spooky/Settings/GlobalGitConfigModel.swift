import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters

// MARK: - GlobalSigningBaseline

/// 全局签名配置回写前捕获的观察基准，用于检测在途写入、并发菜单切换、往返改写或外部进程修改 `~/.gitconfig`。
struct GlobalSigningBaseline: Equatable, Sendable {
    /// 观察时刻的 `user.signingkey`。
    let signingKey: String?

    /// 观察时刻的 `gpg.format`。
    let signingFormat: SigningFormat?

    /// 观察时刻的签名写入代次，用于在途写与 `A → B → A` 往返改写判定。
    let writeGeneration: UInt64

    /// 以指定密钥、格式与写入代次构造观察基准。
    init(signingKey: String?, signingFormat: SigningFormat?, writeGeneration: UInt64 = 0) {
        self.signingKey = signingKey
        self.signingFormat = signingFormat
        self.writeGeneration = writeGeneration
    }

    /// 核对指定全局配置快照中的签名密钥与格式是否与本基准一致。
    func matches(configuration: GlobalGitConfiguration) -> Bool {
        signingKey == configuration.signingKey && signingFormat == configuration.signingFormat
    }
}

// MARK: - GlobalGitConfigModel

/// Git Config 与 Integration 页共用的全局配置状态：读出的配置、本机的签名密钥与最近一次读写失败。
///
/// 每次写入后重新读取，页面显示的总是 Git 实际生效的值。
@MainActor
@Observable
final class GlobalGitConfigModel {
    /// 读写失败的方向与底层结构化核心错误。
    struct Failure: Equatable {
        /// 失败发生的读写方向。
        enum Operation: Equatable {
            /// 读取全局配置失败。
            case read

            /// 写入全局配置失败。
            case write
        }

        /// 读取还是写入失败。
        let operation: Operation

        /// 底层结构化核心错误，由表现层本地化为标题与原始输出详情。
        let core: CoreFailure
    }

    /// 在途写入归零后待补刷的策略，区分空态、保留最新写入错误与可清空旧失败状态。
    private enum PendingIdleReload {
        /// 当前无尚未收敛的补刷需求。
        case idle

        /// 补刷最新磁盘快照并保留既有写入错误横幅。
        case preservingFailure

        /// 补刷最新磁盘快照并在提交成功后清空既有错误横幅。
        case clearingFailure
    }

    /// 最近一次读出的配置。
    private(set) var configuration = GlobalGitConfiguration()

    /// 已经读过一次；之前页面上的值都是空的。
    private(set) var isLoaded = false

    /// 本机可用的签名密钥。
    private(set) var keys: [SigningKey] = []

    /// 本机 GPG 探测结果，决定全局签名密钥菜单底部 “新建 GPG 密钥…” 项是否可用及提示文案。
    private(set) var gpgAvailability = LocalGPGAvailability.notFound

    /// 最近一次读写失败；成功读写后清空。
    private(set) var failure: Failure? = nil

    /// 执行读写的全局配置。
    private let transport: TransportRuntime

    /// 当前用户的全局 Git 配置。
    private let config: GlobalGitConfig

    /// 未配置 GPG 程序时依次查找 `gpg` 与 `gpg2` 的目录。
    @ObservationIgnored
    private let gpgSearchPaths: [String]

    /// 刷新签名密钥列表的代次计数器，用于丢弃过期异步回写。
    @ObservationIgnored
    private var keysGeneration: UInt64 = 0

    /// 探测本机 GPG 可用性的代次计数器，用于丢弃过期异步回写。
    @ObservationIgnored
    private var gpgAvailabilityGeneration: UInt64 = 0

    /// 签名相关键写入代次计数器，用于拦截并发手动改选签名配置与往返改写时的过期回写。
    @ObservationIgnored
    private var signingWriteGeneration: UInt64 = 0

    /// 全局配置写入与重载的单调修订号，每次配置写入开始、写盘结束及更新内存快照时递增，拦截迟到的过期重读。
    @ObservationIgnored
    private var configurationRevision: UInt64 = 0

    /// 当前正在执行中的全部全局配置写入计数，避免在途写入期间读旧盘覆写新值。
    @ObservationIgnored
    private var inFlightConfigWrites = 0

    /// 当前正在执行中的全局签名键写入计数，避免在途签名写期间覆盖用户选择。
    @ObservationIgnored
    private var inFlightSigningWrites = 0

    /// 当前存在尚未提交到内存的写盘或冲突重读需求，待在途写入归零后按对应策略补刷最新磁盘快照。
    @ObservationIgnored
    private var pendingIdleReload = PendingIdleReload.idle

    /// 在途写入归零后补刷最新磁盘快照的独立任务，新一轮补刷触发时取消前序过期任务并可供测试等待收尾。
    @ObservationIgnored
    private(set) var idleReloadTask: Task<Void, Never>? = nil

    /// 创建状态；测试可传入隔离的全局配置与 GPG 搜索路径。
    init(
        config: GlobalGitConfig? = nil,
        transport: TransportRuntime = TransportRuntime(),
        gpgSearchPaths: [String] = SigningKeys.searchPaths
    ) {
        self.transport = transport
        self.config = config ?? GlobalGitConfig(transport: transport)
        self.gpgSearchPaths = gpgSearchPaths
    }

    /// 捕获当前全局签名配置与写入代次快照，供新建密钥对话框或重试应用时作为观察基准。
    func captureSigningBaseline() -> GlobalSigningBaseline {
        GlobalSigningBaseline(
            signingKey: configuration.signingKey,
            signingFormat: configuration.signingFormat,
            writeGeneration: signingWriteGeneration
        )
    }

    /// 读出配置；无在途写入且修订号未前进时更新内存并清空失败，取消或过期时丢弃结果。
    func reload() async {
        await reloadLatestConfiguration(clearingFailure: true, reportReadFailure: true)
    }

    /// 列出本机的签名密钥；agent 里的密钥可能随时增减，按调用代次并忽略取消丢弃过期结果。
    func reloadKeys() async {
        keysGeneration &+= 1
        let generation = keysGeneration
        let configured = configuration.effectiveGPGProgram.map { HomePath.expanded($0) }
        let loaded = await SigningKeys.local(
            configuredProgram: configured,
            searchPaths: gpgSearchPaths,
            settings: transport.localSettings
        )

        guard !Task.isCancelled, generation == keysGeneration else {
            return
        }

        keys = loaded
    }

    /// 按当前全局生效的 OpenPGP 程序探测本机 GPG 可用性；并发切换配置或取消时丢弃过期结果。
    func reloadGPGAvailability() async {
        gpgAvailabilityGeneration &+= 1
        let generation = gpgAvailabilityGeneration
        let configured = configuration.effectiveGPGProgram.map { HomePath.expanded($0) }
        let resolved = await SigningKeys.resolveLocalGPG(
            configuredProgram: configured,
            searchPaths: gpgSearchPaths
        )

        guard !Task.isCancelled, generation == gpgAvailabilityGeneration else {
            return
        }

        gpgAvailability = resolved
    }

    /// 按当前全局生效的 OpenPGP 程序在本机 GPG 钥匙环中新建签名密钥。
    func createLocalGPGKey(_ request: CreateGPGKeyRequest) async throws -> SigningKey {
        let configured = configuration.effectiveGPGProgram.map { HomePath.expanded($0) }

        return try await SigningKeys.createLocalGPGKey(
            request,
            configuredProgram: configured,
            searchPaths: gpgSearchPaths
        )
    }

    /// 新建 GPG 密钥成功后刷新本机密钥列表，并核对观察基准、写入代次、在途写入与磁盘最新配置均无变化后再写入全局配置。
    ///
    /// - Parameters:
    ///   - key: 新建完成的 OpenPGP 签名密钥。
    ///   - expectedBaseline: 打开新建对话框或重试应用时经 `captureSigningBaseline()` 捕获的观察基准。
    /// - Returns: 写回处置结果；配置冲突在无在途写时刷新内存快照，取消不写入错误横幅。
    func selectCreatedGPGKey(
        _ key: SigningKey,
        expectedBaseline: GlobalSigningBaseline
    ) async -> CreateGPGKeyDialog.FormState.ApplyResult {
        await reloadKeys()

        guard !Task.isCancelled else {
            return .notApplied(reason: .writeFailed, canRetry: true)
        }

        guard matchesUncontestedBaseline(expectedBaseline) else {
            await reloadAfterConfigurationConflict()
            return .notApplied(reason: .configurationChanged, canRetry: true)
        }

        let revisionBeforeRead = configurationRevision
        let generationBeforeRead = signingWriteGeneration
        let liveConfiguration: GlobalGitConfiguration

        do {
            liveConfiguration = try await config.read()
        } catch {
            if
                !Self.isCancellation(error),
                canCommitReadResult(
                    revisionBeforeRead: revisionBeforeRead,
                    generationBeforeRead: generationBeforeRead
                )
            {
                failure = Failure(
                    operation: .read,
                    core: CoreFailure(error: error, opening: false, location: nil)
                )
            }

            return .notApplied(reason: .writeFailed, canRetry: true)
        }

        guard !Task.isCancelled else {
            return .notApplied(reason: .writeFailed, canRetry: true)
        }

        guard
            matchesUncontestedBaseline(expectedBaseline),
            expectedBaseline.matches(configuration: liveConfiguration)
        else {
            if
                canCommitReadResult(
                    revisionBeforeRead: revisionBeforeRead,
                    generationBeforeRead: expectedBaseline.writeGeneration
                )
            {
                commitLoadedConfiguration(liveConfiguration, clearingFailure: false)
            } else {
                await reloadAfterConfigurationConflict()
            }

            return .notApplied(reason: .configurationChanged, canRetry: true)
        }

        return await persistSelectedGPGKey(key)
    }

    /// 写入一组键后重新读取；值为 nil 时删除这个键。
    ///
    /// - Parameter entries: 键与新值。
    func write(_ entries: [(key: String, value: String?)]) async {
        await performConfigWrite(entries)
    }
}

// MARK: - Private

extension GlobalGitConfigModel {
    /// 判断待写入键列表是否涉及全局签名密钥或签名格式。
    private static func affectsSigningConfiguration(_ entries: [(key: String, value: String?)]) -> Bool {
        entries.contains { entry in
            entry.key == GlobalGitConfiguration.Key.signingKey
                || entry.key == GlobalGitConfiguration.Key.signingFormat
        }
    }

    /// 判断读写异常是否源自任务协作取消（含桥接后的取消类 `GitError`）。
    private static func isCancellation(_ error: any Error) -> Bool {
        Task.isCancelled
            || error is CancellationError
            || ((error as? GitError)?.isCancelled ?? false)
    }

    /// 更新内存配置快照并递增单调修订号，复位待补刷策略并在允许清错或兑现前序成功写待补刷时清空错误。
    private func commitLoadedConfiguration(_ latest: GlobalGitConfiguration, clearingFailure: Bool) {
        let shouldClearFailure = clearingFailure || pendingIdleReload == .clearingFailure

        configurationRevision &+= 1
        configuration = latest
        isLoaded = true
        pendingIdleReload = .idle

        if shouldClearFailure {
            failure = nil
        }
    }

    /// 核对当前无在途签名写入、写入代次未前进且内存配置与观察基准一致。
    private func matchesUncontestedBaseline(_ expectedBaseline: GlobalSigningBaseline) -> Bool {
        inFlightSigningWrites == 0
            && signingWriteGeneration == expectedBaseline.writeGeneration
            && expectedBaseline.matches(configuration: configuration)
    }

    /// 核对读盘返回时仍未取消、无在途写入且配置修订号与签名写入代次均未前进。
    private func canCommitReadResult(
        revisionBeforeRead: UInt64,
        generationBeforeRead: UInt64
    ) -> Bool {
        !Task.isCancelled
            && inFlightConfigWrites == 0
            && inFlightSigningWrites == 0
            && configurationRevision == revisionBeforeRead
            && signingWriteGeneration == generationBeforeRead
    }

    /// 受保护重读磁盘全局配置：读前与读后均核对取消、在途写入、修订号与签名代次，
    /// 避免旧快照或过期读错误覆盖较新的内存配置与错误状态。
    private func reloadLatestConfiguration(
        clearingFailure: Bool,
        reportReadFailure: Bool
    ) async {
        guard !Task.isCancelled, inFlightConfigWrites == 0, inFlightSigningWrites == 0 else {
            return
        }

        let revisionBeforeRead = configurationRevision
        let generationBeforeRead = signingWriteGeneration

        do {
            let latest = try await config.read()

            guard
                canCommitReadResult(
                    revisionBeforeRead: revisionBeforeRead,
                    generationBeforeRead: generationBeforeRead
                )
            else {
                return
            }

            commitLoadedConfiguration(latest, clearingFailure: clearingFailure)
        } catch {
            guard
                reportReadFailure,
                !Self.isCancellation(error),
                canCommitReadResult(
                    revisionBeforeRead: revisionBeforeRead,
                    generationBeforeRead: generationBeforeRead
                )
            else {
                return
            }

            failure = Failure(
                operation: .read,
                core: CoreFailure(error: error, opening: false, location: nil)
            )
        }
    }

    /// 基准冲突后的受保护刷新：若当前无待补刷则登记为保错补刷，避免在途写取消后滞留旧配置且保留既有写入错误。
    private func reloadAfterConfigurationConflict() async {
        if pendingIdleReload == .idle {
            pendingIdleReload = .preservingFailure
        }

        await reloadLatestConfiguration(clearingFailure: false, reportReadFailure: false)

        if Task.isCancelled {
            schedulePendingIdleReloadIfNeeded()
        }
    }

    /// 写入新建 GPG 密钥与 `gpg.format = openpgp`，复用统一的配置写入、在途计数与失败重读机制。
    private func persistSelectedGPGKey(_ key: SigningKey) async -> CreateGPGKeyDialog.FormState.ApplyResult {
        let applied = await performConfigWrite([
            (GlobalGitConfiguration.Key.signingKey, key.value),
            (GlobalGitConfiguration.Key.signingFormat, SigningFormat.openpgp.rawValue),
        ])

        return applied ? .applied : .notApplied(reason: .writeFailed, canRetry: true)
    }

    /// 在独立补刷任务实际执行当刻读取当前待补刷策略与在途写计数，防止派发前新插入的失败写被旧策略抹错。
    private func runPendingIdleReload() async {
        guard inFlightConfigWrites == 0, inFlightSigningWrites == 0 else {
            return
        }

        let clearingFailure: Bool

        switch pendingIdleReload {
        case .idle:
            return

        case .preservingFailure:
            clearingFailure = false

        case .clearingFailure:
            clearingFailure = true
        }

        await reloadLatestConfiguration(
            clearingFailure: clearingFailure,
            reportReadFailure: false
        )
    }

    /// 在途写入已归零且仍有待收敛的写后或冲突补刷时，经独立未取消任务触发一次受保护刷新。
    ///
    /// 此处不提前清空 `pendingIdleReload`，亦不预捕获清错策略；仅由 `runPendingIdleReload()` 在运行当刻读取，
    /// 并由 `commitLoadedConfiguration` 真正提交最新快照后复位，确保补刷期间遭遇新写入或取消仍可安全收敛。
    private func schedulePendingIdleReloadIfNeeded() {
        guard inFlightConfigWrites == 0, inFlightSigningWrites == 0, pendingIdleReload != .idle else {
            return
        }

        idleReloadTask?.cancel()

        idleReloadTask = Task { @MainActor [weak self] in
            await self?.runPendingIdleReload()
        }
    }

    /// 共享的全局配置写入辅助：统一维护全局与签名在途计数、修订号、写入代次、错误捕获及失败后安全重读。
    ///
    /// - Parameter entries: 待写入的键与值；值为 nil 时删除对应键。
    /// - Returns: 配置写入成功返回 `true`（随后受保护刷新内存快照）；写入失败或取消返回 `false`。
    @discardableResult
    private func performConfigWrite(_ entries: [(key: String, value: String?)]) async -> Bool {
        let affectsSigning = Self.affectsSigningConfiguration(entries)

        configurationRevision &+= 1

        if affectsSigning {
            signingWriteGeneration &+= 1
        }

        do {
            inFlightConfigWrites += 1

            if affectsSigning {
                inFlightSigningWrites += 1
            }

            defer {
                inFlightConfigWrites -= 1

                if affectsSigning {
                    inFlightSigningWrites -= 1
                }

                configurationRevision &+= 1
            }

            try await config.set(entries)
        } catch {
            guard !Self.isCancellation(error) else {
                schedulePendingIdleReloadIfNeeded()
                return false
            }

            failure = Failure(
                operation: .write,
                core: CoreFailure(error: error, opening: false, location: nil, writing: true)
            )
            pendingIdleReload = .preservingFailure

            if inFlightConfigWrites == 0 {
                await reloadLatestConfiguration(clearingFailure: false, reportReadFailure: false)

                if Task.isCancelled {
                    schedulePendingIdleReloadIfNeeded()
                }
            }

            return false
        }

        pendingIdleReload = .clearingFailure

        if inFlightConfigWrites == 0 {
            await reload()

            if Task.isCancelled {
                schedulePendingIdleReloadIfNeeded()
            }
        }

        return true
    }
}
