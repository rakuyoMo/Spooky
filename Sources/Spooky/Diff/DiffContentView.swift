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
    private var colorsDiffSyntax = true

    /// 单栏或两栏，偏好变化后各块立即换成新的视图。
    @AppStorage(DiffViewMode.preferenceKey)
    private var viewMode = DiffViewMode.unified

    /// 已为一个快照准备好的语法与行内高亮，按任务身份读取。
    @State
    private var prepared: (key: SyntaxKey, content: DiffRendering)?

    /// 文本区与摘要共享同一组块数据。
    var body: some View {
        let style = TextStyle(
            theme: TextTheme.current(dark: colorScheme == .dark, in: session.engine.themes),
            tabWidth: tabWidth,
            showsInvisibles: showsInvisibles
        )

        // 初次打开时等两种高亮就绪再创建正文。后续重读保留滚动容器，待新快照就绪时一起更新显示。
        let key = SyntaxKey(fingerprint: snapshot.fingerprint, enabled: colorsSyntax && colorsDiffSyntax)
        let rendering = prepared?.key == key ? prepared?.content : nil
        let hasHunks = diff.files.contains { !$0.hunks.isEmpty }
        let waiting = key.enabled && hasHunks && rendering == nil

        // 视图偏好在这里读出：各块的内容是 `ForEach` 取用元素时才执行的闭包，
        // 只在闭包里读的话，SwiftUI 不把它记成本视图的依赖，偏好变了各块可能不跟着换
        let mode = viewMode

        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0, pinnedViews: [.sectionHeaders]) {
                if snapshot.onlyWhitespaceChanges {
                    DiffNotice(key: "diff.onlyWhitespace")
                }

                if !waiting || prepared != nil {
                    ForEach(DiffSegment.all(in: diff, viewMode: mode)) { segment in
                        segmentView(segment, style: style, rendering: rendering)
                    }
                }
            }
        }

        // 两种视图的元素互不相同：换视图时换一个新的滚动区，从顶部排起；滚动过之后在原来的滚动区里换元素，两栏的块排不出来
        .id(mode)
        .opacity(waiting ? 0 : 1)
        .allowsHitTesting(!waiting)
        .accessibilityHidden(waiting)
        .overlay {
            if waiting {
                LoadingStateView()
            }
        }

        // 文件摘要透出表格底色，与块头相同；各块正文自己铺主题背景，最后一块以下的空白也是表格底色
        .background(Color(nsColor: .controlBackgroundColor))
        .safeAreaInset(edge: .bottom, spacing: 0) {
            DiffBottomBar(session: session, diff: diff)
        }
        .task(id: key) {
            guard hasHunks, prepared?.key != key else { return }

            // 任务与快照绑定，迟到的结果不能覆盖换文件或切换着色开关后的内容。
            let entireFile = DiffEntireFile { await session.entireFileDiff(for: snapshot) }

            let content = await DiffRendering(diff: diff, entireFile: entireFile) {
                key.enabled ? await session.diffSyntax(for: snapshot, diff: diff, entireFile: entireFile) : nil
            }

            guard !Task.isCancelled else { return }

            prepared = (key, content)
        }
    }

    /// 一个元素：文件段的开头，可以按块、按行写入的块，或两栏视图里一个文件的整块。
    @ViewBuilder
    private func segmentView(
        _ segment: DiffSegment,
        style: TextStyle,
        rendering: DiffRendering?
    ) -> some View {
        let enabled = session.canWrite && !session.isLoadingDiff && diff.files.count == 1

        switch segment {
        case .file(let file):
            DiffFileHeader(file: file)

        case .sideBySide(let file):
            DiffSideBySideView(
                file: file,
                style: style,
                syntax: rendering?.syntax,
                fragments: rendering?.fragments(of: file) ?? [:],
                selections: file.hunks.map { session.diffSelections.selection(file: file.id, hunk: $0.id) },
                staged: snapshot.side == .staged,
                enabled: enabled,
                readOnly: false,
                colorsSyntax: colorsSyntax && colorsDiffSyntax,
                entireFile: rendering?.entireFile
            ) { hunk, lines, discard in
                session.apply(file: file.id, hunk: hunk, lines: lines, discard: discard)
            }

        case .hunk(let file, let hunk):
            DiffHunkView(
                hunk: hunk,
                style: style,
                syntax: rendering?.syntax,
                highlights: rendering?.highlights[segment.id] ?? [:],
                staged: snapshot.side == .staged,
                enabled: enabled,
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

// MARK: - DiffRendering

/// 补丁的显示数据：语法片段与行内高亮、词级片段一并交给正文，避免先显示纯色再重绘。
struct DiffRendering {
    /// 两侧全文的语法片段；为空表示着色已完成，但当前补丁按纯文本显示。
    let syntax: DiffSyntax?

    /// 各块的行内高亮，按块元素的身份存放；单栏取用。
    let highlights: [[Int]: [Int: [Range<Int>]]]

    /// 各块的词级片段，按块元素的身份存放；两栏取用。
    let fragments: [[Int]: [Int: [DiffWordFragment]]]

    /// 两侧全文的来源，两栏展开折叠段时取用。
    let entireFile: DiffEntireFile

    /// 各块的行内比较、逐词比较可以与读取、着色两侧全文同时进行。
    @MainActor
    init(diff: RepositoryDiff, entireFile: DiffEntireFile, loadSyntax: () async -> DiffSyntax?) async {
        self.entireFile = entireFile

        async let ranges = DiffSegment.highlights(in: diff)
        async let words = DiffSegment.fragments(in: diff)
        syntax = await loadSyntax()
        highlights = await ranges
        fragments = await words
    }

    /// 一个文件各块的词级片段，键是块序号。
    func fragments(of file: DiffFile) -> [Int: [Int: [DiffWordFragment]]] {
        Dictionary(uniqueKeysWithValues: file.hunks.map { ($0.id, fragments[[file.id, $0.id]] ?? [:]) })
    }
}

// MARK: - DiffSegment

/// 懒加载栈里的一个元素：文件段的开头、文件段里的一个块，或两栏视图里一个文件的整块。
///
/// 文件头与各块要作为同一层的元素放进懒加载栈；一个元素展开成多个视图时，第一个块的块头不会显示。
enum DiffSegment: Identifiable {
    /// 文件段的开头。
    case file(DiffFile)

    /// 文件段里的一个块。
    case hunk(DiffFile, DiffHunk)

    /// 两栏视图里一个文件的全部块，两栏并排成一块。
    case sideBySide(DiffFile)

    /// 文件段序号，块再加上块序号；两栏的整块不对应单个块，加上 −1。
    var id: [Int] {
        switch self {
        case .file(let file): [file.id]
        case .hunk(let file, let hunk): [file.id, hunk.id]
        case .sideBySide(let file): [file.id, -1]
        }
    }

    /// 按补丁顺序排出的全部元素：单栏逐块；两栏一个文件一块，组合补丁照旧逐块单栏。
    ///
    /// - Parameters:
    ///   - diff: 已解析的补丁。
    ///   - viewMode: 单栏或两栏显示方式。
    ///   - omitsHunks: 返回真时只保留文件段头，不展开文本块（如改由图片对照展示的 Git LFS 图片）。
    static func all(
        in diff: RepositoryDiff,
        viewMode: DiffViewMode = .unified,
        omitsHunks: (DiffFile) -> Bool = { _ in false }
    ) -> [Self] {
        diff.files.flatMap { file -> [Self] in
            if omitsHunks(file) {
                return [.file(file)]
            }

            let paired = viewMode == .sideBySide
                && !file.hunks.isEmpty
                && file.hunks.allSatisfy { $0.combinedRanges == nil }

            return [.file(file)] + (paired ? [.sideBySide(file)] : file.hunks.map { .hunk(file, $0) })
        }
    }

    /// 补丁里各块的行内高亮，按块元素的身份存放，块内的键是行序号。
    ///
    /// 显示整个文件的大补丁也要逐对比较，放到后台完成；每份补丁只算一次，排版时只取结果。
    @concurrent
    static func highlights(in diff: RepositoryDiff) async -> [[Int]: [Int: [Range<Int>]]] {
        var result: [[Int]: [Int: [Range<Int>]]] = [:]

        for file in diff.files {
            for hunk in file.hunks {
                // 切换补丁后，剩余块的行内比较可以跳过。
                guard !Task.isCancelled else { return [:] }

                result[[file.id, hunk.id]] = InlineDiff.ranges(in: hunk)
            }
        }

        return result
    }

    /// 补丁里各块的词级片段，按块元素的身份存放，块内的键是行序号；组合补丁的块不做逐词比较。
    ///
    /// 与行内高亮一样放到后台完成，每份补丁只算一次。
    @concurrent
    static func fragments(in diff: RepositoryDiff) async -> [[Int]: [Int: [DiffWordFragment]]] {
        var result: [[Int]: [Int: [DiffWordFragment]]] = [:]

        for file in diff.files {
            for hunk in file.hunks where hunk.combinedRanges == nil {
                // 切换补丁后，剩余块的逐词比较可以跳过。
                guard !Task.isCancelled else { return [:] }

                result[[file.id, hunk.id]] = DiffWordFragment.fragments(in: hunk)
            }
        }

        return result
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
