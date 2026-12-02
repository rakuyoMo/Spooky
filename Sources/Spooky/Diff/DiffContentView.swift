import SpookyMacAdapters
import SwiftUI

// MARK: - DiffContentView

/// 工作区的单列表 Diff：吸顶块头、可换行正文，底栏放忽略空白、显示整个文件、增删统计与上下文行数。
struct DiffContentView: View {
    /// 新快照或有效着色选项变化时取消旧语法任务。
    struct SyntaxKey: Hashable {
        /// 快照仍使用完整安全指纹，不改变核心的过期校验。
        let fingerprint: Data

        /// 两个着色开关合成后的有效状态。
        let enabled: Bool
    }

    /// 写操作使用所属会话。
    let session: RepositorySession

    /// 当前可写快照。
    let snapshot: DiffSnapshot

    /// 已解析的文件段。
    let diff: RepositoryDiff

    /// 内置主题随系统外观切换。
    @Environment(\.colorScheme)
    private var colorScheme

    /// 一个制表符占的空格数。
    @AppStorage(TextPreferences.tabWidthKey)
    private var tabWidth = TextPreferences.defaultTabWidth

    /// 标出不可见字符。
    @AppStorage(TextPreferences.showsInvisiblesKey)
    private var showsInvisibles = false

    /// 语法着色总开关。
    @AppStorage(TextPreferences.syntaxColoringKey)
    private var colorsSyntax = true

    /// Diff 中的语法着色。
    @AppStorage(TextPreferences.diffSyntaxColoringKey)
    private var colorsDiffSyntax = false

    /// 两侧全文的语法片段，读完之前与识别不了语言时按纯文本显示。
    @State
    private var syntax: DiffSyntax?

    /// 各块的行内高亮，按块元素的身份存放；算完之前不高亮。
    @State
    private var highlights: [[Int]: [Int: [Range<Int>]]] = [:]

    /// 文本区与摘要共享同一组块数据。
    var body: some View {
        let style = TextStyle(
            theme: TextTheme.current(dark: colorScheme == .dark, in: session.engine.themes),
            tabWidth: tabWidth,
            showsInvisibles: showsInvisibles
        )

        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0, pinnedViews: [.sectionHeaders]) {
                if snapshot.onlyWhitespaceChanges {
                    DiffNotice(key: "diff.onlyWhitespace")
                }

                ForEach(DiffSegment.all(in: diff)) { segment in
                    segmentView(segment, style: style)
                }
            }
        }

        // 文件摘要透出表格底色，与块头相同；各块正文自己铺主题背景，最后一块以下的空白也是表格底色
        .background(Color(nsColor: .controlBackgroundColor))
        .safeAreaInset(edge: .bottom, spacing: 0) {
            DiffBottomBar(session: session, diff: diff)
        }
        .task(id: SyntaxKey(fingerprint: snapshot.fingerprint, enabled: colorsSyntax && colorsDiffSyntax)) {
            // 新快照开始着色前清除旧片段，行选择由会话独立保留。
            syntax = nil
            let colored = await session.diffSyntax(for: snapshot, diff: diff)

            // 着色期间切换了开关时任务已取消，结果作废，不覆盖新任务写入的片段
            guard !Task.isCancelled else {
                return
            }

            syntax = colored
        }
        .task(id: diff) {
            // 补丁重新读取后先清掉旧的范围，避免套到新的行上
            highlights = [:]

            let ranges = await DiffSegment.highlights(in: diff)

            guard !Task.isCancelled else {
                return
            }

            highlights = ranges
        }
    }

    /// 一个元素：文件段的开头，或可以按块、按行写入的块。
    @ViewBuilder
    private func segmentView(_ segment: DiffSegment, style: TextStyle) -> some View {
        switch segment {
        case .file(let file):
            DiffFileHeader(file: file)

        case .hunk(let file, let hunk):
            DiffHunkView(
                hunk: hunk,
                style: style,
                syntax: syntax,
                highlights: highlights[segment.id] ?? [:],
                staged: snapshot.side == .staged,
                enabled: session.canWrite && !session.isLoadingDiff && diff.files.count == 1,
                presentation: .standalone,
                hasPrecedingHunk: file.hunks.first?.id != hunk.id,
                colorsSyntax: colorsSyntax && colorsDiffSyntax,
                selection: session.diffSelections.selection(file: file.id, hunk: hunk.id)
            ) { lines, discard in
                session.apply(file: file.id, hunk: hunk.id, lines: lines, discard: discard)
            }
        }
    }

}

// MARK: - DiffSegment

/// 懒加载栈里的一个元素：文件段的开头，或文件段里的一个块。
///
/// 文件头与各块要作为同一层的元素放进懒加载栈；一个元素展开成多个视图时，第一个块的块头不会显示。
enum DiffSegment: Identifiable {
    /// 文件段的开头。
    case file(DiffFile)

    /// 文件段里的一个块。
    case hunk(DiffFile, DiffHunk)

    /// 文件段序号，块再加上块序号。
    var id: [Int] {
        switch self {
        case .file(let file): [file.id]
        case .hunk(let file, let hunk): [file.id, hunk.id]
        }
    }

    /// 按补丁顺序排出的全部元素。
    static func all(in diff: RepositoryDiff) -> [Self] {
        diff.files.flatMap { file in
            [.file(file)] + file.hunks.map { .hunk(file, $0) }
        }
    }

    /// 补丁里各块的行内高亮，按块元素的身份存放，块内的键是行序号。
    ///
    /// 显示整个文件的大补丁也要逐对比较，放到后台完成；每份补丁只算一次，排版时只取结果。
    static func highlights(in diff: RepositoryDiff) async -> [[Int]: [Int: [Range<Int>]]] {
        await Task.detached(priority: .userInitiated) {
            var result: [[Int]: [Int: [Range<Int>]]] = [:]

            for file in diff.files {
                for hunk in file.hunks {
                    result[[file.id, hunk.id]] = InlineDiff.ranges(in: hunk)
                }
            }

            return result
        }.value
    }
}

// MARK: - DiffNotice

/// Diff 区里与文件摘要同样式的一行说明，如只剩空白改动。
struct DiffNotice: View {
    /// 说明的资源键。
    let key: String

    /// 高 31 pt、铺表格底色，下面一条分隔线；字体与文件摘要相同，不随主题。
    var body: some View {
        Text(AppLocalization.text(key))
            .font(Font(DiffFileHeaderView.summaryFont))
            .foregroundStyle(.secondary)
            .padding(.horizontal, 20)
            .frame(maxWidth: .infinity, minHeight: 31, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor))
            .overlay(alignment: .bottom) {
                Color(nsColor: .separatorColor)
                    .frame(height: 1)
            }
    }
}
