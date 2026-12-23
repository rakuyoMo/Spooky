import Foundation
import SpookyCoreBindings

// MARK: - SSHHostAlias

/// SSH 配置里的一个主机别名：`Host` 行的名称，与这一段里的地址、用户名、端口和私钥路径。
///
/// 选项为空字符串时，这一段里没有对应的那一行。
public struct SSHHostAlias: Equatable, Sendable {
    /// 别名的字段。
    public enum Field: Sendable {
        /// `Host` 行的名称。
        case alias

        /// 服务器的地址。
        case hostName

        /// 登录的用户名。
        case user

        /// SSH 端口。
        case port

        /// 私钥的路径。
        case identityFile

        /// 从 Rust FFI 校验字段映射回领域层字段枚举。
        fileprivate init(ffi: FfiSshHostField) {
            switch ffi {
            case .alias: self = .alias

            case .hostName: self = .hostName

            case .user: self = .user

            case .port: self = .port

            case .identityFile: self = .identityFile
            }
        }
    }

    /// `Host` 行的名称。
    public var alias: String

    /// `HostName` 的值：服务器的地址。
    public var hostName: String

    /// `User` 的值：登录的用户名。
    public var user: String

    /// `Port` 的值：SSH 端口。
    public var port: String

    /// `IdentityFile` 的值：私钥的路径。
    public var identityFile: String

    /// 第一个值不能写进配置的字段；都能写时为 nil。
    ///
    /// - 别名：能交给 SSH 连接，在 `Host` 行里是一个名称而不是通配符
    /// - 地址与用户名：不含空白
    /// - 端口：1–65535 的整数；写错的端口会让 SSH 拒绝整份配置
    /// - 私钥路径：可以含空格，不含换行等控制字符
    public var invalidField: Field? {
        sshHostAliasInvalidField(alias: ffiValue).map(Field.init(ffi:))
    }

    /// 转为 Rust UniFFI 导出的记录类型。
    package var ffiValue: FfiSshHostAlias {
        FfiSshHostAlias(
            alias: alias,
            hostName: hostName,
            user: user,
            port: port,
            identityFile: identityFile
        )
    }

    /// 创建别名。
    ///
    /// - Parameters:
    ///   - alias: `Host` 行的名称。
    ///   - hostName: 服务器的地址。
    ///   - user: 登录的用户名。
    ///   - port: SSH 端口。
    ///   - identityFile: 私钥的路径。
    public init(
        alias: String,
        hostName: String = "",
        user: String = "",
        port: String = "",
        identityFile: String = ""
    ) {
        self.alias = alias
        self.hostName = hostName
        self.user = user
        self.port = port
        self.identityFile = identityFile
    }

    /// 从 Rust UniFFI 导出的别名记录还原领域模型。
    package init(ffi: FfiSshHostAlias) {
        self.init(
            alias: ffi.alias,
            hostName: ffi.hostName,
            user: ffi.user,
            port: ffi.port,
            identityFile: ffi.identityFile
        )
    }
}

// MARK: SSHHostAlias + Rules

extension SSHHostAlias {
    /// 名称能否作为主机别名交给 SSH 连接：不为空，不以 `-` 开头，不含空白、`@`、`:`、`/` 与 NUL。
    ///
    /// 单引号属于合法数据；选项、用户和端口不在别名中拆解。
    package static func isConnectable(_ name: String) -> Bool {
        sshHostAliasIsConnectable(name: name)
    }

    /// `Host` 行里的这个名称是否是模式：带通配符 `*`、`?`，或以表示排除的 `!` 开头。
    package static func isPattern(_ name: String) -> Bool {
        sshHostAliasIsPattern(name: name)
    }
}

// MARK: - SSHConfigFile

/// SSH 配置文件的全文，以及其中主机别名的增删改。
///
/// 修改只动涉及的那几行：别名只换 `Host` 行里的名称，选项只换它那一行的值；
/// 其它主机、注释、空行与这一段里别的选项逐字保留。
public struct SSHConfigFile: Equatable, Sendable {
    /// 文件的全文。
    public private(set) var text: String

    /// 能在设置里管理的别名，按文件里的先后：`Host` 行只有一个名称、这个名称不是模式的段。
    ///
    /// 几个名称共用的段、带通配符的段与 `Match` 段不在其中，修改时原样保留。
    /// 同一个选项在段里出现几次时取第一行：地址、用户名与端口 SSH 生效的就是它；私钥路径后面的几行 SSH 也会用，修改时原样保留。
    public var aliases: [SSHHostAlias] {
        sshConfigAliases(text: text).map(SSHHostAlias.init(ffi:))
    }

    /// 以全文创建配置。
    ///
    /// - Parameter text: 文件的全文，默认是空文件。
    public init(text: String = "") {
        self.text = text
    }

    /// 文件里有没有 `Host` 行用了这个名称，几个名称共用的 `Host` 行也算。
    ///
    /// - Parameters:
    ///   - name: 要查的名称。
    ///   - index: 编辑中的别名在 `aliases` 里的位置，不和它自己比较；新增时为 nil。
    public func containsHost(named name: String, except index: Int? = nil) -> Bool {
        sshConfigContainsHost(
            text: text,
            name: name,
            except: index.flatMap { UInt64(exactly: $0) }
        )
    }

    /// 加一个别名，只写有值的选项，与前后的内容各隔一个空行。
    ///
    /// SSH 的每个选项取先读到的值：新的一段写在第一个适用于多个主机的段之前，那一段的值不会盖过它；
    /// 紧贴在那一段上方的注释留给那一段。没有这样的段时写在文件末尾。
    ///
    /// - Parameter alias: 要添加的别名。
    /// - Returns: 新别名在 `aliases` 里的位置。
    @discardableResult
    public mutating func add(_ alias: SSHHostAlias) -> Int {
        let result = sshConfigAdd(text: text, alias: alias.ffiValue)
        text = result.text

        return Int(result.index)
    }

    /// 修改一个别名：名称只换 `Host` 行里的那一个词，选项各自只改自己那一行。
    ///
    /// 选项已有这一行时只换它的值，行里的缩进、写法与行尾注释照旧；值没变的行不动。
    /// 没有这一行时按地址、用户名、端口、私钥路径的先后插入，缩进与段里已有的配置相同；新值为空时删掉这一行。
    ///
    /// - Parameters:
    ///   - index: 别名在 `aliases` 里的位置；超出范围时不改动。
    ///   - alias: 新的值。
    public mutating func replace(at index: Int, with alias: SSHHostAlias) {
        guard let mappedIndex = UInt64(exactly: index) else {
            return
        }

        text = sshConfigReplace(text: text, index: mappedIndex, alias: alias.ffiValue)
    }

    /// 删除一个别名：从 `Host` 行到这一段最后一条配置，之间的注释一并删掉；段前与段后的注释留下。
    ///
    /// - Parameter index: 别名在 `aliases` 里的位置；超出范围时不改动。
    public mutating func remove(at index: Int) {
        guard let mappedIndex = UInt64(exactly: index) else {
            return
        }

        text = sshConfigRemove(text: text, index: mappedIndex)
    }
}
