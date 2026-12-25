import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - TreeEntry + Parsing

extension TreeEntry {
    /// 经 Rust 核心解析 `ls-tree -z` 的输出：每条记录形如 “模式 类型 哈希\t路径”，以 NUL 结尾。
    package static func parse(_ data: Data) throws -> [Self] {
        do {
            return try fileViewsParseTreeEntries(data: data).map(Self.init(ffi:))
        } catch {
            throw RustErrorMapping.mapHistoryError(error)
        }
    }
}

// MARK: - FileContributor + Parsing

extension FileContributor {
    /// 经 Rust 核心解析 `shortlog -s -e` 的输出：每行形如 “提交数\t姓名 <邮箱>”。
    package static func parse(_ data: Data) throws -> [Self] {
        do {
            return try fileViewsParseFileContributors(data: data).map(Self.init(ffi:))
        } catch {
            throw RustErrorMapping.mapHistoryError(error)
        }
    }
}

// MARK: - RepositoryContributors + Parsing

extension RepositoryContributors {
    /// 经 Rust 核心解析 `log -z --format=%aN%x00%aE%x00%cN%x00%cE` 的输出：每个提交四个以 NUL 结尾的字段。
    package static func parse(_ data: Data) throws -> Self {
        let ffi: FfiRepositoryContributors

        do {
            ffi = try fileViewsParseRepositoryContributors(data: data)
        } catch {
            throw RustErrorMapping.mapHistoryError(error)
        }

        return Self(ffi: ffi)
    }
}
