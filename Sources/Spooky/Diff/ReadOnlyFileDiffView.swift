import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - CommitFileDiffSource

/// 提交里一个文件的只读补丁来源：语法着色的两侧全文与图片两侧的内容都按同一个提交和文件读取。
///
/// 提交详情、储藏详情与文件历史的补丁都出自某个提交里的一个文件，共用这一来源。
struct CommitFileDiffSource: Sendable {
    /// 补丁所在的提交。
    let commit: String

    /// 提交里的这个文件。
    let file: CommitFileChange

    /// 比较两个版本时的基准提交，补丁从它到 ``commit``；为空时与提交的父提交比较。
    let base: String?

    /// 合并提交的 Diff 方式，与显示的补丁一致。
    let mergeMode: MergeDiffMode

    /// 按需读取完整文件补丁的加载器。
    private let fullDiffLoader: @Sendable (DiffOptions, Int) async -> CommitDiff?

    /// 按需读取图片两侧对象内容的加载器。
    private let imageLoader: @Sendable (DiffFile) async throws -> DiffImageContents

    /// 创建只读补丁来源。
    ///
    /// - Parameters:
    ///   - commit: 补丁所在的提交。
    ///   - file: 提交里的变更文件。
    ///   - base: 比较两个版本时的基准提交；为空时与提交的父提交比较。
    ///   - mergeMode: 合并提交的 Diff 方式。
    ///   - fullDiffLoader: 按需读取完整文件补丁的加载器。
    ///   - imageLoader: 按需读取图片两侧对象内容的加载器。
    init(
        commit: String,
        file: CommitFileChange,
        base: String? = nil,
        mergeMode: MergeDiffMode = .firstParent,
        fullDiffLoader: @escaping @Sendable (DiffOptions, Int) async -> CommitDiff?,
        imageLoader: @escaping @Sendable (DiffFile) async throws -> DiffImageContents
    ) {
        self.commit = commit
        self.file = file
        self.base = base
        self.mergeMode = mergeMode
        self.fullDiffLoader = fullDiffLoader
        self.imageLoader = imageLoader
    }

    /// 开着 Diff 着色时为显示的补丁着色；全文补丁只由提交决定，按哈希复用。
    ///
    /// 全文补丁同样受大 Diff 警告阈值约束，超过阈值或识别不了语言时返回空，按纯文本显示。
    ///
    /// - Parameters:
    ///   - diff: 正在显示的补丁；已经包含两侧全文时直接使用。
    ///   - entireFile: 另取的整文件补丁交给它，两栏展开折叠段时不再读取。
    ///   - persistence: 读取全局 Diff 选项与大 Diff 警告阈值的持久化端口。
    @MainActor
    func syntax(
        for diff: RepositoryDiff,
        entireFile: DiffEntireFile? = nil,
        persistence: any PersistencePort = UserDefaultsPersistence()
    ) async -> DiffSyntax? {
        let oldPath = file.originalPath ?? file.path
        let newPath = file.path

        guard
            TextPreferences.colorsDiffSyntax,
            DiffSyntax.mayColor(diff, oldPath: oldPath, newPath: newPath)
        else { return nil }

        var full = diff

        // 显示的补丁不含两侧全文时，另取显示整个文件的补丁
        if !DiffSyntax.isEntireFile(diff, options: DiffPreferences.options(persistence: persistence)) {
            let options = DiffOptions(showsEntireFile: true)
            let threshold = EngineSettings.load(from: persistence).diffWarningKilobytes
            let result = await fullDiffLoader(options, threshold)

            guard let parsed = result?.diff else {
                return nil
            }

            full = parsed
            entireFile?.store(parsed)
        }

        // 在当前任务中着色：视图换掉内容、任务取消时，尚未开始的着色直接跳过
        return await DiffSyntax.make(from: full, oldPath: oldPath, newPath: newPath)
    }

