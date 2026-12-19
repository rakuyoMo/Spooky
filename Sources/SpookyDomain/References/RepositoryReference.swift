import Foundation

// MARK: - ReferenceDivergence

/// 相对指定上游的双向提交数量。
public struct ReferenceDivergence: Sendable, Equatable {
    /// 本地独有的提交数。
    public let ahead: Int

    /// 上游独有的提交数。
    public let behind: Int

    /// 创建双向提交数。
    public init(ahead: Int, behind: Int) {
        self.ahead = ahead
        self.behind = behind
    }

}

// MARK: - RepositoryReference

/// 同一次 for-each-ref 快照中的引用。
public struct RepositoryReference: Sendable, Equatable, Identifiable {
    /// 完整引用名，操作不使用有歧义的缩写。
    public let id: String

    /// 已剥离附注标签的目标对象。
    public let objectID: String

    /// 目标对象类型，历史只读取提交。
    public let objectType: String

    /// Git 按 fetch refspec 换算出的上游引用。
    public let upstream: String?

    /// 上游所在远端；本机跟踪使用点号。
    public let upstreamRemote: String?

    /// 上游在目标远端上的完整引用名。
    public let upstreamBranch: String?

    /// 符号引用的目标，用于远端 HEAD。
    public let symbolicTarget: String?

    /// 引用指向对象的创建时间：分支是顶端提交的提交时间，附注标签是打标签的时间；读不到时为 nil。
    public let date: Date?

    /// 附注标签的说明，不含签名；轻量标签与其它引用为 nil。
    public let message: String?

    /// 引用是否为本地分支。
    public var isLocal: Bool { id.hasPrefix("refs/heads/") }

    /// 引用是否为远端跟踪分支。
    public var isRemote: Bool { id.hasPrefix("refs/remotes/") }

    /// 引用是否为标签。
    public var isTag: Bool { id.hasPrefix("refs/tags/") }

    /// 引用是否为储藏栈的顶端 `refs/stash`。
    public var isStash: Bool { id == "refs/stash" }

    /// 供界面展示的名称，保留远端前缀。
    public var name: String {
        for prefix in ["refs/heads/", "refs/remotes/", "refs/tags/"] where id.hasPrefix(prefix) {
            return String(id.dropFirst(prefix.count))
        }

        return id
    }

    /// 创建一条引用；时间与标签说明可省略，供只关心引用关系的调用方使用。
    package init(
        id: String,
        objectID: String,
        objectType: String,
        upstream: String?,
        upstreamRemote: String?,
        upstreamBranch: String?,
        symbolicTarget: String?,
        date: Date? = nil,
        message: String? = nil
    ) {
        self.id = id
        self.objectID = objectID
        self.objectType = objectType
        self.upstream = upstream
        self.upstreamRemote = upstreamRemote
        self.upstreamBranch = upstreamBranch
        self.symbolicTarget = symbolicTarget
        self.date = date
        self.message = message
    }

    /// 指向所给储藏提交的 `refs/stash`，储藏详情的 Refs 行用它显示储藏标记。
    ///
    /// - Parameter objectID: 储藏提交的完整哈希。
    public static func stash(objectID: String) -> Self {
        Self(
            id: "refs/stash",
            objectID: objectID,
            objectType: "commit",
            upstream: nil,
            upstreamRemote: nil,
            upstreamBranch: nil,
            symbolicTarget: nil
        )
    }

}

// MARK: - RepositoryRemote

/// 配置远端的名称及其分支归属，不额外访问服务器的仓库列表。
public struct RepositoryRemote: Sendable, Equatable, Identifiable {
    /// Git 配置中的远端名。
    public let name: String

    /// 默认 fetch 布局的分组身份。
    public var id: String { name }

    /// 创建远端条目。
    public init(name: String) {
        self.name = name
    }
}

// MARK: - ReferenceSnapshot

/// 一致读取的引用、远端名单与本地分支的附加信息。
public struct ReferenceSnapshot: Sendable, Equatable {
    /// 本地、远端与标签引用；标签用于历史标记。
    public let references: [RepositoryReference]

    /// 即使尚未 Fetch，空远端也保留分组。
    public let remotes: [RepositoryRemote]

    /// 本地分支的置顶、归档与父分支，以完整引用名为键；没有任何记录的分支不在表中。
    public let metadata: [String: BranchMetadata]

    /// 各远端全部 `remote.<名字>.*` 配置的 SHA-256 摘要，以远端名为键，供比较远端设置是否变化；地址可能带凭据，只留摘要。
    public let remoteSettingsDigests: [String: String]

