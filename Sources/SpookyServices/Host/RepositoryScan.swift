import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryScan

/// 在选定目录下寻找 Git 仓库；扫描逻辑与跨块收集均由 Rust 核心实现，结果流式回到 A。
///
/// 扫描不跟随符号链接，不越出选定目录；隐藏目录与不能读取的目录跳过，找到的仓库内部不再报告其它仓库。
public enum RepositoryScan {
    /// 流式返回找到的仓库；位置带着主机，界面按 ``RepositoryLocation/host`` 分组。
    ///
    /// 取消迭代所在的任务即停止扫描：本机停止遍历，服务器经包装器终止 B 上的进程组。
    ///
    /// - Parameter directory: 用户选定的本机或服务器目录，必须是绝对路径。
    /// - Returns: 结束时正常完成；根目录不存在或不能读取时以 ``HostOperationError`` 结束。
    public static func repositories(
        in directory: RepositoryLocation,
        transport: TransportRuntime = TransportRuntime()
    ) -> AsyncThrowingStream<RepositoryLocation, Error> {
        AsyncThrowingStream { continuation in
            let task = Task {
                await runScan(
                    in: directory,
                    transport: transport,
                    continuation: continuation
                )
            }

            continuation.onTermination = { _ in task.cancel() }
        }
    }

    /// 在异步流任务内执行本机或远端仓库扫描，并按取消或异常状态结束流。
    private static func runScan(
        in directory: RepositoryLocation,
        transport: TransportRuntime,
        continuation: AsyncThrowingStream<RepositoryLocation, Error>.Continuation
    ) async {
        do {
            if let host = directory.host {
                let connection = transport.host(host)
                try await connection.requireBundledWrapper()
                let ffiConnection = connection.ffi
                let sink = HostScanSinkAdapter(host: host, continuation: continuation)

                try await withRustCancellation { token in
                    try await hostScanRemote(
                        connection: ffiConnection,
                        path: directory.path,
                        sink: sink,
                        cancelToken: token
                    )
                }
            } else {
                let sink = HostScanSinkAdapter(host: nil, continuation: continuation)

                try await withRustCancellation { token in
                    try await hostScanLocal(
                        path: directory.path,
                        sink: sink,
                        cancelToken: token
                    )
                }
            }

            continuation.finish()
        } catch {
            // 取消由订阅方发起，按正常结束处理。
            if Task.isCancelled {
                continuation.finish()
            } else {
                continuation.finish(throwing: RustErrorMapping.mapHostOperationError(error))
            }
        }
    }
}

// MARK: - HostScanSinkAdapter

/// 将 Rust ``FfiHostScanSink`` 流式回调的仓库路径转换为 ``RepositoryLocation`` 并推入异步流。
private final class HostScanSinkAdapter: FfiHostScanSink {
    /// 扫描目标所属的远端主机别名；本机扫描为 nil。
    private let host: String?

    /// 仓库扫描异步流的续体。
    private let continuation: AsyncThrowingStream<RepositoryLocation, Error>.Continuation

    /// 使用可选主机别名与异步流续体构造回调适配器。
    init(
        host: String?,
        continuation: AsyncThrowingStream<RepositoryLocation, Error>.Continuation
    ) {
        self.host = host
        self.continuation = continuation
    }

    /// 接收 Rust 侧发现的单个仓库根路径并按所属主机包装输出。
    func onRepository(path: String) {
        let location: RepositoryLocation = host.map { .remote(host: $0, path: path) } ?? .local(path: path)
        continuation.yield(location)
    }
}
