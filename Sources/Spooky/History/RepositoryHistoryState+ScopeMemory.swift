import Foundation

// MARK: - Scope Memory

extension RepositoryHistoryState {
    /// 记下一个范围的列表滚到的位置。
    ///
    /// - Parameters:
    ///   - offset: 列表可见区顶边的位置。
    ///   - scope: 范围，即选中的引用。
    func rememberScroll(_ offset: Double, for scope: Set<String>) {
        core.rememberScroll(offset, for: scope)
    }
}
