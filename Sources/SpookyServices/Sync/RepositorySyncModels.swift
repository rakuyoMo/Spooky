import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositorySyncError

/// 发起同步前的仓库条件错误，不伪造 Git 输出。
public enum RepositorySyncError: Error, Sendable, Equatable {
    /// 合并、变基、拉取与同步必须从干净工作区开始；合并与拉取只看已跟踪的文件，未跟踪的文件不算。
    ///
    /// - Parameter rebase: 被挡住的是变基（包括用变基的拉取与同步），否则是合并。
    case dirtyWorkingCopy(rebase: Bool)

    /// 当前操作需要已出生且附着的本地分支。
    case requiresBranch

    /// 选择的远端已不存在。
    case missingRemote

    /// 不弹对话框的快速操作以跟踪分支为对象，分支没有跟踪分支时无法执行。
    case missingUpstream
}

// MARK: - MergeOutcome

/// 合并的结果：Git 完成了合并，或停在待解决的冲突上。
public enum MergeOutcome: Sendable, Equatable {
    /// 合并完成；不提交的合并与压缩合并停在提交之前，同样算完成。
    case merged

    /// 合并停在待解决的冲突上，由工作区里的横幅接着收尾。
    case conflicts

    /// 从 Rust FFI 合并结果枚举构造服务模型。
    package init(ffi outcome: FfiMergeOutcome) {
        switch outcome {
        case .merged:
            self = .merged

        case .conflicts:
            self = .conflicts
        }
    }
}

// MARK: - ForcePushPreview

/// 安全强推前的核对结果：会推上去与会被覆盖的提交数，以及远端分支相对改写前版本的状态。
public struct ForcePushPreview: Sendable, Equatable {
    /// 远端分支当前版本与改写历史前最后一次见到的版本的关系。
    public enum Status: Sendable, Equatable {
        /// 远端分支只落后于本地分支，推送是快进，不会覆盖任何提交。
        case fastForward

        /// 远端分支正是本地分支改写历史前的版本，可以放心覆盖。
        case matchesLastKnown

        /// 两侧是同一个版本，不需要推送。
        case sameRevision

        /// 远端分支既不是改写前的版本，也没有本地从未见过的提交，覆盖前需要核对。
        case differsFromLastKnown

        /// 远端分支有本地从未见过的提交，个数为关联值。
        case newerOnRemote(Int)

        /// 从 Rust FFI 强推状态构造服务模型。
        package init(ffi status: FfiForcePushStatus) {
            switch status {
            case .fastForward:
                self = .fastForward

            case .matchesLastKnown:
                self = .matchesLastKnown

            case .sameRevision:
                self = .sameRevision

            case .differsFromLastKnown:
                self = .differsFromLastKnown

            case .newerOnRemote(let count):
                self = .newerOnRemote(Int(count))
            }
        }
    }

    /// 本地分支的提交。
    public let source: String

    /// 远端跟踪分支的提交，也是强推租约的期望值。
    public let destination: String

    /// 推送后远端分支新增的提交数。
    public let introduced: Int

    /// 推送后远端分支上被覆盖的提交数。
    public let overwritten: Int

    /// 远端分支相对改写前版本的状态。
    public let status: Status

    /// 构造安全强推预览结果。
    package init(
        source: String,
        destination: String,
        introduced: Int,
        overwritten: Int,
        status: Status
    ) {
        self.source = source
        self.destination = destination
        self.introduced = introduced
        self.overwritten = overwritten
        self.status = status
    }

    /// 从 Rust FFI 强推预览记录构造服务模型。
    package init(ffi preview: FfiForcePushPreview) {
        self.init(
            source: preview.source,
            destination: preview.destination,
            introduced: Int(preview.introduced),
            overwritten: Int(preview.overwritten),
            status: Status(ffi: preview.status)
        )
    }
}

// MARK: - SyncOptions

/// 同步对话框的选项：拉取部分的合并方式与签名校验，推送部分的标签、子模块与钩子。
public struct SyncOptions: Sendable, Equatable {
    /// 以变基代替合并并入远端分支。
    public var rebase = false

    /// 要求取回的提交有可信签名。
    public var verifySignatures = false

    /// 推送的附带选项；其中的跳过钩子同样作用于拉取。
    public var push = PushOptions()

    /// 转换为 Rust FFI 同步选项记录。
    package var ffiValue: FfiSyncOptions {
        FfiSyncOptions(
            rebase: rebase,
            verifySignatures: verifySignatures,
            push: push.ffiValue
        )
    }

    /// 默认以合并方式同步。
    public init() { }
}

// MARK: - Domain FFI Conversions

