import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - SSHConfigFile + Files

extension SSHConfigFile {
    /// 当前用户的 SSH 配置文件 `~/.ssh/config`。
    public static var userFile: URL {
        FileManager.default.homeDirectoryForCurrentUser.appending(path: ".ssh/config")
    }

    /// 读出配置文件；文件不存在时是空的配置，不是 UTF-8 文本或读不出时抛出脱敏后的 ``CocoaError``。
    ///
    /// - Parameter url: 配置文件的位置。
    public init(contentsOf url: URL) throws {
        do {
            self.init(text: try sshConfigRead(path: url.path))
        } catch {
            throw RustErrorMapping.mapSshConfigIoError(error, reading: true)
        }
    }

    /// 把全文经 Rust 原子写入配置文件：解析符号链接目标、按需以 `0o700` 创建缺失父目录并保留既有权限位。
    ///
    /// - Parameter url: 配置文件的位置。
    public func write(to url: URL) throws {
        do {
            try sshConfigWrite(path: url.path, text: text)
        } catch {
            throw RustErrorMapping.mapSshConfigIoError(error, reading: false)
        }
    }
}

// MARK: - SSHHostsStore

/// 桥接 Rust ``FfiSshHostsModel`` 状态机的跨平台服务封装，负责主配置文件快照、选中索引同步与并发写保护。
package final class SSHHostsStore: Sendable {
    /// 配置文件读写或并发核对失败原因。
    package enum Failure: Equatable, Sendable {
        /// 读不出文件，附带脱敏后的错误描述。
        case read(String)

        /// 写不进文件，附带脱敏后的错误描述。
        case write(String)

        /// 文件在编辑期间被外部修改，本次写入已放弃。
        case changed
    }

    /// 一次状态变更后的完整视图快照。
    package struct Snapshot: Equatable, Sendable {
        /// 当前配置文件快照。
        package let file: SSHConfigFile

        /// 当前选中的别名索引。
        package let selection: Int?

        /// 最近一次操作的失败原因；成功读写后为 nil。
        package let failure: Failure?

        /// 创建快照。
        package init(file: SSHConfigFile, selection: Int?, failure: Failure?) {
            self.file = file
            self.selection = selection
            self.failure = failure
        }
    }

    /// 底层 Rust SSH Hosts 状态机对象。
    private let model: FfiSshHostsModel

    /// 以指定配置文件路径创建状态存储，不立即读取磁盘。
    package init(url: URL) {
        model = FfiSshHostsModel(path: url.path)
    }

    /// 从磁盘重新加载配置并返回最新快照。
    package func reload() -> Snapshot {
        Self.mapSnapshot(model.reload())
    }

    /// 将界面选中的别名索引同步到 Rust 状态机。
    package func setSelection(_ selection: Int?) {
        _ = model.setSelection(selection: selection.flatMap { UInt64(exactly: $0) })
    }

    /// 在写入前重新加载磁盘内容，核对是否仍与用户修改前所见一致。
    package func prepareSave(from listed: SSHConfigFile) -> (allowed: Bool, snapshot: Snapshot) {
        let result = model.prepareSave(listedText: listed.text)

        return (result.allowed, Self.mapSnapshot(result.snapshot))
    }

    /// 将编辑后的完整配置原子写回磁盘并返回结果及最新快照。
    package func commitWrite(_ edited: SSHConfigFile) -> (written: Bool, snapshot: Snapshot) {
        let result = model.commitWrite(editedText: edited.text)

        return (result.written, Self.mapSnapshot(result.snapshot))
    }
}

// MARK: - Helpers

extension SSHHostsStore {
    /// 将 Rust 快照结构映射为领域层值快照。
    private static func mapSnapshot(_ snapshot: FfiSshHostsSnapshot) -> Snapshot {
        Snapshot(
            file: SSHConfigFile(text: snapshot.text),
            selection: snapshot.selection.map(Int.init),
            failure: snapshot.failure.map(mapFailure)
        )
    }

    /// 将 Rust 失败原因枚举映射为服务层失败类型。
    private static func mapFailure(_ failure: FfiSshHostsFailure) -> Failure {
        switch failure {
        case .read(let message): .read(message)

        case .write(let message): .write(message)

        case .changed: .changed
        }
    }
}
