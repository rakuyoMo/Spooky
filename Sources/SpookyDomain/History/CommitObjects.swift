import Foundation
import SpookyCoreBindings

// MARK: - CommitObjects

/// `cat-file --batch` 读出的提交对象。
package enum CommitObjects {
    /// 经 Rust 核心解析 `cat-file --batch` 的输出：每个对象一行 “哈希 类型 大小”，随后是内容与一个换行；不存在的对象跳过。
    package static func parse(_ data: Data) throws -> [(id: String, content: Data)] {
        do {
            return try historyParseCommitObjects(data: data).map { ($0.id, $0.content) }
        } catch {
            throw RepositoryReadError.fromFfiHistoryError(error)
        }
    }

    /// 提交头部（第一个空行之前）带有签名头。
    package static func hasSignature(_ content: Data) -> Bool {
        historyCommitObjectHasSignature(content: content)
    }
}

// MARK: - TagVerification

/// `verify-tag --raw` 的结果：OpenPGP 为 `[GNUPG:]` 状态行，SSH 为 ssh-keygen 的说明。
package enum TagVerification {
    /// 经 Rust 核心按标准错误的内容归类；没有可识别的签名输出时，退出码为 0 也不当作有效签名。
    package static func parse(_ result: GitCommandResult) -> CommitSignature {
        CommitSignature(ffi: historyParseTagVerification(result: result.ffiResult))
    }
}
