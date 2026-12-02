import CoreServices
import Foundation
import os
import SpookyDomain

// MARK: - RepositoryFileMonitor

/// 本机工作区的递归 FSEvents 文件事件监听，Git 目录与新建子目录同样触发刷新。
@MainActor
public final class RepositoryFileMonitor: FileWatcherToken {
    /// 监听失败的日志：失败后本机仓库只能靠手动刷新与窗口激活刷新。
    private nonisolated static let logger = Logger(subsystem: "com.rakuyo.spooky", category: "RepositoryFileMonitor")

    /// FSEvents 持有的流，由本对象负责停止和释放。
    private var stream: FSEventStreamRef? = nil

    /// 合并短时间内的事件，避免保存文件时连续执行 Git。
    private var debounce: Task<Void, Never>? = nil

    /// 事件到达后的会话刷新入口。
    private let changed: @MainActor () -> Void

    /// 流在主队列交付，回调只调度刷新，不读取文件内容。
    public init(path: String, changed: @escaping @MainActor () -> Void) {
        self.changed = changed
        var context = FSEventStreamContext(
            version: 0,
            info: Unmanaged.passUnretained(self).toOpaque(),
            retain: nil,
            release: nil,
            copyDescription: nil
        )
        stream = FSEventStreamCreate(
            nil,
            { _, info, _, _, _, _ in
                guard let info else { return }
                MainActor.assumeIsolated {
                    Unmanaged<RepositoryFileMonitor>.fromOpaque(info).takeUnretainedValue().schedule()
                }
            },
            &context,
            [path] as CFArray,

            // FSEvents 的系统名称写作 Id，格式化的缩写规则不能改动这一行
            // swiftformat:disable:next acronyms
            FSEventStreamEventId(kFSEventStreamEventIdSinceNow),
            0.2,
            FSEventStreamCreateFlags(kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagUseCFTypes)
        )

        guard let stream else {
            Self.logger.error("无法创建文件事件流：\(path, privacy: .private)")
            return
        }

        FSEventStreamSetDispatchQueue(stream, .main)

        if !FSEventStreamStart(stream) {
            Self.logger.error("文件事件流启动失败：\(path, privacy: .private)")
        }
    }

    /// 关闭仓库时先撤销回调，防止事件命中已经释放的会话。
    public func stop() {
        debounce?.cancel()
        debounce = nil

        if let stream {
            FSEventStreamStop(stream)
            FSEventStreamInvalidate(stream)
            FSEventStreamRelease(stream)
            self.stream = nil
        }
    }

    /// 一轮保存事件只触发一次刷新。
    private func schedule() {
        debounce?.cancel()
        debounce = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(250)) }
            catch { return }
            self?.changed()
        }
    }
}

// MARK: - FSEventsFileWatcher

/// 基于 macOS FSEvents 的 ``FileWatcherPort`` 实现。
package struct FSEventsFileWatcher: FileWatcherPort {
    /// 创建 FSEvents 监听适配器。
    package init() { }

    /// 创建并返回 FSEvents 监听实例。
    @MainActor
    package func watch(
        path: String,
        onChange: @escaping @MainActor @Sendable () -> Void
    ) -> any FileWatcherToken {
        RepositoryFileMonitor(path: path, changed: onChange)
    }
}
