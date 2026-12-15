import Foundation
import SpookyCoreBindings

// MARK: - PatchPreimage

/// 补丁里一个文件的前像：生成补丁时该文件的对象哈希，应用前据此核对文件是否还是那个版本
package struct PatchPreimage: Sendable, Equatable {
    /// 应用前的文件路径，相对仓库根目录；重命名与复制取原路径
    package let path: String

    /// `index` 行记录的前像哈希，可能是缩写
    package let hash: String

    /// 记录应用补丁之前的文件路径与对象哈希。
    package init(path: String, hash: String) {
        self.path = path
        self.hash = hash
    }
}

extension PatchPreimage {
    /// 从 git 风格补丁的文件头读取前像
    ///
    /// 只读取 `diff --git` 与第一个块头之间的文件头，块内以 `---` 开头的删除行不会被误当作路径。
    /// 新增文件、子模块与没有 `index` 行或文本路径的段没有可核对的前像，不列出。
    package static func preimages(in patch: Data) -> [PatchPreimage] {
        SpookyCoreBindings.patchPreimages(patch: patch).map {
            PatchPreimage(path: $0.path, hash: $0.hash)
        }
    }

    /// 反转义 Git 的 C 风格引号路径，八进制转义按原始字节拼回 UTF-8；格式不完整时为 nil
    /// `requiresEnd` 用于必须在闭引号处结束的扩展头字段。
    package static func unquoted(_ value: String, requiresEnd: Bool = false) -> String? {
        SpookyCoreBindings.patchUnquoted(value: value, requiresEnd: requiresEnd)
    }
}
