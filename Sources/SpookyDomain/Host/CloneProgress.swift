import Foundation
import SpookyCoreBindings

// MARK: - CloneProgress

/// 克隆的进度：Git 在 stderr 里报告的当前阶段，以及这一阶段的百分比与数量。
public struct CloneProgress: Sendable, Hashable {
    /// 克隆经过的阶段，原始值是 Git 进度行的标题；子模块会从头再经过一遍。
    public enum Phase: String, Sendable, CaseIterable {
        /// 远端列举要发送的对象，只有数量。
        case enumerating = "Enumerating objects"

        /// 远端清点对象。
        case counting = "Counting objects"

        /// 远端压缩对象。
        case compressing = "Compressing objects"

        /// 接收对象。
        case receiving = "Receiving objects"

        /// 解析增量。
        case resolving = "Resolving deltas"

        /// 检出文件到工作区。
        case checkingOut = "Updating files"

        /// Git LFS 下载并替换大文件。
        case filtering = "Filtering content"

        /// SVN 已导入的最新修订号。
        case svnRevision = "SVN revision"

        /// 从 Rust FFI 克隆进度阶段构造领域枚举。
        package init(ffi phase: FfiCloneProgressPhase) {
            self =
                switch phase {
                case .enumerating:
                    .enumerating

                case .counting:
                    .counting

                case .compressing:
                    .compressing

                case .receiving:
                    .receiving

                case .resolving:
                    .resolving

                case .checkingOut:
                    .checkingOut

                case .filtering:
                    .filtering

                case .svnRevision:
                    .svnRevision
                }
        }
    }

    /// 当前阶段。
    public let phase: Phase

    /// 阶段内的百分比，0–100；只报数量的阶段为 nil。
    public let percent: Int?

    /// 已完成的数量。
    public let completed: Int

    /// 总数；只报数量的阶段为 nil。
    public let total: Int?

    /// 当前阶段的完成比例，0–1；没有百分比时为 nil，界面显示不确定进度。
    public var fraction: Double? { percent.map { Double(min($0, 100)) / 100 } }

    /// 创建克隆进度快照。
    package init(phase: Phase, percent: Int?, completed: Int, total: Int?) {
        self.phase = phase
        self.percent = percent
        self.completed = completed
        self.total = total
    }

    /// 从 Rust FFI 克隆进度快照构造领域模型。
    package init(ffi progress: FfiCloneProgress) {
        self.init(
            phase: Phase(ffi: progress.phase),
            percent: progress.percent.map(Int.init),
            completed: Int(progress.completed),
            total: progress.total.map(Int.init)
        )
    }
}
