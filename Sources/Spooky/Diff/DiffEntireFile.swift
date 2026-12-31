import Foundation
import SpookyDomain

// MARK: - DiffEntireFile

/// 一个文件 Diff 的新版全文，按行号取用：两栏展开折叠段时，用它补出两块之间未改动的行。
///
/// 着色时已经读到的整文件补丁直接交给它；没有时第一次展开才读，读到之后同一个文件复用。
@MainActor
final class DiffEntireFile {
    /// 读取新版各行内容（键为 1 起始行号），读不到时为 nil。
    private let readLines: () async -> [Int: Data]?

    /// 取新版各行的任务，已经完成的结果同样从它取；读取失败时清掉，下次展开再读。
    private var loading: Task<[Int: Data]?, Never>? = nil

    /// 当前在途或已完成任务的单调递增代际号，隔离滞后完成的旧任务对 `loading` 与 `cachedByteCount` 的回写。
    private var loadingGeneration: UInt64 = 0

    /// 已缓存在内存中的新版全文估算字节数，供只读 Diff 缓存计算内存预算。
    private(set) var cachedByteCount = 0

    /// 监听估算字节数变化的回调表，按唯一令牌索引；未入只读缓存的工作区实例保持为空。
    private var byteCountObservers: [UInt64: () -> Void] = [:]

    /// 下一个分配给观察者的单调递增令牌。
    private var nextObserverToken: UInt64 = 0

    /// 创建全文来源，此时不读取。
    ///
    /// - Parameter read: 读取整文件补丁，经所属会话或提交的补丁来源。
    init(read: @escaping () async -> RepositoryDiff?) {
        readLines = {
            guard let diff = await read() else {
                return nil
            }

            return await Self.newLines(in: diff)
        }
    }

    /// 使用按行读取器创建全文来源，支持直接由缓存 Blob 切分新版各行。
    ///
    /// - Parameter readLines: 读取新版各行内容（键为 1 起始行号）；读不到时返回 nil。
    init(readLines: @escaping () async -> [Int: Data]?) {
        self.readLines = readLines
    }

    /// 整文件补丁里新版的各行：上下文行与新增行都属于新版。大文件逐行收集放到后台完成。
    @concurrent
    static func newLines(in diff: RepositoryDiff) async -> [Int: Data]? {
        guard let file = diff.files.first, !file.isBinary else {
            return nil
        }

        var result: [Int: Data] = [:]

        for line in file.hunks.flatMap(\.lines) where line.prefix != 45 {
            if let number = line.newNumber {
                result[number] = line.content
            }
        }

        return result
    }

    /// 按 `\n` 切分原始 Blob 字节为 1 起始行号字典，保留 CRLF 中的 `\r` 且不为末尾换行追加空行。
    nonisolated static func splitBlobLines(_ data: Data) -> [Int: Data] {
        guard !data.isEmpty else {
            return [:]
        }

        var result: [Int: Data] = [:]
        var lineNumber = 1
        var start = data.startIndex
        var index = start

        while index < data.endIndex {
            if data[index] == 0x0A {
                result[lineNumber] = Data(data[start ..< index])
                lineNumber += 1
                start = data.index(after: index)
            }

            index = data.index(after: index)
        }

        if start < data.endIndex {
            result[lineNumber] = Data(data[start ..< data.endIndex])
        }

        return result
    }

    /// 按新版行表估算全文在内存中的字节占用。
    private static func estimatedByteCount(of lines: [Int: Data]) -> Int {
        lines.values.reduce(0) { $0 + $1.count + 32 }
    }

    /// 注册全文估算字节数变化回调并返回注销令牌，供只读缓存同步重计费与淘汰。
    func addByteCountObserver(_ observer: @escaping () -> Void) -> UInt64 {
        nextObserverToken &+= 1
        let token = nextObserverToken
        byteCountObservers[token] = observer
        return token
    }

    /// 注销指定令牌对应的字节数变化回调。
    func removeByteCountObserver(_ token: UInt64) {
        byteCountObservers.removeValue(forKey: token)
    }

    /// 交给它已经读到的整文件补丁，之后的展开不再读取。
    func store(_ diff: RepositoryDiff) {
        loadingGeneration &+= 1

        guard let file = diff.files.first, !file.isBinary else {
            loading = nil
            updateCachedByteCount(0)
            return
        }

        let generation = loadingGeneration
        let estimated = file.hunks.flatMap(\.lines).reduce(0) { total, line in
            line.prefix == 45 ? total : total + line.content.count + 32
        }

        updateCachedByteCount(estimated)

        loading = Task { [weak self] in
            let lines = await Self.newLines(in: diff)

            guard let self, loadingGeneration == generation else {
                return lines
            }

            if lines == nil {
                loading = nil
            }

            recordLoadedLinesByteCount(lines)
            return lines
        }
    }

    /// 两块之间未改动的一段，编成只有上下文行的块；读不到全文、或全文里缺了其中的行时为 nil。
    ///
    /// 上下文行两侧共用一份内容，取新版的一行，与语法着色给上下文行取新版片段一致。
    ///
    /// - Parameters:
    ///   - id: 补出的块的序号。
    ///   - old: 这一段在旧版里的首行行号。
    ///   - new: 这一段在新版里的首行行号。
    ///   - count: 这一段的行数。
    func unchangedHunk(id: Int, old: Int, new: Int, count: Int) async -> DiffHunk? {
        guard count > 0, let text = await newText() else {
            return nil
        }

        var lines: [DiffLine] = []

        for offset in 0 ..< count {
            guard let content = text[new + offset] else {
                return nil
            }

            lines.append(DiffLine(context: content, id: offset, oldNumber: old + offset, newNumber: new + offset))
        }

        return DiffHunk(id: id, header: "", oldStart: old, newStart: new, lines: lines)
    }

    /// 新版各行的内容，键是行号；几次展开同时等同一次读取。
    private func newText() async -> [Int: Data]? {
        if let loading {
            return await loading.value
        }

        loadingGeneration &+= 1
        let generation = loadingGeneration

        let task = Task<[Int: Data]?, Never> { [weak self, readLines] in
            let text = await readLines()

            guard let self, loadingGeneration == generation else {
                return text
            }

            if text == nil {
                // 读取失败时不留结果，下次展开重新读取。
                loading = nil
            }

            recordLoadedLinesByteCount(text)
            return text
        }

        loading = task

        return await task.value
    }

    /// 统计新版行表的估算字节数并提交缓存预算更新；行表为空时归零。
    private func recordLoadedLinesByteCount(_ lines: [Int: Data]?) {
        if let lines {
            updateCachedByteCount(Self.estimatedByteCount(of: lines))
        } else {
            updateCachedByteCount(0)
        }
    }

    /// 原子更新已缓存字节数并在数值变化时通知所有关联缓存重算预算。
    private func updateCachedByteCount(_ newCount: Int) {
        guard cachedByteCount != newCount else {
            return
        }

        cachedByteCount = newCount

        for observer in Array(byteCountObservers.values) {
            observer()
        }
    }
}
