// MARK: - StandardPreferences

/// 跨挂起点改动标准偏好的测试共用一条等待队列，恢复偏好后再交给下一项。
@MainActor
enum StandardPreferences {
    /// 是否已有测试占用标准偏好。
    private static var isHeld = false

    /// 按申请顺序等待的测试。
    private static var waiters: [CheckedContinuation<Void, Never>] = []

    /// 等待前一项恢复偏好后占用；调用方在 `defer` 中释放。
    static func acquire() async {
        guard isHeld else {
            isHeld = true
            return
        }

        // 挂起期间主线程继续处理窗口与会话事件，持有偏好的测试可以完成并释放。
        await withCheckedContinuation { waiters.append($0) }
    }

    /// 将占用交给下一项；没有等待者时回到空闲。
    static func release() {
        guard !waiters.isEmpty else {
            isHeld = false
            return
        }

        // 占用直接交给最早等待者，交接期间仍保持锁定。
        waiters.removeFirst().resume()
    }
}
