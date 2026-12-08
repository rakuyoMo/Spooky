import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - SidebarSessionTests

/// 侧边栏的写入经会话的写队列执行，完成后的完整刷新把新状态读回快照；检出分支的记录带上分支名；新建工作树之后窗口不变。
@MainActor
struct SidebarSessionTests { }

// MARK: - Helpers

extension SidebarSessionTests {

    /// 等写操作、随后的完整刷新与引用读取都结束；读引用期间又要求的读取也一起等完。
    func settle(_ session: RepositorySession) async {
        await session.writeTask?.value
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }
    }
}
