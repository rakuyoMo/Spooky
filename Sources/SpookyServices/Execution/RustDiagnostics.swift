import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustDiagnostics

/// 通过 Rust `tracing` 总线分发结构化诊断日志，与具体平台日志框架解耦。
package struct RustDiagnostics: DiagnosticsPort {
    /// 创建通过 Rust `tracing` 发射诊断日志的端口实例。
    package init() { }

    /// 将诊断日志发射到 Rust `tracing` 总线，保留类别、级别与公开 / 私密字段边界。
    package func log(category: String, level: DiagnosticLevel, message: String, fields: [DiagnosticEntry]) {
        emitDiagnostic(
            category: category,
            level: Self.mapLevel(level),
            message: message,
            fields: fields.map(Self.mapEntry)
        )
    }
}

// MARK: - DiagnosticsPortSinkBridge

/// 将 Rust `FfiDiagnosticsSink` 回调桥接至领域层 ``DiagnosticsPort``，供平台日志适配器与测试注入端口复用。
package final class DiagnosticsPortSinkBridge: FfiDiagnosticsSink {
    /// 实际接收结构化日志的宿主诊断端口。
    private let port: any DiagnosticsPort

    /// 使用指定的诊断端口构造 FFI 日志接收端。
    ///
    /// - Parameter port: 负责输出或记录日志的目标端口。
    package init(_ port: any DiagnosticsPort) {
        self.port = port
    }

    /// 接收 Rust 侧汇总的结构化诊断日志并转发给目标诊断端口。
    package func log(
        category: String,
        level: FfiDiagnosticLevel,
        message: String,
        fields: [FfiDiagnosticEntry]
    ) {
        port.log(
            category: category,
            level: Self.mapLevel(level),
            message: message,
            fields: fields.map(Self.mapEntry)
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

extension DiagnosticsPortSinkBridge {
    /// 将 Rust FFI 日志级别映射回领域日志级别。
    private static func mapLevel(_ level: FfiDiagnosticLevel) -> DiagnosticLevel {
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
    private static func mapEntry(_ entry: FfiDiagnosticEntry) -> DiagnosticEntry {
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