extension MergeOptions {
    /// 转换为 Rust FFI 合并选项记录。
    package var ffiValue: FfiMergeOptions {
        FfiMergeOptions(
            squash: squash,
            alwaysCreateCommit: alwaysCreateCommit,
            commit: commit,
            verifySignatures: verifySignatures,
            skipHooks: skipHooks
        )
    }
}

extension SubmodulePushMode {
    /// 转换为 Rust FFI 子模块推送策略枚举。
    package var ffiValue: FfiSubmodulePushMode {
        switch self {
        case .onDemand:
            .onDemand

        case .check:
            .check
        }
    }
}

extension PushOptions {
    /// 转换为 Rust FFI 推送选项记录。
    package var ffiValue: FfiPushOptions {
        FfiPushOptions(
            allTags: allTags,
            submodules: submodules?.ffiValue,
            skipHooks: skipHooks
        )
    }
}

extension SyncStep {
    /// 从 Rust FFI 同步步骤枚举构造领域模型。
    package init(ffi step: FfiSyncStep) {
        switch step {
        case .fetch:
            self = .fetch

        case .pull:
            self = .pull

        case .push:
            self = .push
        }
    }
}

// MARK: - RemoteReferenceUpdate

extension RemoteReferenceUpdate {
    /// Fetch 的每一行都是一条结果，有一行不合格式就算解析失败。
    package static func parseFetch(_ data: Data) throws -> [Self] {
        do {
            return try mapFFI(syncParseFetch(data: data), context: "fetch --porcelain")
        } catch {
            throw RustErrorMapping.mapSyncError(error)
        }
    }

    /// Push 的 tab 字段与 Fetch 独立解析，不把 stderr 进度混入协议。
    package static func parsePush(_ data: Data) throws -> [Self] {
        do {
            return try mapFFI(syncParsePush(data: data), context: "push --porcelain")
        } catch {
            throw RustErrorMapping.mapSyncError(error)
        }
    }

    /// 将 Rust FFI 引用更新数组转换为领域模型列表。
    package static func mapFFI(
        _ updates: [FfiRemoteReferenceUpdate],
        context: String
    ) throws -> [Self] {
        try updates.map { item in
            guard let mapped = Self(ffi: item) else {
                throw RepositoryReadError.malformedOutput(context)
            }

            return mapped
        }
    }
}

// MARK: - SyncEventSinkAdapter

/// 将宿主回调适配为 Rust ``FfiSyncEventSink``，确保步骤确认在异步准备完成后才放行下一步 Git 命令。
final class SyncEventSinkAdapter: FfiSyncEventSink {
    /// 每个远端开始获取前的同步回调。
    private let onRemoteHandler: (@Sendable (String) -> Void)?

    /// 同步步骤切换前的异步回调。
    private let onStepHandler: (@Sendable (SyncStep) async -> Void)?

    /// Git 流式输出回调。
    private let onOutputHandler: (@Sendable (GitOutputEvent) -> Void)?

    /// 构造同步事件接收端适配器。
    init(
        onRemote: (@Sendable (String) -> Void)? = nil,
        onStep: (@Sendable (SyncStep) async -> Void)? = nil,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) {
        onRemoteHandler = onRemote
        onStepHandler = onStep
        onOutputHandler = onOutput
    }

    /// 仅在存在任意宿主回调时构造适配器。
    static func makeIfNeeded(
        onRemote: (@Sendable (String) -> Void)? = nil,
        onStep: (@Sendable (SyncStep) async -> Void)? = nil,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) -> SyncEventSinkAdapter? {
        guard onRemote != nil || onStep != nil || onOutput != nil else {
            return nil
        }

        return SyncEventSinkAdapter(onRemote: onRemote, onStep: onStep, onOutput: onOutput)
    }

    /// 在开始获取指定远端前同步通知远端名。
    func onRemote(name: String) {
        onRemoteHandler?(name)
    }

    /// 接收并转发 Git 命令的标准输出与标准错误流式分片。
    func onOutput(event: FfiSyncOutputEvent) {
        switch event {
        case .stdout(let data):
            onOutputHandler?(.standardOutput(data))

        case .stderr(let data):
            onOutputHandler?(.standardError(data))
        }
    }

    /// 通知宿主同步步骤已切换，并在异步处理彻底完成后才释放 Rust 侧等待。
    func onStep(step: FfiSyncStep, ack: FfiSyncStepAck) {
        guard let onStep = onStepHandler else {
            ack.complete()
            return
        }

        let mapped = SyncStep(ffi: step)

        Task {
            defer { ack.complete() }
            await onStep(mapped)
        }
    }
}
