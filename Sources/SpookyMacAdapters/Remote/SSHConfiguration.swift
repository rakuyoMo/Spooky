import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - SSHConfiguration

/// 系统 SSH 的连接选项；测试可使用临时配置和 known_hosts，不修改用户配置。
struct SSHConfiguration: Sendable {
    /// 常驻通道里命令的标准输出是否由 B 压缩。
    enum OutputCompression: Sendable {
        /// 按通道量到的往返时间与远端压缩能力自动决定。
        case automatic

        /// B 能压缩时一律压缩。
        case always

        /// 一律不压缩。
        case never
    }

    /// 可选覆盖的本机 `ssh` 可执行文件路径，默认使用系统默认路径。
    var executable: String? = nil

    /// 可选的独立配置文件，生产环境使用系统默认路径。
    var file: String?

    /// 可选的已知主机文件，测试指纹失败时使用。
    var knownHosts: String?

    /// 测试专用密钥；生产环境由主机别名决定。
    var identity: String?

    /// B 的隔离测试环境，不写入日志和仓库记录。
    var remoteEnvironment: [String: String] = [:]

    /// 取消远端进程组时 TERM 与 KILL 之间的宽限期（秒）。
    var cancellationGrace: Double = 2

    /// B 上的会话看守容忍心跳连续没有回应的秒数，超过才结束会话。
    ///
    /// 长于 SSH 按 `ServerAliveInterval` 与 `ServerAliveCountMax` 判定断线所需的时间：连接撑得住的网络停顿不结束会话。
    var heartbeatTolerance: Double = 20

    /// 操作结束后，B 上的会话看守保留它的结束标记的秒数：这期间对它的取消直接得到确认，过后看守删掉它的目录与取消标记。
    var operationRetention: Double = 300

    /// 常驻通道里命令的标准输出是否压缩；测试据此固定压缩与否，生产环境按往返时间自动决定。
    var outputCompression = OutputCompression.automatic

    /// 按参数边界传递配置路径，认证失败快速返回且绝不静默接受指纹。
    var options: [String] {
        sshBuildOptions(config: toFfiConfig())
    }

    /// 固定远端 locale 并清洗仓库定位、编辑器和认证的环境覆盖项。
    var environmentPrefix: [String] {
        let removed = [
            "GIT_EDITOR", "GIT_SEQUENCE_EDITOR", "GIT_ASKPASS", "SSH_ASKPASS",
            "SSH_ASKPASS_REQUIRE", "GIT_SSH", "GIT_SSH_COMMAND", "GIT_SSH_VARIANT",
            "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE",
            "GIT_PREFIX", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT",
            "GIT_LITERAL_PATHSPECS", "GIT_GLOB_PATHSPECS", "GIT_NOGLOB_PATHSPECS", "GIT_ICASE_PATHSPECS",
        ]

        return ["/usr/bin/env"] + removed.flatMap { ["-u", $0] }
            + remoteEnvironment.sorted { $0.key < $1.key }.map { $0.key + "=" + $0.value }
            + ["LANG=en_US.UTF-8", "LC_ALL=en_US.UTF-8", "GIT_TERMINAL_PROMPT=0"]
    }

    /// 转换为 Rust SSH 传输层使用的 FFI 配置结构。
    func toFfiConfig() -> FfiSshConfig {
        let graceMs = cancellationGrace > 0 ? UInt64((cancellationGrace * 1000).rounded()) : 0
        let environment = remoteEnvironment
            .sorted { $0.key < $1.key }
            .map { FfiKeyValue(key: $0.key, value: $0.value) }

        let compression: FfiSshOutputCompression =
            switch outputCompression {
            case .automatic:
                .automatic
            case .always:
                .always
            case .never:
                .never
            }

        return FfiSshConfig(
            sshExecutable: executable,
            configFile: file,
            knownHostsFile: knownHosts,
            identityFile: identity,
            remoteEnvironment: environment,
            cancellationGraceMs: graceMs,
            heartbeatToleranceSecs: heartbeatTolerance,
            operationRetentionSecs: operationRetention,
            outputCompression: compression,
            idleTimeoutSecs: 600,
            readinessTimeoutMs: 10_000
        )
    }
}
