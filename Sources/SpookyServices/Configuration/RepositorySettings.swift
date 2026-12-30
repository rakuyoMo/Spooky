import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RuleFile

/// 一份规则文件：仓库所在机器上的绝对路径，以及去掉空行与注释后的规则。
public struct RuleFile: Sendable, Equatable {
    /// 文件的绝对路径；文件不存在时同样给出将要创建的位置。
    public let path: String

    /// 文件是否存在。
    public let exists: Bool

    /// 文件里的规则，按文件中的顺序。
    public let patterns: [String]

    /// 构造规则文件快照。
    package init(path: String, exists: Bool, patterns: [String]) {
        self.path = path
        self.exists = exists
        self.patterns = patterns
    }

    /// 从 Rust FFI 规则文件结构构造。
    fileprivate init(ffiRuleFile: FfiRuleFile) {
        path = ffiRuleFile.path
        exists = ffiRuleFile.exists
        patterns = ffiRuleFile.patterns
    }
}

// MARK: - RepositorySettings

/// 仓库设置页读取的内容：仓库本地配置里的签名，以及忽略、排除与 LFS 跟踪规则。
///
/// 配置值只取仓库本地配置（`--local`），没有写在本仓库的为 nil，表示沿用全局设置。
public struct RepositorySettings: Sendable, Equatable {
    /// 仓库本地配置里的键。
    public enum Key {
        /// 是否签名提交。
        public static let signsCommits = "commit.gpgsign"

        /// 签名密钥。
        public static let signingKey = "user.signingkey"

        /// 签名格式，选签名密钥时随之写入；设置页不读取它。
        public static let signingFormat = "gpg.format"

        /// SSH 签名校验用的 allowed signers 文件。
        public static let allowedSignersFile = "gpg.ssh.allowedsignersfile"

        /// 读取的键名正则；`--get-regexp` 匹配的是 Git 规范化后的小写键名。
        package static let pattern = "^(commit\\.gpgsign|user\\.signingkey|gpg\\.ssh\\.allowedsignersfile)$"
    }

    /// 本仓库是否签名提交。
    public var signsCommits: Bool?

    /// 本仓库的签名密钥。
    public var signingKey: String?

    /// 本仓库的 allowed signers 文件。
    public var allowedSignersFile: String?

    /// 仓库根目录的 `.gitignore`。
    public var ignore: RuleFile

    /// git 目录下的 `info/exclude`。
    public var exclude: RuleFile

    /// 仓库根目录 `.gitattributes` 里交给 Git LFS 的规则。
    public var lfs: RuleFile

    /// 构造仓库设置快照。
    package init(
        signsCommits: Bool?,
        signingKey: String?,
        allowedSignersFile: String?,
        ignore: RuleFile,
        exclude: RuleFile,
        lfs: RuleFile
    ) {
        self.signsCommits = signsCommits
        self.signingKey = signingKey
        self.allowedSignersFile = allowedSignersFile
        self.ignore = ignore
        self.exclude = exclude
        self.lfs = lfs
    }

    /// 从 Rust FFI 仓库设置结构构造。
    fileprivate init(ffiSettings: FfiRepositorySettings) {
        signsCommits = ffiSettings.signsCommits
        signingKey = ffiSettings.signingKey
        allowedSignersFile = ffiSettings.allowedSignersFile
        ignore = RuleFile(ffiRuleFile: ffiSettings.ignore)
        exclude = RuleFile(ffiRuleFile: ffiSettings.exclude)
        lfs = RuleFile(ffiRuleFile: ffiSettings.lfs)
    }

    /// 解析 `config -z --local --get-regexp` 的输出。
    package static func configuration(_ data: Data) throws -> [String: String?] {
        try ConfigRecords.parse(data, pattern: Key.pattern, context: "repository config")
    }

    /// 规则文件里的规则：去掉首尾空白，跳过空行与 `#` 开头的注释。
    package static func patterns(in data: Data?) -> [String] {
        configParseRulePatterns(data: data)
    }

    /// `.gitattributes` 里设置了 `filter=lfs` 的规则，只取路径模式。
    package static func lfsPatterns(in data: Data?) -> [String] {
        configParseLfsPatterns(data: data)
    }
}

// MARK: - Reading and Writing

extension GitRunner {
    /// 读取仓库设置；配置与三份规则文件经同一条连接读取，文件不存在时规则为空。
    public func repositorySettings() async throws -> RepositorySettings {
        try await remote?.requireBundledWrapper()

        do {
            let ffiSettings = try await withRustCancellation { token in
                try await configReadRepositorySettings(runner: ffi, cancelToken: token)
            }

            return RepositorySettings(ffiSettings: ffiSettings)
        } catch {
            throw RustErrorMapping.mapConfigurationError(error)
        }
    }

    /// 写入或删除仓库本地配置的一项；删除没有设置的键不算失败。
    ///
    /// - Parameters:
    ///   - key: 配置键。
    ///   - value: 新值；nil 表示删除，此后沿用全局设置。
    public func setLocalConfig(_ key: String, to value: String?) async throws {
        try await remote?.requireBundledWrapper()

        do {
            try await withRustCancellation { token in
                try await configSetLocal(
                    runner: ffi,
                    key: key,
                    value: value,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapConfigurationError(error)
        }
    }

    /// 在同一写事务中批量写入或删除仓库本地配置项；中途失败时自动回滚先前改写的键。
    ///
    /// - Parameter entries: 配置键与新值；值为 nil 表示删除，此后沿用全局设置。
    public func setLocalConfig(_ entries: [(key: String, value: String?)]) async throws {
        try await remote?.requireBundledWrapper()

        let ffiEntries = entries.map { FfiConfigEntry(key: $0.key, value: $0.value) }

        do {
            try await withRustCancellation { token in
                try await configSetLocalEntries(
                    runner: ffi,
                    entries: ffiEntries,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapConfigurationError(error)
        }
    }
}
