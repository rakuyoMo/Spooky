import Foundation
import SpookyDomain
import SpookyEngine
import SpookyMacAdapters

// MARK: - ActivityInventory + RustCryptoAndRandom

extension ActivityInventory {
    /// 使用 Rust 摘要端口计算本地分支清单。
    static func branches(
        in snapshot: ReferenceSnapshot,
        divergence: [String: ReferenceDivergence]
    ) -> [String: String] {
        branches(in: snapshot, divergence: divergence, crypto: RustCryptoAndRandom())
    }

    /// 使用 Rust 摘要端口计算远端清单。
    static func remotes(in snapshot: ReferenceSnapshot) -> [String: String] {
        remotes(in: snapshot, crypto: RustCryptoAndRandom())
    }

    /// 使用 Rust 摘要端口计算储藏清单。
    static func stashes(_ entries: [StashEntry]) -> [String: String] {
        stashes(entries, crypto: RustCryptoAndRandom())
    }

    /// 使用 Rust 摘要端口计算子模块清单。
    static func submodules(
        _ submodules: [Submodule],
        summaries: [String: SubmoduleSummary]
    ) -> [String: String] {
        Self.submodules(submodules, summaries: summaries, crypto: RustCryptoAndRandom())
    }
}
