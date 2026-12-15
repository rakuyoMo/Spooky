import Foundation
import SpookyCoreBindings

// MARK: - WorkingCopySnapshot

/// 工作区 Diff 快照的摘要计算入口。
package enum WorkingCopySnapshot {
    /// 计算给定选项参数与负载序列的 SHA-256 快照指纹。
    package static func fingerprint(arguments: [String], payloads: [Data]) -> Data {
        SpookyCoreBindings.computeDiffSnapshotFingerprint(arguments: arguments, payloads: payloads)
    }
}
