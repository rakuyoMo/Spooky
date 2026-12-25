import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - HistorySearchSuggestions

/// 历史与文件历史搜索的补全数据：薄包装无头引擎 ``HeadlessHistorySearchSuggestions``，
/// 并在表现层保留 `NSDataDetector` 日期识别。
@MainActor
final class HistorySearchSuggestions {
    /// 底层 Rust 无头补全缓存引擎。
    private let core: HeadlessHistorySearchSuggestions

    /// 远端包装器校验中的预热任务，关闭或切换无 HEAD 时取消。
    private var prepareTask: Task<Void, Never>? = nil

    /// 创建历史搜索补全桥接实例。
    init(core: HeadlessHistorySearchSuggestions = HeadlessHistorySearchSuggestions()) {
        self.core = core
    }

    /// 文件建议：委托 Rust 核心按 4 档命中优先级与自然排序返回前 100 条。
    static func fileMatches(_ query: String, in paths: [String]) -> [String] {
        HeadlessHistorySearchSuggestions.matchFiles(query, in: paths)
    }

    /// 整段输入可识别为日期时返回解析出的日期；不是完整日期时返回 nil。
    ///
    /// 输入只有一部分是日期（如 “fix tomorrow”）时不算，以免把普通的说明当成日期。
    static func sinceDate(for query: String) -> Date? {
        let trimmed = query.trimmingCharacters(in: .whitespaces)
        let range = NSRange(trimmed.startIndex..., in: trimmed)

        guard
            !trimmed.isEmpty,
            let detector = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.date.rawValue),
            let match = detector.firstMatch(in: trimmed, range: range),
            match.range == range,
            let date = match.date
        else {
            return nil
        }

        return date
    }

    /// 会话读出新的 HEAD 后在后台读取贡献者，不等到第一次输入；同一仓库与 HEAD 已在读或已读完时不重读。
    func prepareContributors(runner: GitRunner, head: String) {
        prepareTask?.cancel()
        prepareTask = nil

        guard let remote = runner.remote else {
            core.prepareContributors(runner: runner.ffi, head: head)
            return
        }

        let ffiRunner = runner.ffi

        prepareTask = Task { [weak self] in
            do {
                try await remote.requireBundledWrapper()
            } catch {
                return
            }

            guard let self, !Task.isCancelled else {
                return
            }

            core.prepareContributors(runner: ffiRunner, head: head)
        }
    }

    /// 随刷新更新 `HEAD`：`head` 为 `nil` 时立即取消并清空缓存，否则预读取贡献者。
    func updateHead(runner: GitRunner?, head: String?) {
        guard let runner, let head else {
            prepareTask?.cancel()
            prepareTask = nil
            core.updateHead(runner: nil, head: nil)
            return
        }

        prepareContributors(runner: runner, head: head)
    }

    /// 仓库的作者与提交人；还在读时等这一次读取，读取失败时为空。
    func contributors(runner: GitRunner, head: String) async -> RepositoryContributors {
        do {
            try await runner.remote?.requireBundledWrapper()
        } catch {
            return RepositoryContributors()
        }

        return await core.contributors(runner: runner.ffi, head: head)
    }

    /// 关闭仓库时取消还在进行的读取，丢掉读到的数据。
    func close() {
        prepareTask?.cancel()
        prepareTask = nil
        core.close()
    }

    /// 按条件种类给出建议：作者与提交人分别补全仓库的作者与提交人，文件补全 HEAD 中的路径，其余种类没有建议。
    func suggestions(
        for kind: HistorySearchCondition.Kind,
        matching query: String,
        runner: GitRunner,
        head: String
    ) async -> [ContributorSuggestion] {
        do {
            try await runner.remote?.requireBundledWrapper()
        } catch {
            return []
        }

        let ffiRunner = runner.ffi

        let items = await (try? withRustCancellation { token in
            await self.core.suggestions(
                for: kind,
                matching: query,
                runner: ffiRunner,
                head: head,
                cancelToken: token
            )
        }) ?? []

        return items.map { ContributorSuggestion.fromHeadless($0) }
    }
}
