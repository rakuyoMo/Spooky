import Foundation

/// 本机路径保留输入文本，路径等价性由宿主平台决定。
public struct LocalPath: Sendable {
    /// 本机文件系统可采用的比较规则。
    public enum Equivalence: Sendable {
        /// macOS 对 Unicode 规范等价的路径使用同一身份。
        case canonicalUnicode

        /// Windows 文件名默认忽略大小写。
        case caseInsensitive

        /// Linux 按路径的原始字节区分。
        case utf8
    }

    /// 本机路径的原始文本。
    public let value: String

    /// Windows 盘符后的斜杠或反斜杠表示绝对路径。
    public var hasDriveRoot: Bool {
        let bytes = Array(value.utf8.prefix(3))
        guard bytes.count == 3 else { return false }

        return ((65 ... 90).contains(bytes[0]) || (97 ... 122).contains(bytes[0]))
            && bytes[1] == 58 && (bytes[2] == 47 || bytes[2] == 92)
    }

    /// 文件名保留路径里的字节；Unix 上的反斜杠属于文件名。
    package var name: String {
        if hasDriveRoot {
            return value.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? value
        }

        return value.split(separator: "/").last.map(String.init) ?? value
    }

    /// 包装本机提供的路径文本。
    public init(_ value: String) {
        self.value = value
    }

    /// 用调用方指定的平台规则比较两条本机路径。
    public func matches(_ other: Self, using equivalence: Equivalence) -> Bool {
        switch equivalence {
        case .canonicalUnicode: value == other.value
        case .caseInsensitive: value.caseInsensitiveCompare(other.value) == .orderedSame
        case .utf8: value.utf8.elementsEqual(other.value.utf8)
        }
    }
}
