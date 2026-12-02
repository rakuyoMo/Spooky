import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - SystemNotifications + Localization

extension SystemNotifications {
    /// 克隆完成：副标题是远端地址，正文是克隆到的位置。
    ///
    /// - Parameter clone: 刚完成的克隆。
    func postCloneFinished(_ clone: RepositoryClone) {
        let destination = Self.displayedDestination(clone.destination)

        post(
            title: AppLocalization.text("clone.notification.title"),
            subtitle: Self.displayedRemote(clone.url),
            body: AppLocalization.text("clone.notification.body", destination)
        )
    }

    /// 自动归档完成：副标题是归档了几个分支，没有正文。
    ///
    /// - Parameter count: 归档的分支数。
    func postBranchesArchived(count: Int) {
        post(
            title: AppLocalization.text("review.archived.notification"),
            subtitle: count == 1
                ? AppLocalization.text("review.archived.one")
                : AppLocalization.text("review.archived.many", count)
        )
    }
}