    /// 显示整个文件的补丁，两栏展开折叠段时从中取未改动的行。
    ///
    /// 只取其中的几行显示，不受大 Diff 警告阈值约束；读取失败时为 nil。
    func entireFileDiff() async -> RepositoryDiff? {
        await fullDiffLoader(DiffOptions(showsEntireFile: true), .max)?.diff
    }

    /// 图片两侧的内容，都取自对象库或 Git LFS 对象存储。
    @MainActor
    func imageContents(of diffFile: DiffFile) async throws -> DiffImageContents {
        try await imageLoader(diffFile)
    }
}

// MARK: - ReadOnlyFileDiffView

/// 提交里一个文件的只读补丁：只剩空白改动的说明、文件头、图片对照、二进制提示与只读的块，超过大 Diff 阈值时等待放行。
///
/// 字体、颜色、Tab 宽度、不可见字符、语法着色与行内高亮都与工作区的 Diff 相同；提交详情、储藏详情与文件历史共用。
struct ReadOnlyFileDiffView: View {
    /// 唯一决定只读着色输入的提交、路径、补丁与设置。
    private struct SyntaxKey: Equatable {
        /// 取补丁与全文的目标提交。
        let commit: String

        /// 两个版本比较时的基准提交。
        let base: String?

        /// 重命名两侧分别用各自的文件名识别语言。
        let file: CommitFileChange

        /// 取全文使用的合并视图模式。
        let mergeMode: MergeDiffMode

        /// 显示的补丁，内容相异的同长度补丁必须分别着色。
        let diff: RepositoryDiff?

        /// 两个着色开关合成后的有效状态。
        let enabled: Bool

        /// 额外读取全文所用的大 Diff 阈值。
        let warningKilobytes: Int
    }

    /// 已读取的补丁与字节数。
    let result: CommitDiff

    /// 语法着色与图片内容的来源。
    let source: CommitFileDiffSource

    /// 变更集默认内嵌，独立文件由调用方明确启用吸顶块头。
    var presentation = DiffPresentation.embedded

    /// 只读补丁沿用所属窗口的主题选择。
    var themes: ThemeStore? = nil

    /// 展示在文件头下方（或两栏模式下）的额外代码评审评论视图。
    var reviewCommentsHeader: (() -> AnyView)? = nil

    /// 在单栏模式下紧随对应差异块之后渲染的内联代码评审评论视图。
    var hunkOverlay: ((DiffHunk) -> AnyView)? = nil

    /// 放行大 Diff 后重新读取。
    let showLarge: () -> Void

    /// 当前外观决定使用哪一套所选主题。
    @Environment(\.colorScheme)
    private var colorScheme

    /// 当前窗口或应用共享的跨平台配置桥接。
    @Environment(\.appSettings)
    private var appSettings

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

    /// 已为当前补丁准备好的语法与行内高亮，按任务身份读取。
    @State
    private var prepared: (key: SyntaxKey, content: DiffRendering)?

