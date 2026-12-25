import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessRemoteMount

/// 远端目录与本机挂载路径映射。
public struct HeadlessRemoteMount: Sendable, Equatable, Hashable {
    /// 远端规范化绝对路径。
    public let remotePath: String

    /// 本机挂载路径。
    public let localPath: String

    /// 本机挂载目录 URL。
    public var localURL: URL {
        URL(filePath: localPath)
    }

    /// 构造挂载映射。
    public init(remotePath: String, localPath: String) {
        self.remotePath = remotePath
        self.localPath = localPath
    }
}

// MARK: - HeadlessLocalLocationFailureRecord

/// 挂载或核对失败记录。
public struct HeadlessLocalLocationFailureRecord: Error, Sendable, Equatable, Hashable {
    /// 结构化失败原因。
    public let reasonKind: LocalLocationFailureReason

    /// 原始输出文本。
    public let output: String?

    /// 构造失败记录。
    public init(reasonKind: LocalLocationFailureReason, output: String? = nil) {
        self.reasonKind = reasonKind
        self.output = output
    }
}

// MARK: - HeadlessMountLookup

/// 单个远端目录查找结果。
public enum HeadlessMountLookup: Sendable, Equatable {
    /// 正在查找。
    case searching

    /// 已找到并核对通过。
    case found(HeadlessRemoteMount)

    /// 当前未挂载。
    case notMounted
}

// MARK: - HeadlessMountStatus

/// 仓库目录当前本机可用状态。
public enum HeadlessMountStatus: Sendable, Equatable {
    /// 已知可用本机路径。
    case available(URL)

    /// 尚无查找结果。
    case unknown

    /// 正在查找已挂载网络卷。
    case searching

    /// 正在执行挂载。
    case mounting

    /// 确认未挂载。
    case notMounted

    /// 上次挂载失败。
    case failed(HeadlessLocalLocationFailureRecord)

    /// 指定文件夹当前不存在。
    case folderMissing(URL)
}

// MARK: - HeadlessFolderProbeKind

/// 文件夹可用性探测操作类型。
public enum HeadlessFolderProbeKind: Sendable, Equatable, Hashable {
    /// 检查目录是否存在。
    case directoryExists

    /// 检查文件夹是否为已挂载卷根目录。
    case isVolumeRoot
}

// MARK: - HeadlessFolderProbeCommand

/// 异步文件夹可用性探测指令。
public struct HeadlessFolderProbeCommand: Sendable, Equatable {
    /// 单调递增探测令牌。
    public let token: UInt64

    /// 探测类型。
    public let kind: HeadlessFolderProbeKind

    /// 目标文件夹 URL。
    public let folder: URL
}

// MARK: - HeadlessLocateTaskPlan

/// 单目录挂载查找计划。
public struct HeadlessLocateTaskPlan: Sendable, Equatable {
    /// 待查找的远端绝对路径。
    public let remotePath: String

    /// 单调递增查找令牌。
    public let token: UInt64
}

// MARK: - HeadlessVolumesChangedPlan

/// 卷变化后探测与重查计划汇总。
public struct HeadlessVolumesChangedPlan: Sendable, Equatable {
    /// 若当前方式带文件夹，返回新的后台探测指令。
    public let folderProbe: HeadlessFolderProbeCommand?

    /// 全部已查目录的重查计划列表。
    public let locatePlans: [HeadlessLocateTaskPlan]
}

// MARK: - HeadlessBackgroundMountPlan

/// 每次开仓一次性后台静默挂载计划。
public struct HeadlessBackgroundMountPlan: Sendable, Equatable {
    /// 目标服务器仓库。
    public let repository: RepositoryLocation

    /// 当前本机位置配置。
    public let location: ServerLocalLocation
}

// MARK: - HeadlessMountTicket

/// 单次挂载操作身份票据。
public struct HeadlessMountTicket: Sendable, Equatable {
    /// 递增挂载令牌。
    public let token: UInt64

    /// 开始挂载时的服务器仓库位置。
    public let repository: RepositoryLocation

    /// 开始挂载时的本机位置配置。
    public let location: ServerLocalLocation
}

// MARK: - HeadlessMountResult

/// 平台挂载执行结果。
public enum HeadlessMountResult: Sendable, Equatable {
    /// 挂载并核对成功，携带要保存的新本机位置。
    case success(ServerLocalLocation)

    /// 挂载或核对失败。
    case failure(HeadlessLocalLocationFailureRecord)
}

// MARK: - HeadlessMountFinishOutcome

/// 一次挂载结束结算结果。
public enum HeadlessMountFinishOutcome: Sendable, Equatable {
    /// 挂载成功并已持久化保存。
    case saved(location: ServerLocalLocation, folderProbe: HeadlessFolderProbeCommand?)

    /// 挂载失败并已记录失败原因。
    case failed(HeadlessLocalLocationFailureRecord)

    /// 期间仓库或配置方式变化，结果已丢弃。
    case discarded
}

