import Foundation
import SpookyDomain

// MARK: - DiffEntireFile

/// 一个文件 Diff 的新版全文，按行号取用：两栏展开折叠段时，用它补出两块之间未改动的行。
///
/// 着色时已经读到的整文件补丁直接交给它；没有时第一次展开才读，读到之后同一个文件复用。
@MainActor
final class DiffEntireFile {
    /// 读取整文件补丁，读不到时为 nil。
    private let read: () async -> RepositoryDiff?

    /// 取新版各行的任务，已经完成的结果同样从它取；读取失败时清掉，下次展开再读。
    private var loading: Task<[Int: Data]?, Never>? = nil

    /// 创建全文来源，此时不读取。
    ///
    /// - Parameter read: 读取整文件补丁，经所属会话或提交的补丁来源。
    init(read: @escaping () async -> RepositoryDiff?) {
        self.read = read
    }

    /// 整文件补丁里新版的各行：上下文行与新增行都属于新版。大文件逐行收集放到后台完成。
    @concurrent
    private static func newLines(in diff: RepositoryDiff) async -> [Int: Data]? {
        guard let file = diff.files.first, !file.isBinary else { return nil }

        var result: [Int: Data] = [:]

        for line in file.hunks.flatMap(\.lines) where line.prefix != 45 {
            if let number = line.newNumber {
                result[number] = line.content
            }
        }

        return result
    }

    /// 交给它已经读到的整文件补丁，之后的展开不再读取。
    func store(_ diff: RepositoryDiff) {
        guard loading == nil else { return }

        loading = Task { await Self.newLines(in: diff) }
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
        guard count > 0, let text = await newText() else { return nil }

        var lines: [DiffLine] = []

        for offset in 0 ..< count {
            guard let content = text[new + offset] else { return nil }

            lines.append(DiffLine(context: content, id: offset, oldNumber: old + offset, newNumber: new + offset))
        }

        return DiffHunk(id: id, header: "", oldStart: old, newStart: new, lines: lines)
    }

    /// 新版各行的内容，键是行号；几次展开同时等同一次读取。
    private func newText() async -> [Int: Data]? {
        if let loading, let text = await loading.value {
            return text
        }

        let task = Task { [read] in
            guard let diff = await read() else { return nil as [Int: Data]? }

            return await Self.newLines(in: diff)
        }

        loading = task

        let text = await task.value

        // 读取失败时不留结果，下次展开重新读取
        if text == nil, loading == task {
            loading = nil
        }

        return text
    }
}