    /// 核心随读取一并计算的默认基准与整理状态，供 Swift 重用。
    package let branchOrganization: (bases: [String], conditions: [String: BranchCondition])?

    /// 创建快照；附加信息与远端设置的摘要可省略，供只关心引用关系的调用方使用。
    package init(
        references: [RepositoryReference],
        remotes: [RepositoryRemote],
        metadata: [String: BranchMetadata] = [:],
        remoteSettingsDigests: [String: String] = [:],
        branchOrganization: (bases: [String], conditions: [String: BranchCondition])? = nil
    ) {
        self.references = references
        self.remotes = remotes
        self.metadata = metadata
        self.remoteSettingsDigests = remoteSettingsDigests
        self.branchOrganization = branchOrganization
    }

    /// 比较 Git 读取得到的内容，派生的整理状态不影响快照身份。
    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.references == rhs.references
            && lhs.remotes == rhs.remotes
            && lhs.metadata == rhs.metadata
            && lhs.remoteSettingsDigests == rhs.remoteSettingsDigests
    }

    /// 按引用名倒序排列一组引用，并将 HEAD 所在分支置顶。
    private static func orderedDecorations(
        _ references: [RepositoryReference],
        headBranch: String?
    ) -> [RepositoryReference] {
        // Git 按引用名顺序逐个读取，每读到一个都插到这个提交的标记最前面，结果是倒序
        var result = references.sorted { $1.id.utf8.lexicographicallyPrecedes($0.id.utf8) }

        // HEAD 所在的分支写成 “HEAD -> 分支”，从原位置移到最前
        if let index = result.firstIndex(where: { $0.id == headBranch }) {
            result.insert(result.remove(at: index), at: 0)
        }

        return result
    }

    /// 本地分支的附加信息；没有记录时是默认值：不置顶、不归档、没有父分支。
    public func metadata(for branch: String) -> BranchMetadata {
        metadata[branch] ?? BranchMetadata()
    }

    /// 指向一个提交的引用，按 `git log --decorate=full` 的 `%D` 排列：HEAD 所在的分支紧跟 HEAD 排在最前，
    /// 其余按完整引用名的字节序倒排，依次是标签、远端分支（含 `origin/HEAD`）与本地分支。
    ///
    /// - Parameters:
    ///   - objectID: 提交的完整哈希；附注标签按它指向的提交计。
    ///   - headBranch: HEAD 所在分支的完整引用名；分离 HEAD 时为 nil。
    public func decorations(of objectID: String, headBranch: String?) -> [RepositoryReference] {
        Self.orderedDecorations(
            references.filter { $0.objectID == objectID },
            headBranch: headBranch
        )
    }

    /// 按提交整理全部引用，键为引用指向的提交对象标识。
    ///
    /// - Parameter headBranch: HEAD 所在分支的完整引用名；分离 HEAD 时为 nil。
    /// - Returns: 每个提交对应的引用，顺序与 ``decorations(of:headBranch:)`` 相同。
    public func decorationsByObjectID(headBranch: String?) -> [String: [RepositoryReference]] {
        Dictionary(grouping: references, by: \.objectID)
            .mapValues { Self.orderedDecorations($0, headBranch: headBranch) }
    }

    /// 用最长前缀匹配带斜杠的远端名。
    public func remote(for reference: RepositoryReference) -> RepositoryRemote? {
        remotes.filter { reference.id.hasPrefix("refs/remotes/" + $0.name + "/") }
            .max { $0.name.count < $1.name.count }
    }

    /// 远端默认分支只取本地符号引用，不猜测 main 或 master。
    public func defaultBranch(for remote: RepositoryRemote) -> String? {
        references.first { $0.id == "refs/remotes/" + remote.name + "/HEAD" }?.symbolicTarget
    }
}

// MARK: - ReferenceURLValidator

/// 远端地址的基础语法校验，拒绝会被 Git 当作选项或截断命令的写法。
public enum ReferenceURLValidator {
    /// 判断远端地址是否满足非空、无首尾空白、不以 `-` 开头且不含控制字符的约束。
    public static func isValid(_ url: String) -> Bool {
        let trimmed = url.trimmingCharacters(in: .whitespaces)
        return !trimmed.isEmpty && trimmed == url && !url.hasPrefix("-")
            && !url.unicodeScalars.contains(where: { $0.value < 32 || $0.value == 127 })
    }
}
