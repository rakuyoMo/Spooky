import Foundation
import Observation
import SpookyMacAdapters

// MARK: - SSHHostsModel

/// SSH Hosts 页的状态：经 ``SSHHostsStore`` 桥接至 Rust 状态机，维护读出的 SSH 配置、选中的别名与最近一次读写失败。
///
/// 配置文件也由终端里的 SSH 与别的程序读写：修改按列表里的位置找别名，写入前核对文件还是修改所依据的内容。
@MainActor
@Observable
final class SSHHostsModel {
    /// 读写失败的原因。
    enum Failure: Equatable {
        /// 读不出文件，带系统给出的原因。
        case read(String)

        /// 写不进文件，带系统给出的原因。
        case write(String)

        /// 文件已经不是修改所依据的内容，这次修改没有写入。
        case changed
    }

    /// 最近一次读出的配置。
    private(set) var file = SSHConfigFile()

    /// 选中的别名在列表里的位置；界面改动时同步给 Rust 状态机。
    var selection: Int? = nil {
        didSet {
            guard !isApplyingSnapshot, selection != oldValue else {
                return
            }

            store.setSelection(selection)
        }
    }

    /// 最近一次读写失败；成功读写后清空。
    private(set) var failure: Failure? = nil

    /// 配置文件的文件路径（用于构建主机别名迁移的观察基准）。
    let fileURL: URL

    /// 跨平台 Rust SSH Hosts 状态存储。
    private let store: SSHHostsStore

    /// 正在将 Rust 快照写回可观察属性时置真，避免触发冗余 FFI 同步。
    private var isApplyingSnapshot = false

    /// 创建状态。
    ///
    /// - Parameter url: 配置文件的位置；测试传入临时文件。
    init(url: URL = SSHConfigFile.userFile) {
        fileURL = url
        store = SSHHostsStore(url: url)
    }

    /// 读出文件；失败时保留上一次的内容并记下原因。
    ///
    /// 内容变了时取消选中：同一位置上可能已经是另一个别名。
    func reload() {
        apply(store.reload())
    }

    /// 把一次修改写进文件。
    ///
    /// 文件已经不是 `listed` 时不写入，列表换成新的内容。
    ///
    /// - Parameters:
    ///   - listed: 修改所依据的内容：打开对话框或点下删除时列表里的配置。
    ///   - change: 对配置的修改。
    /// - Returns: 是否已写入。
    @discardableResult
    func save(from listed: SSHConfigFile, _ change: (inout SSHConfigFile) -> Void) -> Bool {
        let prepared = store.prepareSave(from: listed)
        apply(prepared.snapshot)

        guard prepared.allowed else {
            return false
        }

        var edited = file
        change(&edited)

        let committed = store.commitWrite(edited)
        apply(committed.snapshot)

        return committed.written
    }

    /// 记录未能完成保存的写入失败原因，供界面在未进入 `~/.ssh/config` 落盘前明确反馈错误。
    func recordWriteFailure(_ reason: String) {
        failure = .write(reason)
    }

    /// 将服务层快照同步至可观察属性。
    private func apply(_ snapshot: SSHHostsStore.Snapshot) {
        isApplyingSnapshot = true
        defer { isApplyingSnapshot = false }

        if file != snapshot.file {
            file = snapshot.file
        }

        if selection != snapshot.selection {
            selection = snapshot.selection
        }

        let mappedFailure = Self.mapFailure(snapshot.failure)

        if failure != mappedFailure {
            failure = mappedFailure
        }
    }
}

// MARK: - Helpers

extension SSHHostsModel {
    /// 将服务层失败状态映射为界面层枚举。
    private static func mapFailure(_ failure: SSHHostsStore.Failure?) -> Failure? {
        switch failure {
        case .read(let message): .read(message)

        case .write(let message): .write(message)

        case .changed: .changed

        case nil: nil
        }
    }
}
