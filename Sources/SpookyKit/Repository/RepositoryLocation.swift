import Foundation
import SpookyDomain

// MARK: - RepositoryLocation + macOS

extension RepositoryLocation {
    /// Finder 仅接受真实存在于本机命名空间中的路径。
    public var localURL: URL? {
        guard case .local(let path) = self else { return nil }
        return URL(fileURLWithPath: path)
    }
}
