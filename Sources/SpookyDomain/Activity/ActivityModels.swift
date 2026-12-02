import Foundation

// MARK: - ActivityKind

/// Activity 按操作类型分的三页。
public enum ActivityKind: String, CaseIterable, Codable, Sendable, Hashable {
    /// 要连接远端传输对象或引用的操作，如获取、拉取与推送；记录保存在本机，重新启动后还在。
    case remote

    /// 各仓库的其它 Git 操作，只在内存里保留最近的 100 条。
    case repository

    /// 对托管服务的接口请求。
    case service
}

// MARK: - ActivityTransfer

/// Remote 页记录的传输方向，决定行首的图标、标题的动词与进度按哪几个阶段算。
public enum ActivityTransfer: String, CaseIterable, Codable, Sendable, Hashable {
    /// 获取。
    case fetch

    /// 拉取，以及子模块、Pull Request 检出等其余要连接远端的操作。
    case pull

    /// 推送，包括发布、删除与重命名远端的引用。
    case push
}

// MARK: - ActivityTarget

/// Remote 页记录连接的对象：传输方向、远端名与传给 git 的 refspec，决定行首的图标与标题。
public struct ActivityTarget: Codable, Equatable, Hashable, Sendable {
    /// 传输方向。
    public let transfer: ActivityTransfer

    /// 远端名；同时连接几个远端、连接的不是本仓库的远端时为 nil。
    public let remote: String?

    /// 拉取与推送分支时写在标题里远端名后面的引用：拉取与同步里的推送写远端分支，如 `refs/heads/main`；
    /// 其余推送写传给 git 的 refspec，如 `refs/heads/main:refs/heads/main`。其余操作为 nil。
    public let refspec: String?

    /// 构造连接对象描述。
    public init(transfer: ActivityTransfer, remote: String?, refspec: String?) {
        self.transfer = transfer
        self.remote = remote
        self.refspec = refspec
    }

    /// 获取一个远端；获取全部远端时传 nil。
    public static func fetch(_ remote: String?) -> Self {
        Self(transfer: .fetch, remote: remote, refspec: nil)
    }

    /// 从远端拉取。
    public static func pull(_ remote: String?, refspec: String? = nil) -> Self {
        Self(transfer: .pull, remote: remote, refspec: refspec)
    }

    /// 推送到远端。
    public static func push(_ remote: String?, refspec: String? = nil) -> Self {
        Self(transfer: .push, remote: remote, refspec: refspec)
    }
}

// MARK: - ActivityStatus

/// Activity 记录的结构化生命周期状态，不再使用本地化资源键字符串表达业务状态。
public enum ActivityStatus: Equatable, Hashable, Sendable {
    /// 正在写队列中等待执行。
    case waiting

    /// 正在执行中。
    case running

    /// 正在执行同步中的某一步。
    case syncStep(SyncStep)

    /// 已成功完成。
    case finished

    /// 执行失败。
    case failed

    /// 已取消。
    case cancelled

    /// 轮到时前提不符，已跳过。
    case skipped

    /// 是否已到达终态；同步步骤与等待中均未结束。
    public var isEnded: Bool {
        switch self {
        case .finished, .failed, .cancelled, .skipped:
            true

        case .waiting, .running, .syncStep:
            false
        }
    }
}

// MARK: Codable

extension ActivityStatus: Codable {
    /// 兼容旧归档中的本地化键字符串（如 `"activity.finished"`）以及结构化状态标识。
    public init(from decoder: any Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)

        switch raw {
        case "waiting", "activity.waiting":
            self = .waiting

        case "running", "activity.running":
            self = .running

        case "sync.step.fetch", "syncStep.fetch":
            self = .syncStep(.fetch)

        case "sync.step.pull", "syncStep.pull":
            self = .syncStep(.pull)

        case "sync.step.push", "syncStep.push":
            self = .syncStep(.push)

        case "finished", "activity.finished":
            self = .finished

        case "failed", "activity.failed":
            self = .failed

        case "cancelled", "activity.cancelled":
            self = .cancelled

        case "skipped", "activity.skipped":
            self = .skipped

        default:
            throw DecodingError.dataCorrupted(
                .init(codingPath: decoder.codingPath, debugDescription: "Unknown ActivityStatus: \(raw)")
            )
        }
    }

    /// 以结构化短标识符写出状态。
    public func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()

        let raw =
            switch self {
            case .waiting: "waiting"
            case .running: "running"
            case .syncStep(.fetch): "syncStep.fetch"
            case .syncStep(.pull): "syncStep.pull"
            case .syncStep(.push): "syncStep.push"
            case .finished: "finished"
            case .failed: "failed"
            case .cancelled: "cancelled"
            case .skipped: "skipped"
            }

        try container.encode(raw)
    }
}

// MARK: - ActivityChangeCounts

/// 与上一次读取基准比较得到的增减统计。
public struct ActivityChangeCounts: Codable, Equatable, Hashable, Sendable {
    /// 已存在且摘要发生变化的条目数。
    public let updated: Int

    /// 新出现的条目数。
    public let added: Int

    /// 消失的条目数。
    public let deleted: Int

    /// 构造增减计数结果。
    public init(updated: Int, added: Int, deleted: Int) {
        self.updated = updated
        self.added = added
        self.deleted = deleted
    }
}

// MARK: - BranchArchiveAudit

/// 归档或恢复分支时写入 Activity 日志的结构化审计条目。
public enum BranchArchiveAudit: Codable, Equatable, Hashable, Sendable {
    /// 因关联的 Pull Request / Merge Request 已合并而归档。
    case pullRequest(branch: String, reference: String, instanceName: String)

    /// 因超过陈旧阈值而归档。
    case stale(branch: String, lastUpdated: Date)

    /// 手动归档。
    case manual(branch: String)

    /// 撤销归档恢复到活跃分支列表。
    case restored(branch: String)
}

// MARK: - ActivityLogNote

/// 附加在 Activity 日志中的结构化条目，由 UI 壳层按当前语言渲染，核心层不拼接本地化字符串。
public enum ActivityLogNote: Equatable, Sendable {
    /// 工作区状态条目计数。
    case readEntries(Int)

    /// 提交历史条数计数。
    case readCommits(Int)

    /// 清单相对上次基准的增减计数。
    case readChanges(ActivityChangeCounts)

    /// 排队项因前序写操作失败而被连带取消。
    case queueCancelledAfterFailure(OperationDescriptor)

    /// 排队项轮到时前提不符而被跳过。
    case queueSkipped

    /// 排队项因服务器断开连接而被取消。
    case queueCancelledDisconnected

    /// 后台自动获取因用户发起写操作而让路。
    case autoFetchYielded(OperationDescriptor)

    /// 发布回读已确认的 SVN 修订号与剩余提交数；未知时仍待核对。
    case svnVerification(revisions: [Int], remaining: Int?)

    /// 读取或托管服务失败时的结构化错误详情。
    case failure(CoreFailure)

    /// 静默后台写操作失败时的标题与非 Git 错误详情。
    case quietFailure(CoreFailure, includesDetails: Bool)

    /// 分支归档或取消归档的审计记录。
    case branchArchiveAudit([BranchArchiveAudit])

    /// 原样显示的文本说明。
    case raw(String)
}
