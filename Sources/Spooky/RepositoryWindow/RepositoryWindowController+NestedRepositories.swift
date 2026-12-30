import AppKit
import SwiftUI

// MARK: - Nested Repositories

extension RepositoryWindowController {
    /// 嵌套仓库视图：所选嵌套仓库的只读详情。
    func makeNestedRepositoryDetailView() -> NSViewController {
        let controller = NSHostingController(rootView: NestedRepositoryDetailView(session: session))
        controller.sizingOptions = [.minSize]
        return controller
    }
}
