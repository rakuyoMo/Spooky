import Foundation
import SpookyCoreBindings

// MARK: - TreeEntry

/// 某个版本的树中的一个条目：普通文件、可执行文件、符号链接、子模块或目录。
public struct TreeEntry: Sendable, Equatable {
    /// 六位八进制模式，如 `100644`、`120000`、`160000`、`040000`。
    public let mode: String

    /// 对象类型：文件为 `blob`，子模块为 `commit`，目录为 `tree`。
    public let type: String

    /// 对象哈希，长度随仓库的哈希算法变化。
    public let objectID: String

    /// 仓库内的相对路径，保留树中存储的 Unicode 形式。
    public let path: String

    /// 子模块条目没有可读取的文件内容。
    public var isSubmodule: Bool { type == "commit" }

    /// 目录条目，只在逐层列出树时出现。
    public var isDirectory: Bool { type == "tree" }

    /// 转换为 Rust FFI 树条目结构。
    package var ffiValue: FfiTreeEntry {
        FfiTreeEntry(
            mode: mode,
            entryType: type,

            // swiftformat:disable:next acronyms
            objectId: objectID,
            path: path
        )
    }

    /// 创建树条目。
    package init(mode: String, type: String, objectID: String, path: String) {
        self.mode = mode
        self.type = type
        self.objectID = objectID
        self.path = path
    }

    /// 从 Rust FFI 树条目结构构造领域模型。
    package init(ffi: FfiTreeEntry) {
        self.init(
            mode: ffi.mode,
            type: ffi.entryType,

            // swiftformat:disable:next acronyms
            objectID: ffi.objectId,
            path: ffi.path
        )
    }

    /// 经 Rust 核心解析 `ls-tree -z` 的输出：每条记录形如 “模式 类型 哈希\t路径”，以 NUL 结尾。
    package static func parse(_ data: Data) throws -> [Self] {
        do {
            return try fileViewsParseTreeEntries(data: data).map(Self.init(ffi:))
        } catch {
            throw RustErrorMapping.mapHistoryError(error)
        }
    }
}

// MARK: - FileHistoryFilter

/// 文件历史的筛选条件：搜索框按范围匹配作者、提交人或版本；空条件表示全部历史。
public struct FileHistoryFilter: Sendable, Equatable {
    /// 搜索框的匹配范围。
    public enum Scope: String, Sendable, CaseIterable {
        /// 提交说明，忽略大小写的字面匹配。
        case message

        /// 提交哈希或其它版本表达式，只显示该版本上最近一次修改此文件的提交。
        case hash

        /// 作者的姓名或邮箱，忽略大小写的字面匹配。
        case author

        /// 提交人的姓名或邮箱，忽略大小写的字面匹配。
        case committer

        /// 转换为 Rust FFI 文件历史匹配范围枚举。
        fileprivate var ffiValue: FfiFileHistoryFilterScope {
            switch self {
            case .message:
                .message

            case .hash:
                .hash

            case .author:
                .author

            case .committer:
                .committer
            }
        }
    }

    /// 搜索框的匹配范围。
    public var scope: Scope

    /// 搜索框的内容，首尾空白不参与匹配。
    public var text: String

    /// 去掉首尾空白后的搜索内容。
    public var trimmedText: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    /// 转换为 Rust FFI 文件历史筛选条件记录。
    package var ffiValue: FfiFileHistoryFilter {
        FfiFileHistoryFilter(scope: scope.ffiValue, text: text)
    }

    /// 创建筛选条件，默认不过滤。
    public init(scope: Scope = .message, text: String = "") {
        self.scope = scope
        self.text = text
    }
}

// MARK: - FileContributor

/// 某个文件、整个仓库或一段比较范围里的一位作者及其提交数。
public struct FileContributor: Sendable, Equatable {
    /// 作者姓名，经过仓库的 `.mailmap` 合并。
    public let name: String

    /// 作者邮箱。
    public let email: String

    /// 这位作者的提交数。
    public let commitCount: Int

    /// 创建贡献者记录。
    package init(name: String, email: String, commitCount: Int) {
        self.name = name
        self.email = email
        self.commitCount = commitCount
    }

    /// 从 Rust FFI 贡献者结构构造模型。
    package init(ffi: FfiFileContributor) {
        self.init(
            name: ffi.name,
            email: ffi.email,
            commitCount: Int(ffi.commitCount)
        )
    }

    /// 经 Rust 核心解析 `shortlog -s -e` 的输出：每行形如 “提交数\t姓名 <邮箱>”。
    package static func parse(_ data: Data) throws -> [Self] {
        do {
            return try fileViewsParseFileContributors(data: data).map(Self.init(ffi:))
        } catch {
            throw RustErrorMapping.mapHistoryError(error)
        }
    }
}

// MARK: - RepositoryContributors

/// 整个仓库的作者与提交人，各按在历史里第一次出现的顺序（从新到旧）排列，同名不同邮箱各算一人；供搜索框补全。
public struct RepositoryContributors: Sendable, Equatable {
    /// 作者，经过仓库的 `.mailmap` 合并。
    public let authors: [FileContributor]

    /// 提交人，经过仓库的 `.mailmap` 合并。
    public let committers: [FileContributor]

    /// 创建贡献者数据。
    public init(authors: [FileContributor] = [], committers: [FileContributor] = []) {
        self.authors = authors
        self.committers = committers
    }

    /// 从 Rust FFI 仓库贡献者列表构造模型。
    package init(ffi: FfiRepositoryContributors) {
        self.init(
            authors: ffi.authors.map(FileContributor.init(ffi:)),
            committers: ffi.committers.map(FileContributor.init(ffi:))
        )
    }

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
