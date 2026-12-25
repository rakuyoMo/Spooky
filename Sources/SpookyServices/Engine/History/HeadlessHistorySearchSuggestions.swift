import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessHistoryFileSearchKind

/// 提交变更文件内存搜索的范围，对应 Rust ``FfiHistoryFileSearchKind``。
public enum HeadlessHistoryFileSearchKind: Sendable, Equatable, Hashable {
    /// 完整末段文件名，含扩展名。
    case fileName

    /// 文件的父目录路径（含末尾 `/`）。
    case path

    /// 转换为 Rust FFI 文件搜索范围枚举。
    package var ffiValue: FfiHistoryFileSearchKind {
        switch self {
        case .fileName: .fileName
        case .path: .path
        }
    }

    /// 从 Rust FFI 文件搜索范围枚举构造。
    package init(ffi: FfiHistoryFileSearchKind) {
        switch ffi {
        case .fileName: self = .fileName
        case .path: self = .path
        }
    }
}

// MARK: - HeadlessContributorSuggestion

/// 历史与文件历史搜索框单条纯值补全建议。
public struct HeadlessContributorSuggestion: Sendable, Equatable {
    /// 写进搜索框的文本。
    public let text: String

    /// 显示名称。
    public let name: String

    /// 可选邮箱。
    public let email: String?

    /// 是否在行首显示头像。
    public let showsAvatar: Bool

    /// 从 Rust FFI 补全条目构造模型。
    package init(ffi: FfiContributorSuggestion) {
        text = ffi.text
        name = ffi.name
        email = ffi.email
        showsAvatar = ffi.showsAvatar
    }
}

// MARK: - HeadlessHistorySearchSuggestions

/// 历史与文件历史搜索补全无头缓存引擎：薄桥接至 Rust ``FfiHistorySearchSuggestionsEngine``。
@MainActor
public final class HeadlessHistorySearchSuggestions {
    /// 底层 Rust 补全缓存引擎。
    package let ffi: FfiHistorySearchSuggestionsEngine

    /// 创建独立的补全缓存引擎。
    public init() {
        ffi = FfiHistorySearchSuggestionsEngine()
    }

    /// 使用既有 Rust 补全缓存引擎构造无头封装。
    package init(ffi: FfiHistorySearchSuggestionsEngine) {
        self.ffi = ffi
    }

    /// 按 “姓名 <邮箱>” 匹配贡献者补全建议，同名多邮箱自动插入姓名汇总项。
    public nonisolated static func matchContributors(
        _ query: String,
        in contributors: [FileContributor]
    ) -> [HeadlessContributorSuggestion] {
        ffiMatchContributors(
            query: query,
            contributors: contributors.map(\.ffiValue)
        )
        .map(HeadlessContributorSuggestion.init(ffi:))
    }

    /// 按 4 档命中优先级与自然序匹配文件路径补全建议。
    public nonisolated static func matchFiles(
        _ query: String,
        in paths: [String],
        limit: Int = 100
    ) -> [String] {
        ffiMatchFiles(query: query, paths: paths, limit: UInt64(max(0, limit)))
    }

    /// 检查新旧路径是否满足变更集内存搜索范围。
    public nonisolated static func fileSearchMatches(
        kind: HeadlessHistoryFileSearchKind,
        path: String,
        originalPath: String?,
        query: String
    ) -> Bool {
        ffiHistoryFileSearchMatches(
            kind: kind.ffiValue,
            path: path,
            originalPath: originalPath,
            query: query
        )
    }

    /// 按变更集内存搜索条件筛选可见文件改动列表。
    public nonisolated static func filterChanges(
        _ changes: [CommitFileChange],
        kind: HeadlessHistoryFileSearchKind?,
        text: String
    ) -> [CommitFileChange] {
        guard let kind, !text.isEmpty else {
            return changes
        }

        let indices = ffiFilterCommitFileChanges(
            changes: changes.map(\.ffiValue),
            kind: kind.ffiValue,
            text: text
        )

        return indices.compactMap { rawIndex in
            let index = Int(rawIndex)
            return changes.indices.contains(index) ? changes[index] : nil
        }
    }

    /// 预读取指定仓库与 `HEAD` 的作者及提交人列表。
    package func prepareContributors(runner: FfiGitRunner, head: String) {
        ffi.prepareContributors(runner: runner, head: head)
    }

    /// 随刷新更新 `HEAD`：`head` 为 `nil` 时立即取消并清空缓存。
    package func updateHead(runner: FfiGitRunner?, head: String?) {
        ffi.updateHead(runner: runner, head: head)
    }

    /// 读取或等待当前仓库与 `HEAD` 下的贡献者列表。
    package func contributors(runner: FfiGitRunner, head: String) async -> RepositoryContributors {
        RepositoryContributors(ffi: await ffi.contributors(runner: runner, head: head))
    }

    /// 按条件种类与输入给出补全建议。
    package func suggestions(
        for kind: HistorySearchCondition.Kind,
        matching query: String,
        runner: FfiGitRunner,
        head: String,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async -> [HeadlessContributorSuggestion] {
        await ffi.suggestions(
            kind: kind.ffiSearchKind,
            query: query,
            runner: runner,
            head: head,
            cancelToken: cancelToken
        )
        .map(HeadlessContributorSuggestion.init(ffi:))
    }

    /// 关闭并取消全部在途补全读取任务。
    public func close() {
        ffi.close()
    }
}

// MARK: - HistorySearchCondition.Kind + FFI

extension HistorySearchCondition.Kind {
    /// 转换为 Rust FFI 搜索条件种类枚举。
    package var ffiSearchKind: FfiHistorySearchConditionKind {
        switch self {
        case .message: .message
        case .author: .author
        case .committer: .committer
        case .file: .file
        case .hash: .hash
        case .date: .date
        case .sinceDate: .sinceDate
        case .untilDate: .untilDate
        }
    }

    /// 从 Rust FFI 搜索条件种类枚举构造。
    package init(ffi kind: FfiHistorySearchConditionKind) {
        switch kind {
        case .message: self = .message
        case .author: self = .author
        case .committer: self = .committer
        case .file: self = .file
        case .hash: self = .hash
        case .date: self = .date
        case .sinceDate: self = .sinceDate
        case .untilDate: self = .untilDate
        }
    }
}
