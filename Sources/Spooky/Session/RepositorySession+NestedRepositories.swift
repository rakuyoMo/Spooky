import Foundation
import SpookyDomain

// MARK: - Location

extension RepositorySession {
    /// 嵌套仓库的位置：与所属仓库在同一台机器上。
    ///
    /// - Parameters:
    ///   - nestedRepository: 嵌套仓库。
    ///   - repository: 嵌套仓库所属的仓库。
    nonisolated static func location(
        of nestedRepository: NestedRepository,
        in repository: RepositoryLocation
    ) -> RepositoryLocation {
        switch repository {
        case .local: .local(path: nestedRepository.path)
        case .remote(let host, _): .remote(host: host, path: nestedRepository.path)
        }
    }

    /// 嵌套仓库在本窗口仓库所在机器上的位置；没有打开仓库时为 nil。
    func location(of nestedRepository: NestedRepository) -> RepositoryLocation? {
        repository.map { Self.location(of: nestedRepository, in: $0) }
    }
}

// MARK: - Navigation

extension RepositorySession {
    /// 在主视图显示一个嵌套仓库的只读详情。
    func showNestedRepository(_ relativePath: String) {
        nestedRepositories.selectedPath = relativePath
        history.showsCommitPage = false
        activeView = .nestedRepository
        onActiveViewChange?()
    }

    /// 在指定打开目标中打开嵌套仓库；无法定位或未接通打开回调时响铃。
    func open(_ nestedRepository: NestedRepository, in target: RepositoryOpenTarget) {
        guard let location = location(of: nestedRepository), let onOpenRepository else {
            engine.hostInteraction.beep()
            return
        }

        onOpenRepository(location, target)
    }
}

// MARK: - Refresh

extension RepositorySession {
    /// 手动重新读取嵌套仓库清单；由用户主动触发，允许凭据交互并记入 Activity。
    func refreshNestedRepositories() {
        guard let repository else {
            return
        }

        nestedRepositories.refresh(runner: makeRunner(repository))
    }
}
