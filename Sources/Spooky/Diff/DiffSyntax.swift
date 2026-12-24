import Foundation
import SpookyDomain

// MARK: - DiffSyntax

/// 一个文件 Diff 两侧全文的语法片段，按行号取用：删除行取旧版，上下文与新增行取新版。
///
/// 块注释、多行字符串跨越 Diff 的块边界，所以着色基于两侧全文，而不是只看显示出的几行。
struct DiffSyntax: Sendable, Equatable {
    /// 旧版每行的片段，下标为行号减一。
    let old: [[SyntaxSpan]]

    /// 新版每行的片段。
    let new: [[SyntaxSpan]]

    /// 显示的 Diff 能否着色：二进制与两侧路径都明确对应纯文本的文件不着色，其余取全文后识别。
    static func mayColor(_ diff: RepositoryDiff, oldPath: String, newPath: String) -> Bool {
        guard let file = diff.files.first else {
            return false
        }

        return SyntaxHighlighter.mayColorDiff(isBinary: file.isBinary, oldPath: oldPath, newPath: newPath)
    }

    /// 显示的 Diff 已经包含两侧全文：显示整个文件，或整份文件新增、删除。
    static func isEntireFile(_ diff: RepositoryDiff, options: DiffOptions) -> Bool {
        guard let file = diff.files.first, diff.files.count == 1 else {
            return false
        }

        return (options.showsEntireFile && !options.ignoresWhitespace)
            || file.addedMode != nil
            || file.deletedMode != nil
    }

    /// 从整文件上下文的 Diff 重建两侧全文再并行着色，两侧按各自的路径识别语言。
    ///
    /// - Parameters:
    ///   - full: 包含两侧全文上下文的 Diff。
    ///   - oldPath: 旧版文件路径。
    ///   - newPath: 新版文件路径。
    ///   - scope: 可选视图作用域标识，用于同作用域新请求非阻塞抢占旧任务。
    ///   - fingerprint: 快照指纹，供 Rust 协调器执行 LRU 去重。
    /// - Returns: 两侧都识别不了语言时为空，调用方按纯文本显示。
    @concurrent
    static func make(
        from full: RepositoryDiff,
        oldPath: String,
        newPath: String,
        scope: String? = nil,
        fingerprint: Data = Data()
    ) async -> Self? {
        guard let file = full.files.first, !file.isBinary else {
            return nil
        }

        var oldLines: [Int: String] = [:]
        var newLines: [Int: String] = [:]

        // 删除行只属于旧版，新增行只属于新版，上下文两侧都有
        for line in file.hunks.flatMap(\.lines) {
            let text = String(decoding: line.content, as: UTF8.self)

            if line.prefix != 43, let number = line.oldNumber {
                oldLines[number] = text
            }

            if line.prefix != 45, let number = line.newNumber {
                newLines[number] = text
            }
        }

        let oldText = joined(oldLines)
        let newText = joined(newLines)

        guard
            let result = await SyntaxHighlighter.highlightDiff(
                oldPath: oldPath,
                oldText: oldText,
                newPath: newPath,
                newText: newText,
                scope: scope,
                fingerprint: fingerprint
            )
        else { return nil }

        return Self(old: result.old, new: result.new)
    }

    /// 按行号拼回全文，缺失的行留空，行号与原文保持一致。
    private static func joined(_ lines: [Int: String]) -> String {
        guard let last = lines.keys.max(), last > 0 else {
            return ""
        }

        return (1 ... last)
            .map { lines[$0] ?? "" }
            .joined(separator: "\n")
    }

    /// 一行 Diff 的片段；行号超出全文时没有片段。
    func spans(for line: DiffLine) -> [SyntaxSpan]? {
        let (lines, number) = line.prefix == 45 ? (old, line.oldNumber) : (new, line.newNumber)

        guard let number, lines.indices.contains(number - 1) else {
            return nil
        }

        return lines[number - 1]
    }
}
