import Foundation
import SpookyDomain
import SpookyEngine
import SpookyMacAdapters

// MARK: - ActivityBaselineArchive + AppleCryptoAndRandom

extension ActivityBaselineArchive {
    /// 使用 Apple 摘要端口创建基准归档存储。
    ///
    /// - Parameter directory: 保存基准的目录。
    init(directory: URL) {
        self.init(directory: directory, crypto: AppleCryptoAndRandom())
    }
}
