import os
import SpookyCoreBindings
import SpookyDomain

// MARK: - OSLogDiagnostics

/// 将核心层的结构化诊断日志写入 macOS 原生 `os.Logger`，保留公开与私密字段的脱敏边界。
package struct OSLogDiagnostics: DiagnosticsPort {
    /// 全局一次性将 ``OSLogDiagnostics`` 安装为 Rust `tracing` 接收端。
    private static let rustSinkInstalled: Void = {
        installDiagnosticsSink(sink: DiagnosticsPortSinkBridge(Self()))
    }()

    /// 统一日志子系统标识。
    private let subsystem: String

    /// 以默认应用子系统创建日志适配器。
    init(subsystem: String = "com.rakuyo.spooky") {
        self.subsystem = subsystem
    }

    /// 幂等注册 macOS 原生系统日志接收端至 Rust `tracing` 总线。
    package static func installRustSink() {
        _ = rustSinkInstalled
    }

    /// 按类别和级别写入一条日志，公开与私密字段分别交给系统脱敏。
    package func log(category: String, level: DiagnosticLevel, message: String, fields: [DiagnosticEntry]) {
        let logger = Logger(subsystem: subsystem, category: category)
        let publicText = formatted(fields: fields, isPrivate: false)
        let privateText = formatted(fields: fields, isPrivate: true)

        switch level {
        case .debug:
            logger.debug(
                "\(message, privacy: .public) \(publicText, privacy: .public) \(privateText, privacy: .private)"
            )

        case .info:
            logger.info(
                "\(message, privacy: .public) \(publicText, privacy: .public) \(privateText, privacy: .private)"
            )

        case .notice:
            logger.notice(
                "\(message, privacy: .public) \(publicText, privacy: .public) \(privateText, privacy: .private)"
            )

        case .error:
            logger.error(
                "\(message, privacy: .public) \(publicText, privacy: .public) \(privateText, privacy: .private)"
            )
        }
    }

    /// 按隐私分组拼接字段文本，避免公开与私密数据混在同一个插值段内。
    private func formatted(fields: [DiagnosticEntry], isPrivate: Bool) -> String {
        fields.compactMap { entry in
            switch entry.value {
            case .public(let value) where !isPrivate:
                "\(entry.label)=\(value)"

            case .private(let value) where isPrivate:
                "\(entry.label)=\(value)"

            default:
                nil
            }
        }
        .joined(separator: " ")
    }
}
