import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustDiagnostics

/// 通过 Rust `tracing` 总线分发结构化诊断日志，并将 ``OSLogDiagnostics`` 注册为全局宿主接收端。
struct RustDiagnostics: DiagnosticsPort {
    /// 全局一次性将 ``OSLogDiagnostics`` 安装为 Rust `tracing` 接收端。
    private static let installed: Void = {
        installDiagnosticsSink(sink: OSLogDiagnosticsSink.shared)
    }()

    /// 创建诊断端口实例并确保全局日志接收端已完成注册。
    init() {
        _ = Self.installed
    }

    /// 将诊断日志发射到 Rust `tracing` 总线，保留类别、级别与公开 / 私密字段边界。
    func log(category: String, level: DiagnosticLevel, message: String, fields: [DiagnosticEntry]) {
        _ = Self.installed

        emitDiagnostic(
            category: category,
            level: Self.mapLevel(level),
            message: message,
            fields: fields.map(Self.mapEntry)
        )
    }
}

// MARK: - OSLogDiagnosticsSink

/// 将 Rust `tracing` 传来的结构化日志转交到 macOS 原生 ``OSLogDiagnostics``。
private final class OSLogDiagnosticsSink: FfiDiagnosticsSink {
    /// 进程级共享接收端，沿用 `com.rakuyo.spooky` 子系统与系统脱敏边界。
    static let shared = OSLogDiagnosticsSink()

    /// 实际写入系统日志的 macOS 原生日志适配器。
    private let logger = OSLogDiagnostics()

    /// 创建私有共享接收端实例。
    private init() { }

    /// 接收 Rust 侧汇总的结构化诊断日志并转交 ``OSLogDiagnostics``。
    func log(
        category: String,
        level: FfiDiagnosticLevel,
        message: String,
        fields: [FfiDiagnosticEntry]
    ) {
        logger.log(
            category: category,
            level: mapLevel(level),
            message: message,
            fields: fields.map(mapEntry)
        )
    }
}

// MARK: - Private

extension RustDiagnostics {
    /// 将领域日志级别映射为 Rust FFI 日志级别。
    private static func mapLevel(_ level: DiagnosticLevel) -> FfiDiagnosticLevel {
        switch level {
        case .debug:
            .debug

        case .info:
            .info

        case .notice:
            .notice

        case .error:
            .error
        }
    }

    /// 将领域诊断字段映射为 Rust FFI 字段条目。
    private static func mapEntry(_ entry: DiagnosticEntry) -> FfiDiagnosticEntry {
        let value: FfiDiagnosticField =
            switch entry.value {
            case .public(let text):
                .public(text)

            case .private(let text):
                .private(text)
            }

        return FfiDiagnosticEntry(label: entry.label, value: value)
    }
}

extension OSLogDiagnosticsSink {
    /// 将 Rust FFI 日志级别映射回领域日志级别。
    private func mapLevel(_ level: FfiDiagnosticLevel) -> DiagnosticLevel {
        switch level {
        case .debug:
            .debug

        case .info:
            .info

        case .notice:
            .notice

        case .error:
            .error
        }
    }

    /// 将 Rust FFI 诊断字段条目映射回领域诊断字段。
    private func mapEntry(_ entry: FfiDiagnosticEntry) -> DiagnosticEntry {
        let field: DiagnosticField =
            switch entry.value {
            case .public(let text):
                .public(text)

            case .private(let text):
                .private(text)
            }

        return DiagnosticEntry(entry.label, field)
    }
}
