import Foundation
import SpookyDomain

// MARK: - LocalCallbackSession

/// 本机进程经回调中继询问口令的一次会话：私有临时目录、回环 TCP 中继、原生包装器符号链接与它的几个入口。
///
/// 临时目录只存端口与随机令牌；口令通过本地回环 TCP 返回，不写文件、参数或日志。用完调用 ``close()``。
final class LocalCallbackSession {
    /// 私有临时目录，权限 `0700`。
    let directory: URL

    /// 接收包装器请求的中继。
    let relay: RustCallbackRelay

    /// 这次会话登记的操作标识，包装器经 `SPOOKY_OPERATION` 带回。
    let operation = UUID().uuidString.lowercased()

    /// 包装器主入口路径；凭据入口直接调用它。
    let wrapper: URL

    /// 包装器的 askpass 入口，交给 `SSH_ASKPASS`。
    var askpass: String {
        wrapper.path + "-askpass"
    }

    /// 包装器的 Git 凭据入口，交给 `GIT_ASKPASS` 与 `core.askPass`。
    var gitAskpass: String {
        wrapper.path + "-git-askpass"
    }

    /// 包装器的 ssh-keygen 入口，签名私钥的口令请求经它标成签名口令。
    var sshKeygen: String {
        wrapper.path + "-ssh-keygen"
    }

    /// 包装器的 GPG 入口，支持 loopback 模式捕获签名口令请求。
    var gpg: String {
        wrapper.path + "-gpg"
    }

    /// 包装器的编辑器入口，用于提交信息或变基脚本交互编辑。
    var editor: String {
        wrapper.path + "-editor"
    }

    /// 本机 ssh 经包装器询问私钥口令所需的环境变量。
    var sshOverrides: [String: String?] {
        [
            "SPOOKY_SESSION": directory.path,
            "SPOOKY_OPERATION": operation,
            "SSH_ASKPASS": askpass,
            "SSH_ASKPASS_REQUIRE": "force",
            "DISPLAY": "spooky:0",
        ]
    }

    /// 建好临时目录、启动中继并放好包装器入口符号链接与会话凭据。
    ///
    /// - Parameters:
    ///   - host: 询问界面里显示的位置，如仓库的显示路径。
    ///   - allowsInteraction: 该操作是否允许向用户弹出交互界面。
    ///   - timeout: 单次回调请求的超时时长；为 `nil` 时使用中继默认值。
    ///   - executable: 可选的 `spooky-callback` 二进制地址，主要用于测试注入。
    ///   - handler: 处理口令、编辑器与凭据请求。
    init(
        host: String,
        allowsInteraction: Bool = true,
        timeout: Duration? = nil,
        executable: URL? = nil,
        handler: @escaping RemoteCallbackHandler
    ) throws {
        directory = URL(fileURLWithPath: "/tmp/spooky-local-" + UUID().uuidString.lowercased())

        try FileManager.default.createDirectory(
            at: directory,
            withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700]
        )

        wrapper = directory.appendingPathComponent("callback")

        do {
            relay = try RustCallbackRelay(host: host, timeout: timeout, handler: handler)
        } catch {
            try? FileManager.default.removeItem(at: directory)
            throw error
        }

        // 中途失败时同样撤销登记、停止中继并删掉临时目录。
        do {
            relay.register(operation, allowsInteraction: allowsInteraction)
            try installWrapper(executable: executable)
        } catch {
            close()
            throw error
        }
    }

    /// 撤销登记、停止中继并删掉临时目录。
    func close() {
        relay.unregister(operation)
        relay.stop()
        try? FileManager.default.removeItem(at: directory)
    }
}

// MARK: - Private

extension LocalCallbackSession {
    /// 放好指向原生 `spooky-callback` 的入口符号链接与仅当前用户可读写的会话凭据文件。
    private func installWrapper(executable: URL?) throws {
        guard let source = executable ?? LocalCallbackExecutable.resolve() else {
            throw RemoteConnectionError(.deployment)
        }

        // 直接使用符号链接指向已签名二进制，既保留代码签名又按调用名后缀自动分派模式。
        for link in [wrapper.path, askpass, gitAskpass, sshKeygen, gpg, editor] {
            try FileManager.default.createSymbolicLink(atPath: link, withDestinationPath: source.path)
        }

        let payload: [String: Any] = [
            "port": Int(relay.port),
            "token": relay.token,
        ]

        let info = try JSONSerialization.data(withJSONObject: payload)
        let sessionFile = directory.appendingPathComponent("session.json")

        // 创建文件时原子性写入 `0600` 权限，避免短暂暴露宽权限窗口。
        let created = FileManager.default.createFile(
            atPath: sessionFile.path,
            contents: info,
            attributes: [.posixPermissions: 0o600]
        )

        guard created else {
            throw RemoteConnectionError(.deployment)
        }
    }
}
