// MARK: - DiagnosticLevel

/// 结构化诊断日志的严重级别。
package enum DiagnosticLevel: String, Sendable {
    /// 调试级内部细节。
    case debug

    /// 常规生命周期与状态切换信息。
    case info

    /// 需要留意的非致命状态。
    case notice

    /// 操作或传输失败。
    case error
}

// MARK: - DiagnosticField

/// 诊断日志字段的隐私级别：公开字段原样输出，私密字段由宿主按脱敏策略处理。
package enum DiagnosticField: Sendable, Equatable {
    /// 退出码、错误类别、状态名、子命令名等非用户数据。
    case `public`(String)

    /// 仓库路径、主机别名等用户数据。
    case `private`(String)
}

// MARK: - DiagnosticEntry

/// 诊断日志中的一条具名字段。
package struct DiagnosticEntry: Sendable, Equatable {
    /// 字段名称。
    package let label: String

    /// 带隐私标记的字段值。
    package let value: DiagnosticField

    /// 创建具名诊断字段。
    package init(_ label: String, _ value: DiagnosticField) {
        self.label = label
        self.value = value
    }
}

// MARK: - DiagnosticsPort

/// 核心层使用的结构化诊断日志端口，由各平台适配层落到原生日志系统。
package protocol DiagnosticsPort: Sendable {
    /// 按类别和级别记录一条结构化诊断消息。
    func log(category: String, level: DiagnosticLevel, message: String, fields: [DiagnosticEntry])
}

// MARK: - NoopDiagnostics

/// 不输出日志的空实现，供无头核心引擎默认配置与单元测试使用。
package struct NoopDiagnostics: DiagnosticsPort {
    /// 创建空诊断端口。
    package init() { }

    /// 忽略日志条目。
    package func log(category _: String, level _: DiagnosticLevel, message _: String, fields _: [DiagnosticEntry]) { }
}