    /// 补丁较长时只排版可见的行。
    var body: some View {
        let style = TextStyle(
            theme: TextTheme.current(dark: colorScheme == .dark, in: themes),
            tabWidth: tabWidth,
            showsInvisibles: showsInvisibles
        )

        let key = syntaxKey
        let rendering = prepared?.key == key ? prepared?.content : nil

        // 改由图片对照展示的 Git LFS 图片不展开文本块，也不需要等待语法着色。
        let path = source.file.path
        let hasHunks = result.diff?.files.contains {
            !$0.hunks.isEmpty && !ImageDiffView.isImage($0, path: path)
        } ?? false

        // 视图偏好在这里读出：各块的内容是 `ForEach` 取用元素时才执行的闭包，
        // 只在闭包里读的话，SwiftUI 不把它记成本视图的依赖，偏好变了各块可能不跟着换
        let mode = viewMode

        LazyVStack(
            alignment: .leading,
            spacing: 0,
            pinnedViews: presentation == .standalone ? [.sectionHeaders] : []
        ) {
            if result.onlyWhitespaceChanges {
                DiffNotice(key: "diff.onlyWhitespace")
            }

            if let diff = result.diff {
                // 文件头和图片可直接显示，文本补丁等着色完成再第一次排版。
                if key.enabled, hasHunks, rendering == nil {
                    LoadingStateView()
                        .frame(height: 48)
                } else {
                    ForEach(
                        DiffSegment.all(
                            in: diff,
                            viewMode: mode,
                            omitsHunks: { ImageDiffView.isImage($0, path: path) }
                        )
                    ) { segment in
                        segmentView(segment, style: style, rendering: rendering)
                    }
                }
            } else {
                EmptyStateView(
                    title: AppLocalization.text("working.largeDiff"),
                    message: "",
                    symbol: nil,
                    fitsContent: true
                ) {
                    EmptyStateButton(AppLocalization.text("working.showDiff"), action: showLarge)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(style.color("background"))
        .task(id: key) {
            guard hasHunks, let diff = key.diff, prepared?.key != key else { return }

            // 换提交、文件或设置时取消旧任务，不能把旧的语法与行内范围套到新行上。
            let entireFile = DiffEntireFile { await source.entireFileDiff() }

            let content = await DiffRendering(diff: diff, entireFile: entireFile) {
                key.enabled
                    ? await source.syntax(
                        for: diff,
                        entireFile: entireFile,
                        persistence: appSettings.persistence
                    )
                    : nil
            }

            guard !Task.isCancelled else { return }

            prepared = (key, content)
        }
    }

    /// 只有当前身份的结果可以显示，旧任务完成与否不影响新补丁的首帧。
    private var syntaxKey: SyntaxKey {
        SyntaxKey(
            commit: source.commit,
            base: source.base,
            file: source.file,
            mergeMode: source.mergeMode,
            diff: result.diff,
            enabled: colorsSyntax && colorsDiffSyntax,
            warningKilobytes: appSettings.diffWarningKilobytes
        )
    }

    /// 一个元素：文件段的补丁头、图片对照或二进制提示，只读的块，或两栏视图里一个文件的整块。
    @ViewBuilder
    private func segmentView(
        _ segment: DiffSegment,
        style: TextStyle,
        rendering: DiffRendering?
    ) -> some View {
        switch segment {
        case .file(let file):
            let isImage = ImageDiffView.isImage(file, path: source.file.path)

            VStack(alignment: .leading, spacing: 0) {
                DiffFileHeader(file: file, treatsAsBinary: isImage)

                if isImage {
                    // 图片换成两侧对照，两侧都取自对象库或 Git LFS 对象存储。
                    let imageID = [
                        source.base ?? "",
                        source.commit,
                        source.file.path,
                        file.objectIDs.old ?? "",
                        file.objectIDs.new ?? "",
                    ].joined(separator: "\u{0}")

                    ImageDiffView(placement: .top, id: imageID) {
                        try await source.imageContents(of: file)
                    }
                }

                if let header = reviewCommentsHeader?() {
                    header
                }
            }

        case .hunk(let file, let hunk):
            DiffHunkView(
                hunk: hunk,
                style: style,
                syntax: rendering?.syntax,
                highlights: rendering?.highlights[segment.id] ?? [:],
                staged: false,
                enabled: false,
                readOnly: true,
                presentation: presentation,
                hasPrecedingHunk: file.hunks.first?.id != hunk.id,
                colorsSyntax: colorsSyntax && colorsDiffSyntax
            ) { _, _ in }

            if let overlay = hunkOverlay?(hunk) {
                overlay
            }

        case .sideBySide(let file):
            DiffSideBySideView(
                file: file,
                style: style,
                syntax: rendering?.syntax,
                fragments: rendering?.fragments(of: file) ?? [:],
                selections: [],
                staged: false,
                enabled: false,
                readOnly: true,
                colorsSyntax: colorsSyntax && colorsDiffSyntax,
                entireFile: rendering?.entireFile
            ) { _, _, _ in }
        }
    }
}