// MARK: - HeadlessShowInFinderFormInput

/// Show in Finder 表单步骤携带信息。
public struct HeadlessShowInFinderFormInput: Sendable, Equatable {
    /// 无法自动定位的原因。
    public let reason: RevealFinderIssue?

    /// 挂载失败详情。
    public let failure: HeadlessLocalLocationFailureRecord?
}

// MARK: - HeadlessShowInFinderStep

/// Show in Finder 4 步交互流程阶段。
public enum HeadlessShowInFinderStep: Sendable, Equatable {
    /// 正在连接服务器。
    case connecting

    /// 正在查找已挂载卷或验证文件夹。
    case searching

    /// 正在执行交互式挂载。
    case mounting

    /// 连接服务器失败。
    case failed

    /// 已切换至本机位置表单。
    case form(HeadlessShowInFinderFormInput)
}

// MARK: - HeadlessShowInFinderTransition

/// Show in Finder 状态推进动作指令。
public enum HeadlessShowInFinderTransition: Sendable, Equatable {
    /// 进入查找阶段。
    case search

    /// 进入交互式挂载阶段。
    case mount

    /// 已取得可用本机路径列表。
    case reveal(localPaths: [String])

    /// 已切换到表单阶段。
    case showForm(reason: RevealFinderIssue?, failure: HeadlessLocalLocationFailureRecord?)

    /// 连接失败。
    case failed

    /// 流程已不可继续，保持进行中阶段供外层静默关闭。
    case ended

    /// 流程已被用户取消。
    case stop
}

// MARK: - EngineFFI Mount Conversions

extension EngineFFI {
    /// 将 ``FfiLocalLocationFailureReason`` 转为领域层 ``LocalLocationFailureReason``。
    static func fromFFI(_ reason: FfiLocalLocationFailureReason) -> LocalLocationFailureReason {
        switch reason {
        case .smb(let status, let description):
            .smb(status: status, description: description)

        case .sshfs(let status, let standardError):
            .sshfs(status: status, standardError: standardError)

        case .launch(let description):
            .launch(description)

        case .notInShare:
            .notInShare

        case .folderRejected(let abbreviatedPath, let repositoryDisplayPath):
            .folderRejected(
                abbreviatedPath: abbreviatedPath,
                repositoryDisplayPath: repositoryDisplayPath
            )

        case .raw(let text):
            .raw(text)
        }
    }

    /// 将领域层 ``LocalLocationFailureReason`` 转为 ``FfiLocalLocationFailureReason``。
    static func toFFI(_ reason: LocalLocationFailureReason) -> FfiLocalLocationFailureReason {
        switch reason {
        case .smb(let status, let description):
            .smb(status: status, description: description)

        case .sshfs(let status, let standardError):
            .sshfs(status: status, standardError: standardError)

        case .launch(let description):
            .launch(description: description)

        case .notInShare:
            .notInShare

        case .folderRejected(let abbreviatedPath, let repositoryDisplayPath):
            .folderRejected(
                abbreviatedPath: abbreviatedPath,
                repositoryDisplayPath: repositoryDisplayPath
            )

        case .raw(let text):
            .raw(text: text)
        }
    }

    /// 将 ``FfiLocalLocationFailureRecord`` 转为 ``HeadlessLocalLocationFailureRecord``。
    static func fromFFI(_ record: FfiLocalLocationFailureRecord) -> HeadlessLocalLocationFailureRecord {
        HeadlessLocalLocationFailureRecord(
            reasonKind: fromFFI(record.reasonKind),
            output: record.output
        )
    }

    /// 将 ``HeadlessLocalLocationFailureRecord`` 转为 ``FfiLocalLocationFailureRecord``。
    static func toFFI(_ record: HeadlessLocalLocationFailureRecord) -> FfiLocalLocationFailureRecord {
        FfiLocalLocationFailureRecord(
            reasonKind: toFFI(record.reasonKind),
            output: record.output
        )
    }

    /// 将 ``FfiRevealFinderIssue`` 转为领域层 ``RevealFinderIssue``。
    static func fromFFI(_ issue: FfiRevealFinderIssue) -> RevealFinderIssue {
        switch issue {
        case .folderMissing(let abbreviatedPath):
            .folderMissing(abbreviatedPath: abbreviatedPath)

        case .failed(let reason):
            .failed(fromFFI(reason))

        case .notMounted(let repositoryDisplayPath):
            .notMounted(repositoryDisplayPath: repositoryDisplayPath)

        case .notConnected(let host):
            .notConnected(host: host)
        }
    }

    /// 将 ``FfiMountLookup`` 转为 ``HeadlessMountLookup``。
    static func fromFFI(_ lookup: FfiMountLookup) -> HeadlessMountLookup {
        switch lookup {
        case .searching:
            .searching

        case .found(let mount):
            .found(HeadlessRemoteMount(remotePath: mount.remotePath, localPath: mount.localPath))

        case .notMounted:
            .notMounted
        }
    }

