import Foundation
import SpookyCoreBindings

// MARK: - SyntaxHighlightCoordinator

/// 跨平台语法识别与着色协调器：封装 Rust `FfiSyntaxHighlightCoordinator`，提供语言探测、开关短路、指纹去重与任务取消桥接。
public struct SyntaxHighlightCoordinator: Sendable {
    /// 路径识别的结果；明确的纯文本与需要全文判断的未知类型分开。
    public enum PathLanguage: Equatable, Sendable {
        /// 已知语言的规范名。
        case language(String)

        /// 明确对应纯文本，不按内容识别。
        case plaintext

        /// 文件名与扩展名都无法识别。
        case unknown
    }

    /// 进程内共享的语法着色协调器实例。
    public static let shared = Self()

    /// 纯文本语言名。
    public static let plaintext = "plaintext"

    /// 扩展名无法识别时，只对不超过这个字符数的内容按内容识别语言。
    public static let unknownFileLimit = 20_000

    /// 底层 Rust FFI 协调器实例。
    private let ffi: FfiSyntaxHighlightCoordinator

    /// 供跨模块服务层复用进程级语法着色缓存的底层 Rust 协调器句柄。
    package var ffiCoordinator: FfiSyntaxHighlightCoordinator { ffi }

    /// 创建独立的语法着色协调器实例。
    public init() {
        ffi = FfiSyntaxHighlightCoordinator()
    }

    /// 按首行 `#!` 的解释器识别语言，`/usr/bin/env python3` 与 `/bin/bash` 都能对应。
    public static func interpreterLanguage(of content: String) -> String? {
        shared.ffi.interpreterLanguage(content: content)
    }

    /// 判断总开关与 Diff 子开关组合后是否启用语法着色。
    ///
    /// - Parameters:
    ///   - syntaxEnabled: 语法着色总开关。
    ///   - isDiff: 当前是否为 Diff 视图。
    ///   - diffSyntaxEnabled: Diff 语法着色子开关。
    public func effectiveEnabled(
        syntaxEnabled: Bool,
        isDiff: Bool = false,
        diffSyntaxEnabled: Bool = true
    ) -> Bool {
        ffi.effectiveEnabled(
            syntaxEnabled: syntaxEnabled,
            isDiff: isDiff,
            diffSyntaxEnabled: diffSyntaxEnabled
        )
    }

    /// 按语言名或别名查找引擎规范语言名，不区分大小写。
    public func language(named name: String) -> String? {
        ffi.languageNamed(name: name)
    }

    /// 按文本内容自动识别语言规范名；无法识别时返回 nil。
    public func detectLanguage(in text: String) -> String? {
        ffi.detectLanguage(content: text)
    }

    /// 依次按完整文件名、头文件内容、扩展名映射与语言别名识别。
    public func pathLanguage(forPath path: String, content: String? = nil) -> PathLanguage {
        switch ffi.pathLanguage(path: path, content: content) {
        case .language(let name):
            .language(name)

        case .plaintext:
            .plaintext

        case .unknown:
            .unknown
        }
    }

    /// 识别文件的语言；识别不了时返回 nil，调用方按纯文本显示。
    public func language(forPath path: String, content: String?) -> String? {
        ffi.languageForPath(path: path, content: content)
    }

    /// 判断给定 Diff 的两侧路径是否值得进行语法着色。
    public func mayColorDiff(isBinary: Bool, oldPath: String, newPath: String) -> Bool {
        ffi.mayColorDiff(isBinary: isBinary, oldPath: oldPath, newPath: newPath)
    }

    /// 对整段文本异步着色；禁用、超限或任务已取消时返回空数组。
    ///
    /// - Parameters:
    ///   - text: 待着色的文本全文。
    ///   - language: 目标语言名或别名。
    ///   - scope: 可选视图作用域，同作用域新请求会抢占旧任务。
    ///   - fingerprint: 快照指纹；为空时由 Rust 端按内容计算摘要。
    ///   - syntaxEnabled: 语法着色总开关。
    ///   - maxBytes: 可选字节上限。
    public func highlight(
        _ text: String,
        as language: String,
        scope: String? = nil,
        fingerprint: Data = Data(),
        syntaxEnabled: Bool = true,
        maxBytes: Int? = nil
    ) async -> [[SyntaxSpan]] {
        let token = FfiCancelToken()

        if Task.isCancelled {
            token.cancel()
            return []
        }

        let request = FfiSyntaxHighlightRequest(
            scope: scope,
            fingerprint: fingerprint,
            text: text,
            language: language,
            syntaxEnabled: syntaxEnabled,
            maxBytes: maxBytes.map { UInt64(max(0, $0)) }
        )

        // 将 Swift Task 取消同步到 Rust 取消令牌，防止后台继续计算已过期视图
        let blob = await withTaskCancellationHandler {
            await ffi.highlight(request: request, cancel: token)
        } onCancel: {
            token.cancel()
        }

        guard !Task.isCancelled else {
            return []
        }

        return SyntaxSpan.decodeLines(from: blob)
    }

    /// 对 Diff 双侧全文异步并行着色；两侧均不可着色、禁用或任务已取消时返回 nil。
    ///
    /// - Parameters:
    ///   - oldPath: 旧版文件路径。
    ///   - oldText: 旧版文件全文。
    ///   - newPath: 新版文件路径。
    ///   - newText: 新版文件全文。
    ///   - scope: 可选视图作用域，同作用域新请求会抢占旧任务。
    ///   - fingerprint: 快照指纹；为空时由 Rust 端按双侧内容计算摘要。
    ///   - syntaxEnabled: 语法着色总开关。
    ///   - diffSyntaxEnabled: Diff 语法着色子开关。
    ///   - maxBytes: 可选单侧字节上限。
    public func highlightDiff(
        oldPath: String,
        oldText: String,
        newPath: String,
        newText: String,
        scope: String? = nil,
        fingerprint: Data = Data(),
        syntaxEnabled: Bool = true,
        diffSyntaxEnabled: Bool = true,
        maxBytes: Int? = nil
    ) async -> (old: [[SyntaxSpan]], new: [[SyntaxSpan]])? {
        let token = FfiCancelToken()

        if Task.isCancelled {
            token.cancel()
            return nil
        }

        let request = FfiDiffSyntaxHighlightRequest(
            scope: scope,
            fingerprint: fingerprint,
            oldPath: oldPath,
            oldText: oldText,
            newPath: newPath,
            newText: newText,
            syntaxEnabled: syntaxEnabled,
            diffSyntaxEnabled: diffSyntaxEnabled,
            maxBytes: maxBytes.map { UInt64(max(0, $0)) }
        )

        // 将 Swift Task 取消同步到 Rust 取消令牌，确保旧任务及时中止
        let result = await withTaskCancellationHandler {
            await ffi.highlightDiff(request: request, cancel: token)
        } onCancel: {
            token.cancel()
        }

        guard !Task.isCancelled, let result else {
            return nil
        }

        return (
            old: SyntaxSpan.decodeLines(from: result.oldSpansBlob),
            new: SyntaxSpan.decodeLines(from: result.newSpansBlob)
        )
    }
}
