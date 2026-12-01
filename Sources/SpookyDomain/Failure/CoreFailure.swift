import Foundation

// MARK: - FailureKind

/// 错误界面统一展示的类别：连接断开、Git 退出失败、输出解析失败、用户取消和版本不支持彼此区分。
public enum FailureKind: String, CaseIterable, Codable, Sendable, Hashable {
    /// SSH 主连接不可用或中断，以及连接体检中的指纹、认证和部署失败。
    case connection

    /// Git 以调用方未接受的状态退出。
    case git

    /// Git 输出不符合约定格式，或超过读取上限。
    case output

    /// 用户主动取消。
    case cancelled

    /// 本机或服务器的 Git 低于最低版本。
    case version

    /// 仓库位置、工作区状态或所选内容不满足操作条件。
    case repository

    /// 进程启动、管道、文件访问或外部程序失败。
    case environment
}

// MARK: - BlockedOperation

/// 被本地改动挡住的操作类别，供界面生成对应的失败标题。
public enum BlockedOperation: String, Codable, Equatable, Sendable, Hashable {
    /// 合并与以合并方式拉取、同步。
    case merge

    /// 变基与以变基方式拉取、同步。
    case rebase

    /// 检出分支或版本。
    case checkout

    /// 其余 Git 命令。
    case other
}

// MARK: - FailureNoteDescriptor

/// 附在写操作失败说明前方的结构化补充信息（如同步停在了哪一步、哪些步骤已完成）。
public enum FailureNoteDescriptor: Codable, Equatable, Sendable, Hashable {
    /// 同步停在第一步，前面尚未完成任何步骤。
    case syncStoppedFirst(SyncStep)

    /// 同步停在后续步骤，附已完成的步骤列表。
    case syncStopped(SyncStep, completed: [SyncStep])
}

// MARK: - CoreFailureClassification

/// 单个错误向 ``CoreFailure`` 提供的结构化分类结果，不含任何已翻译文案。
public struct CoreFailureClassification: Sendable {
    /// 错误类别。
    public let kind: FailureKind

    /// 结构化错误原因。
    public let reason: FailureReason

    /// 关联的 Git 命令原始输出；不涉及 Git 命令时为 nil。
    public let output: GitCommandResult?

    /// 补充的原始诊断信息（非本地化文本）；没有时为 nil。
    public let diagnostic: String?

    /// 是否来自服务器连接层错误。
    public let isRemoteFailure: Bool

    /// 构造结构化分类结果。
    public init(
        kind: FailureKind,
        reason: FailureReason,
        output: GitCommandResult? = nil,
        diagnostic: String? = nil,
        isRemoteFailure: Bool = false
    ) {
        self.kind = kind
        self.reason = reason
        self.output = output
        self.diagnostic = diagnostic
        self.isRemoteFailure = isRemoteFailure
    }
}

// MARK: - CoreFailureConvertible

/// 由适配层或模块自有错误实现的协议：将自身映射为与语言无关的 ``CoreFailureClassification``。
public protocol CoreFailureConvertible: Error {
    /// 生成结构化分类信息。
    ///
    /// - Parameters:
    ///   - remote: 出错仓库是否位于服务器。
    ///   - writing: 是否发生在写操作中。
    func coreFailureClassification(remote: Bool, writing: Bool) -> CoreFailureClassification
}

// MARK: - CoreFailure

/// 核心层与状态机使用的纯结构化错误模型：携带类别、结构化原因、原始诊断与上下文，不包含任何本地化文案。
public struct CoreFailure: Identifiable, Equatable, Sendable {
    /// 每次错误的独立标识。
    public let id: UUID

    /// 错误类别。
    public let kind: FailureKind

    /// 结构化原因与载荷参数。
    public let reason: FailureReason

    /// Git 标准错误输出原文；没有时为 nil。
    public let standardError: String?

    /// Git 标准输出原文；没有时为 nil。
    public let standardOutput: String?

    /// 补充诊断原文；没有时为 nil。
    public let diagnostic: String?

    /// 出错的仓库位置；服务器位置带主机前缀。
    public let location: RepositoryLocation?

    /// 是否发生在打开仓库的校验阶段。
    public let isOpeningFailure: Bool

    /// 是否属于服务器连接错误。
    public let isRemoteFailure: Bool

    /// 是否发生在写操作中。
    public let isWritingFailure: Bool

    /// 附在错误说明前方的结构化补充说明（如同步停在了哪一步）。
    public var note: FailureNoteDescriptor?

    /// 创建结构化核心错误。
    public init(
        id: UUID = UUID(),
        kind: FailureKind,
        reason: FailureReason,
        standardError: String? = nil,
        standardOutput: String? = nil,
        diagnostic: String? = nil,
        location: RepositoryLocation?,
        isOpeningFailure: Bool,
        isRemoteFailure: Bool,
        isWritingFailure: Bool,
        note: FailureNoteDescriptor? = nil
    ) {
        self.id = id
        self.kind = kind
        self.reason = reason
        self.standardError = standardError
        self.standardOutput = standardOutput
        self.diagnostic = diagnostic
        self.location = location
        self.isOpeningFailure = isOpeningFailure
        self.isRemoteFailure = isRemoteFailure
        self.isWritingFailure = isWritingFailure
        self.note = note
    }

    /// 由任意错误构建结构化核心错误，保留外部工具原始输出，不做文案翻译。
    ///
    /// - Parameters:
    ///   - error: 领域、执行层或适配层抛出的错误。
    ///   - opening: 是否发生在打开仓库的校验阶段。
    ///   - location: 出错的仓库位置。
    ///   - writing: 是否为写操作。
    ///   - note: 附在错误说明前的结构化补充说明。
    public init(
        error: any Error,
        opening: Bool,
        location: RepositoryLocation?,
        writing: Bool = false,
        note: FailureNoteDescriptor? = nil
    ) {
        let remote = location?.host != nil
        let classified = Self.classify(error, remote: remote, writing: writing)

        id = UUID()
        kind = classified.kind
        reason = classified.reason
        standardError = classified.output.map { String(decoding: $0.standardError, as: UTF8.self) }
        standardOutput = classified.output.map { String(decoding: $0.standardOutput, as: UTF8.self) }
        diagnostic = classified.diagnostic
        self.location = location
        isOpeningFailure = opening
        isRemoteFailure = classified.isRemoteFailure || error is RemoteConnectionError
        isWritingFailure = writing
        self.note = note
    }
}
