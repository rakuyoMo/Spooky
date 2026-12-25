import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessFileContentLoadTicket

/// 文件原文与 Blame 加载票据。
public struct HeadlessFileContentLoadTicket: Sendable {
    /// 底层 Rust 文件内容加载票据。
    package let ffi: FfiFileContentLoadTicket

    /// 请求文件路径。
    public var path: String { ffi.path() }

    /// 实际读取的提交完整哈希。
    public var revision: String { ffi.revision() }

    /// 显示模式。
    public var mode: FileContentMode { FileContentMode(ffi: ffi.mode()) }

    /// 是否记入 Activity。
    public var records: Bool { ffi.records() }

    /// 包装底层票据。
    package init(ffi: FfiFileContentLoadTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessFileContentLoadDecision

/// 发起文件内容加载时的同步决策。
public enum HeadlessFileContentLoadDecision: Sendable {
    /// 未打开任何文件。
    case noTarget

    /// 仓库还没有提交，直接写入 `Missing` 占位内容。
    case missing(FileRevisionContent)

    /// 需要异步执行的加载票据。
    case ticket(HeadlessFileContentLoadTicket)
}

// MARK: - HeadlessFileContentLoadedOutcome

/// 文件原文、Blame 与贡献者加载完成后的结果。
public struct HeadlessFileContentLoadedOutcome: Sendable, Equatable {
    /// 规范化后的树路径。
    public let path: String

    /// 文件原文与显示行列表。
    public let content: FileRevisionContent

    /// 逐行追溯结果（若有）。
    public let blame: FileBlame?

    /// 经显示换行规则处理后的 Blame 各行文本。
    public let blameLines: [String]

    /// 修改过该文件的作者列表。
    public let contributors: [FileContributor]
}

// MARK: - HeadlessFileContentStateSnapshot

/// 文件原文与 Blame 状态机只读快照。
public struct HeadlessFileContentStateSnapshot: Sendable, Equatable {
    /// 引擎总代次。
    public let generation: Int

    /// 单调递增的状态修订号。
    public let revisionCounter: UInt64

    /// 当前打开的规范化路径。
    public let path: String?

    /// 用户显式选定版本（`nil` 表示跟随 `HEAD`）。
    public let revision: String?

    /// 当前 `HEAD` 提交哈希。
    public let head: String?

    /// 实际解析出的读取提交哈希。
    public let resolvedRevision: String?

    /// 显示模式。
    public let mode: FileContentMode

    /// 是否正在读取。
    public let isLoading: Bool

    /// 最近一次读取是否失败。
    public let hasFailure: Bool

    /// 单击 Blame 注释后高亮的提交哈希。
    public let highlightedCommit: String?

    /// 贡献者列表（读取完成前为 `nil`）。
    public let contributors: [FileContributor]?

    /// 是否已加载原文内容。
    public let hasContent: Bool

    /// 已加载的 Blame 分组数量。
    public let blameGroupCount: Int

    /// 已加载的 Blame 行数。
    public let blameLineCount: Int
}

// MARK: - HeadlessFileContentStateEngine

/// 文件原文与 Blame 加载协调无头状态机：薄桥接至 Rust ``FfiFileContentStateEngine``。
@MainActor
public final class HeadlessFileContentStateEngine {
    /// 底层 Rust 文件内容状态机。
    package let ffi: FfiFileContentStateEngine

    /// 实际读取的提交哈希。
    public var resolvedRevision: String? {
        ffi.resolvedRevision()
    }

    /// 已读取的原文。
    public var content: FileRevisionContent? {
        ffi.content().map(FileRevisionContent.init(ffi:))
    }

    /// 已读取的逐行追溯。
    public var blame: FileBlame? {
        try? ffi.blame().map(FileBlame.init(ffi:))
    }

    /// 当前只读状态快照。
    public var snapshot: HeadlessFileContentStateSnapshot {
        Self.mapSnapshot(ffi.snapshot())
    }

    /// 创建独立的文件内容无头状态机。
    public init() {
        ffi = FfiFileContentStateEngine()
    }

    /// 使用既有 Rust 文件内容状态机构造无头封装。
    package init(ffi: FfiFileContentStateEngine) {
        self.ffi = ffi
    }

    /// 按需切片读取原文显示行列表。
    public func contentLinesSlice(offset: Int, limit: Int) -> [String] {
        let flat = ffi.contentLinesSlice(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )

        return FileRevisionContent.decodeLines(from: flat)
    }

    /// 按需切片读取 Blame 显示行列表。
    public func blameLinesSlice(offset: Int, limit: Int) -> [String] {
        let flat = ffi.blameLinesSlice(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )

        return FileRevisionContent.decodeLines(from: flat)
    }

    /// 按需切片读取 Blame 分组列表。
    public func blameGroupsSlice(offset: Int, limit: Int) -> [BlameGroup] {
        ffi.blameGroupsSlice(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )
        .map {
            BlameGroup(
                // swiftformat:disable:next acronyms
                commitID: $0.commitId,
                firstLine: Int($0.firstLine),
                lineCount: Int($0.lineCount),
                originalLine: Int($0.originalLine)
            )
        }
    }

    /// 打开指定文件与版本并触发一次加载决策。
    public func open(
        _ path: String,
        revision: String?,
        mode: FileContentMode,
        head: String?
    ) -> HeadlessFileContentLoadDecision {
        Self.mapDecision(
            ffi.open(
                path: path,
                revision: revision,
                mode: mode.ffiContentMode,
                head: head
            )
        )
    }

    /// 切换显式选定版本。
    public func select(revision: String?, records: Bool = true) -> HeadlessFileContentLoadDecision? {
        ffi.selectRevision(revision: revision, records: records).map(Self.mapDecision)
    }

    /// 切换到同一版本下的另一个文件。
    public func select(path: String, records: Bool = true) -> HeadlessFileContentLoadDecision? {
        ffi.selectPath(path: path, records: records).map(Self.mapDecision)
    }

    /// 切换显示模式。
    public func setMode(_ mode: FileContentMode, records: Bool = true) -> HeadlessFileContentLoadDecision? {
        ffi.setMode(mode: mode.ffiContentMode, records: records).map(Self.mapDecision)
    }

    /// 更新高亮提交哈希。
    public func setHighlightedCommit(_ commit: String?) {
        ffi.setHighlightedCommit(commit: commit)
    }

    /// `HEAD` 变化时按需重读跟随 `HEAD` 的内容。
    public func update(head: String?, records: Bool = true) -> HeadlessFileContentLoadDecision? {
        ffi.updateHead(head: head, records: records).map(Self.mapDecision)
    }

    /// 发起一次新加载。
    public func beginLoad(records: Bool = true) -> HeadlessFileContentLoadDecision {
        Self.mapDecision(ffi.beginLoad(records: records))
    }

    /// 异步读取文件原文。
    package func executeLoadContent(
        runner: FfiGitRunner,
        ticket: HeadlessFileContentLoadTicket,
        cancelToken: FfiCancelToken
    ) async throws -> FileRevisionContent {
        do {
            let content = try await ffi.executeLoadContent(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return FileRevisionContent(ffi: content)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 异步读取贡献者列表。
    package func executeLoadContributors(
        runner: FfiGitRunner,
        ticket: HeadlessFileContentLoadTicket,
        resolvedPath: String,
        cancelToken: FfiCancelToken
    ) async throws -> [FileContributor] {
        do {
            let list = try await ffi.executeLoadContributors(
                runner: runner,
                ticket: ticket.ffi,
                resolvedPath: resolvedPath,
                cancelToken: cancelToken
            )

            return list.map(FileContributor.init(ffi:))
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 异步读取逐行 Blame 追溯。
    package func executeLoadBlame(
        runner: FfiGitRunner,
        ticket: HeadlessFileContentLoadTicket,
        resolvedPath: String,
        cancelToken: FfiCancelToken
    ) async throws -> FileBlame {
        do {
            let blame = try await ffi.executeLoadBlame(
                runner: runner,
                ticket: ticket.ffi,
                resolvedPath: resolvedPath,
                cancelToken: cancelToken
            )

            return FileBlame(ffi: blame)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在代次有效时写入读取到的原文、Blame 与贡献者结果。
    public func applyLoaded(
        ticket: HeadlessFileContentLoadTicket,
        content: FileRevisionContent,
        blame: FileBlame?,
        contributors: [FileContributor]
    ) throws -> HeadlessFileContentLoadedOutcome? {
        let outcome = try ffi.applyLoaded(
            ticket: ticket.ffi,
            content: content.ffiValue,
            blame: blame?.ffiValue,
            contributors: contributors.map(\.ffiValue)
        )

        return outcome.map {
            HeadlessFileContentLoadedOutcome(
                path: $0.path,
                content: FileRevisionContent(ffi: $0.content),
                blame: $0.blame.map(FileBlame.init(ffi:)),
                blameLines: FileRevisionContent.decodeLines(from: $0.blameLines),
                contributors: $0.contributors.map(FileContributor.init(ffi:))
            )
        }
    }

    /// 读取失败时记录失败状态。
    @discardableResult
    public func failLoad(ticket: HeadlessFileContentLoadTicket) -> Bool {
        ffi.failLoad(ticket: ticket.ffi)
    }

    /// 关闭视图并清空全部状态。
    public func close() {
        ffi.close()
    }
}

// MARK: - Private

extension HeadlessFileContentStateEngine {
    /// 转换 Rust 加载决策。
    private static func mapDecision(
        _ raw: FfiFileContentLoadDecision
    ) -> HeadlessFileContentLoadDecision {
        switch raw {
        case .noTarget:
            .noTarget

        case .missing(let content):
            .missing(FileRevisionContent(ffi: content))

        case .ticket(let ticket):
            .ticket(HeadlessFileContentLoadTicket(ffi: ticket))
        }
    }

    /// 转换 Rust 文件内容状态快照。
    private static func mapSnapshot(
        _ raw: FfiFileContentStateSnapshot
    ) -> HeadlessFileContentStateSnapshot {
        HeadlessFileContentStateSnapshot(
            generation: Int(raw.generation),
            revisionCounter: raw.revisionCounter,
            path: raw.path,
            revision: raw.revision,
            head: raw.head,
            resolvedRevision: raw.resolvedRevision,
            mode: FileContentMode(ffi: raw.mode),
            isLoading: raw.isLoading,
            hasFailure: raw.hasFailure,
            highlightedCommit: raw.highlightedCommit,
            contributors: raw.contributors.map { $0.map(FileContributor.init(ffi:)) },
            hasContent: raw.hasContent,
            blameGroupCount: Int(raw.blameGroupCount),
            blameLineCount: Int(raw.blameLineCount)
        )
    }
}
