import Foundation
import SpookyCoreBindings

// MARK: - DiagnosticRedactor

/// 诊断报告与崩溃报告离开本机之前的脱敏：主目录与用户名、邮箱、地址里的账号口令、令牌与 IP 地址换成占位文字。
public enum DiagnosticRedactor {
    /// 脱敏后的文字；由调用方显式传入当前用户的主目录与用户名，避免核心层直接隐式读取宿主机信息。
    ///
    /// - Parameters:
    ///   - text: 原文。
    ///   - home: 当前用户的主目录，换成 `~`。
    ///   - userName: 当前用户的短名，单独出现时换成占位文字。
    public static func redact(
        _ text: String,
        home: String = NSHomeDirectory(),
        userName: String = NSUserName()
    ) -> String {
        foundationRedactDiagnostic(text: text, home: home, userName: userName)
    }
}
