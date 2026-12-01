import Foundation
import SpookyDomain

// MARK: - FailureLocalizer

/// 表现层错误本地化渲染器：将核心层的纯结构化 ``CoreFailure`` 渲染为当前语言的标题、恢复说明、上下文与可复制原文。
enum FailureLocalizer {
    /// 单个错误原因映射出的本地化文案键组合。
    struct Keys {
        /// 简短名词短语标题键。
        let title: String

        /// 详细原因句子键；标题本身已说明原因时为 nil。
        let cause: String?

        /// 专属恢复说明键；为 nil 时按打开 / 写入 / 刷新场景回退到通用恢复说明。
        let recovery: String?

        /// 是否属于输出超限错误（在说明前附加超限提示段落）。
        let exceededOutputLimit: Bool

        /// 构造本地化文案键组合。
        init(title: String, cause: String? = nil, recovery: String? = nil, exceededOutputLimit: Bool = false) {
            self.title = title
            self.cause = cause
            self.recovery = recovery
            self.exceededOutputLimit = exceededOutputLimit
        }
    }

    /// 渲染供界面弹窗与内嵌错误视图展示的 ``AppFailure``。
    static func localize(_ failure: CoreFailure) -> AppFailure {
        AppFailure(core: failure)
    }

    /// 渲染错误标题。
    static func title(of failure: CoreFailure) -> String {
        AppLocalization.text(keys(for: failure.reason).title)
    }

    /// 渲染错误说明（含可选的同步进度前置说明、原因句子与恢复步骤）。
    static func message(of failure: CoreFailure) -> String {
        let body: String

        // 索引被锁的说明只有一句，已写明怎样恢复，不再接恢复说明
        if case .git(.indexLocked(let lockPath)) = failure.reason {
            body = AppLocalization.text("error.indexLocked", lockPath ?? ".git/index.lock")
        } else {
            let mapped = keys(for: failure.reason)
            let fallbackKey = failure.isOpeningFailure
                ? "error.openHelp"
                : (failure.isWritingFailure ? "error.writeHelp" : "error.refreshHelp")

            let recovery = AppLocalization.text(mapped.recovery ?? fallbackKey)

            let reason = mapped.cause.map { cause in
                AppLocalization.text("failure.reason", AppLocalization.text(cause), recovery)
            } ?? recovery

            body = mapped.exceededOutputLimit
                ? AppLocalization.text("error.outputLimitHelp") + "\n\n" + reason
                : reason
        }

        guard let note = failure.note else {
            return body
        }

        return OperationLocalizer.failureNote(note) + "\n\n" + body
    }

    /// 渲染类别与仓库位置两行上下文说明。
    static func context(of failure: CoreFailure) -> String {
        [
            AppLocalization.text("failure.category", AppLocalization.text("failure.kind." + failure.kind.rawValue)),
            failure.location.map { AppLocalization.text("failure.location", $0.displayPath) },
        ]
        .compactMap { $0 }
        .joined(separator: "\n")
    }

    /// 渲染可复制的原始诊断详情，保留外部工具原始输出。
    static func details(of failure: CoreFailure) -> String {
        switch failure.reason {
        case .workingCopy(.fileDeletion(_, let removedPaths, let underlying)):
            let removed = removedPaths.joined(separator: "\n")
            return removed + "\n\n" + details(of: underlying)

        case .hosting(.rateLimited(let resetAt)):
            let resetLine = resetAt.map { AppLocalization.text("hosting.error.rateLimited.reset", $0.formatted()) }
            let joined = [failure.diagnostic, resetLine]
                .compactMap { $0 }
                .filter { !$0.isEmpty }
                .joined(separator: "\n")

            return joined.isEmpty ? AppLocalization.text("error.noOutput") : joined

        case .stash(.operationFailed(let underlying?)), .stash(.reapplyFailed(let underlying?)):
            return title(of: underlying)

        case .machine(.externalToolNotInstalled(let toolName)):
            return AppLocalization.text("terminal.notInstalled", toolName)

        default:
            let raw = [failure.standardError, failure.standardOutput, failure.diagnostic]
                .compactMap { $0 }
                .filter { !$0.isEmpty }
                .joined(separator: "\n")

            return raw.isEmpty ? AppLocalization.text("error.noOutput") : raw
        }
    }
}