    /// 将 ``FfiMountStatus`` 转为 ``HeadlessMountStatus``。
    static func fromFFI(_ status: FfiMountStatus) -> HeadlessMountStatus {
        switch status {
        case .available(let localPath):
            .available(URL(filePath: localPath))

        case .unknown:
            .unknown

        case .searching:
            .searching

        case .mounting:
            .mounting

        case .notMounted:
            .notMounted

        case .failed(let failure):
            .failed(fromFFI(failure))

        case .folderMissing(let folder):
            .folderMissing(URL(filePath: folder))
        }
    }

    /// 将 ``FfiFolderProbeCommand`` 转为 ``HeadlessFolderProbeCommand``。
    static func fromFFI(_ command: FfiFolderProbeCommand) -> HeadlessFolderProbeCommand {
        let kind: HeadlessFolderProbeKind =
            switch command.kind {
            case .directoryExists: .directoryExists
            case .isVolumeRoot: .isVolumeRoot
            }

        return HeadlessFolderProbeCommand(
            token: command.token,
            kind: kind,
            folder: URL(filePath: command.folder)
        )
    }

    /// 将 ``FfiLocateTaskPlan`` 转为 ``HeadlessLocateTaskPlan``。
    static func fromFFI(_ plan: FfiLocateTaskPlan) -> HeadlessLocateTaskPlan {
        HeadlessLocateTaskPlan(remotePath: plan.remotePath, token: plan.token)
    }

    /// 将 ``FfiVolumesChangedPlan`` 转为 ``HeadlessVolumesChangedPlan``。
    static func fromFFI(_ plan: FfiVolumesChangedPlan) -> HeadlessVolumesChangedPlan {
        HeadlessVolumesChangedPlan(
            folderProbe: plan.folderProbe.map(fromFFI),
            locatePlans: plan.locatePlans.map(fromFFI)
        )
    }

    /// 将 ``FfiBackgroundMountPlan`` 转为 ``HeadlessBackgroundMountPlan``。
    static func fromFFI(_ plan: FfiBackgroundMountPlan) -> HeadlessBackgroundMountPlan {
        HeadlessBackgroundMountPlan(
            repository: fromFFI(plan.repository),
            location: ServerLocalLocation(ffi: plan.location)
        )
    }

    /// 将 ``FfiMountTicket`` 转为 ``HeadlessMountTicket``。
    static func fromFFI(_ ticket: FfiMountTicket) -> HeadlessMountTicket {
        HeadlessMountTicket(
            token: ticket.token,
            repository: fromFFI(ticket.repository),
            location: ServerLocalLocation(ffi: ticket.location)
        )
    }

    /// 将 ``HeadlessMountTicket`` 转为 ``FfiMountTicket``。
    static func toFFI(_ ticket: HeadlessMountTicket) -> FfiMountTicket {
        FfiMountTicket(
            token: ticket.token,
            repository: toFFI(ticket.repository),
            location: ticket.location.ffiValue
        )
    }

    /// 将 ``HeadlessMountResult`` 转为 ``FfiMountResult``。
    static func toFFI(_ result: HeadlessMountResult) -> FfiMountResult {
        switch result {
        case .success(let location):
            .success(location: location.ffiValue)

        case .failure(let failure):
            .failure(failure: toFFI(failure))
        }
    }

    /// 将 ``FfiMountFinishOutcome`` 转为 ``HeadlessMountFinishOutcome``。
    static func fromFFI(_ outcome: FfiMountFinishOutcome) -> HeadlessMountFinishOutcome {
        switch outcome {
        case .saved(let location, let folderProbe):
            .saved(
                location: ServerLocalLocation(ffi: location),
                folderProbe: folderProbe.map(fromFFI)
            )

        case .failed(let failure):
            .failed(fromFFI(failure))

        case .discarded:
            .discarded
        }
    }

    /// 将 ``FfiShowInFinderStep`` 转为 ``HeadlessShowInFinderStep``。
    static func fromFFI(_ step: FfiShowInFinderStep) -> HeadlessShowInFinderStep {
        switch step {
        case .connecting:
            .connecting

        case .searching:
            .searching

        case .mounting:
            .mounting

        case .failed:
            .failed

        case .form(let input):
            .form(
                HeadlessShowInFinderFormInput(
                    reason: input.reason.map(fromFFI),
                    failure: input.failure.map(fromFFI)
                )
            )
        }
    }

    /// 将 ``FfiShowInFinderTransition`` 转为 ``HeadlessShowInFinderTransition``。
    static func fromFFI(_ transition: FfiShowInFinderTransition) -> HeadlessShowInFinderTransition {
        switch transition {
        case .search:
            .search

        case .mount:
            .mount

        case .reveal(let localPaths):
            .reveal(localPaths: localPaths)

        case .showForm(let reason, let failure):
            .showForm(
                reason: reason.map(fromFFI),
                failure: failure.map(fromFFI)
            )

        case .failed:
            .failed

        case .ended:
            .ended

        case .stop:
            .stop
        }
    }
}
