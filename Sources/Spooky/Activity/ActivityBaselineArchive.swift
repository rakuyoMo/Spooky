import Foundation
import SpookyDomain
import SpookyEngine
import SpookyMacAdapters

// MARK: - ActivityBaselineArchive + RustCryptoAndRandom

extension ActivityBaselineArchive {
    /// 使用 Rust 摘要端口创建基准归档存储。
    ///
    /// - Parameter directory: 保存基准的目录。
    init(directory: URL) {
        self.init(directory: directory, crypto: RustCryptoAndRandom())
    }
}
