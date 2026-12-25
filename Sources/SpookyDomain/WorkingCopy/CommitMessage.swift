import Foundation
import SpookyCoreBindings

// MARK: - CommitMessage

/// 提交信息的文本规则：拼接、注释行与按字数折行；结果统一为 NFC。
public enum CommitMessage {
    /// 标题与正文拼成 Git 接受的信息，正文与标题之间空一行。
    public static func text(subject: String, body: String) -> String {
        ffiFormatCommitMessage(subject: subject, body: body)
    }

    /// 把完整信息拆回标题与正文：第一行是标题，其余去掉首尾空行后是正文。
    public static func parts(of message: String) -> (subject: String, body: String) {
        guard message.utf8.contains(0x0A) else {
            return (message, "")
        }

        let draft = ffiSplitCommitMessage(message: message)
        return (draft.subject, draft.body)
    }

    /// 把写进标题的多行文字分到标题与正文：开头的空行之后第一行是标题，其余去掉首尾空行后接到已有正文后面，
    /// 已有正文时另起一行；CRLF 等各种换行都算换行，接上去的内容里一律写成 `\n`。
    ///
    /// - Parameters:
    ///   - text: 写进标题的文字。
    ///   - body: 已有的正文。
    /// - Returns: 写进标题的那一行，与接上其余内容之后的正文。
    public static func parts(ofMultiline text: String, appendingTo body: String) -> (subject: String, body: String) {
        let lines = text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).drop(while: \.isEmpty)
        let (subject, rest) = parts(of: lines.joined(separator: "\n"))

        guard !rest.isEmpty else {
            return (subject, body)
        }

        return (subject, body.isEmpty ? rest : body + "\n" + rest)
    }

    /// 是否有以注释前缀开头的行；前缀为 nil 时没有注释行。
    public static func hasComments(_ message: String, prefix: String?) -> Bool {
        guard let prefix else {
            return false
        }

        guard !prefix.isEmpty else {
            return true
        }

        guard containsUTF8Prefix(message, prefix: prefix) else {
            return false
        }

        return ffiHasCommitComments(message: message, prefix: prefix)
    }

    /// 去掉以注释前缀开头的整行，与 Git 的 strip 清理使用同一判定：前缀必须位于行首。
    public static func removingComments(_ message: String, prefix: String?) -> String {
        guard let prefix else {
            return message
        }

        if !prefix.isEmpty, !containsUTF8Prefix(message, prefix: prefix) {
            return message
        }

        return ffiRemovingCommitComments(message: message, prefix: prefix)
    }

    /// 把单个段落在空格处断开，使每行不超过上限；比上限还长的单词独占一行，不从中间截断。
    ///
    /// - Parameters:
    ///   - paragraph: 不含换行的一行文字。
    ///   - limit: 每行字数上限，按字符计。
    public static func wrapped(_ paragraph: String, limit: Int) -> String {
        guard limit > 0, paragraph.count > limit else {
            return paragraph
        }

        var lines: [String] = []
        var current: String?

        // 只把作为分隔的那个空格换成换行；行首缩进只由空格组成，继续留在第一行。
        for word in paragraph.split(separator: " ", omittingEmptySubsequences: false) {
            guard let line = current else {
                current = String(word)
                continue
            }

            if !line.trimmingCharacters(in: .whitespaces).isEmpty, line.count + 1 + word.count > limit {
                lines.append(line)
                current = String(word)
            } else {
                current = line + " " + word
            }
        }

        lines.append(current ?? "")
        return lines.joined(separator: "\n").precomposedStringWithCanonicalMapping
    }

    /// 硬折行模式下提交的正文：每个超长的段落按上限断行。
    public static func hardWrapped(_ body: String, limit: Int) -> String {
        body.split(separator: "\n", omittingEmptySubsequences: false)
            .map { wrapped(String($0), limit: limit) }
            .joined(separator: "\n")
    }
}

// MARK: - Private

extension CommitMessage {
    /// 检查文本的 UTF-8 字节序列是否包含指定前缀字节，作为行首注释匹配的快速必要条件。
    private static func containsUTF8Prefix(_ message: String, prefix: String) -> Bool {
        let messageUTF8 = message.utf8
        let prefixUTF8 = prefix.utf8

        guard let firstByte = prefixUTF8.first else {
            return true
        }

        if prefixUTF8.count == 1 {
            return messageUTF8.contains(firstByte)
        }

        var index = messageUTF8.startIndex

        while let match = messageUTF8[index...].firstIndex(of: firstByte) {
            if messageUTF8[match...].starts(with: prefixUTF8) {
                return true
            }

            index = messageUTF8.index(after: match)
        }

        return false
    }
}
