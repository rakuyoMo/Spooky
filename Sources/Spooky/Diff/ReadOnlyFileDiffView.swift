import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - CommitFileDiffSource

/// 提交里一个文件的只读补丁来源：语法着色的两侧全文与图片两侧的内容都按同一个提交和文件读取。
///
/// 提交详情、储藏详情与文件历史的补丁都出自某个提交里的一个文件，共用这一来源。
struct CommitFileDiffSource: Sendable {
    /// 只读补丁语法加载的完成语义：区分正常完成（含纯文本与超限）与失败 / 取消，避免失败结果写入缓存。
    enum SyntaxLoadResult: Equatable {
        /// 正常完成并取得语法片段（空值表示纯文本、不可着色或超过阈值，仍可安全缓存）。
        case completed(DiffSyntax?)

        /// 底层读取失败或任务已取消，只供当前视图兜底显示，不得写入会话缓存。
        case failed
    }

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

    /// 按双侧 Blob 对象哈希直接读取并着色的快路径加载器；为空时回退整文件补丁路径。
    private let blobSyntaxLoader: (
        @Sendable (String?, String, String?, String, Int) async throws -> DiffSyntax?
    )?

    /// 按新版 Blob 对象哈希直接读取全文各行（键为 1 起始行号）的加载器；为空时回退整文件补丁路径。
    private let newBlobLinesLoader: (@Sendable (String) async -> [Int: Data]?)?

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
    ///   - blobSyntaxLoader: 可选的双侧 Blob 哈希语法着色快路径加载器。
    ///   - newBlobLinesLoader: 可选的新版 Blob 哈希全文按行读取加载器。
    ///   - imageLoader: 按需读取图片两侧对象内容的加载器。
    init(
        commit: String,
        file: CommitFileChange,
        base: String? = nil,
        mergeMode: MergeDiffMode = .firstParent,
        fullDiffLoader: @escaping @Sendable (DiffOptions, Int) async -> CommitDiff?,
        blobSyntaxLoader: (
            @Sendable (String?, String, String?, String, Int) async throws -> DiffSyntax?
        )? = nil,
        newBlobLinesLoader: (@Sendable (String) async -> [Int: Data]?)? = nil,
        imageLoader: @escaping @Sendable (DiffFile) async throws -> DiffImageContents
    ) {
        self.commit = commit
        self.file = file
        self.base = base
        self.mergeMode = mergeMode
        self.fullDiffLoader = fullDiffLoader
        self.blobSyntaxLoader = blobSyntaxLoader
        self.newBlobLinesLoader = newBlobLinesLoader
        self.imageLoader = imageLoader
    }

    /// 校验补丁是否属于常规单文件文本 Diff，并返回两侧有效的 Blob 对象哈希；
    /// 组合 Diff、类型变更、二进制、子模块、符号链接或缺失有效哈希时返回 `nil`。
    static func regularBlobObjectIDs(in diff: RepositoryDiff) -> (old: String?, new: String?)? {
        guard
            diff.files.count == 1,
            let file = diff.files.first,
            !file.isBinary,
            file.hunks.allSatisfy({ $0.combinedRanges == nil })
        else {
            return nil
        }

        guard file.metadata.oldModes.allSatisfy(isRegularBlobMode) else {
            return nil
        }

        if let newMode = file.metadata.newMode, !isRegularBlobMode(newMode) {
            return nil
        }

        if let added = file.addedMode, let mode = DiffFileMode(added), !isRegularBlobMode(mode) {
            return nil
        }

        if let deleted = file.deletedMode, let mode = DiffFileMode(deleted), !isRegularBlobMode(mode) {
            return nil
        }

        let ids = file.objectIDs

        guard ids.old != nil || ids.new != nil else {
            return nil
        }

        guard
            ids.old.map(GitObjectID.isFull) ?? true,
            ids.new.map(GitObjectID.isFull) ?? true
        else {
            return nil
        }

        return ids
    }

    /// 判断文件模式是否对应常规文本 Blob（排除子模块、符号链接与目录对象）。
    private static func isRegularBlobMode(_ mode: DiffFileMode) -> Bool {
        mode.kind != .submodule && mode.kind != .symbolicLink && mode.kind != .directory
    }

    /// 构造用于两栏展开折叠段的新版全文来源：常规单文件且具备有效新版 Blob 哈希时优先走缓存 Blob 直读。
    @MainActor
    func entireFile(for diff: RepositoryDiff) -> DiffEntireFile {
        if
            let newBlobLinesLoader,
            let objectIDs = Self.regularBlobObjectIDs(in: diff),
            let newObjectID = objectIDs.new
        {
            return DiffEntireFile(readLines: {
                if let lines = await newBlobLinesLoader(newObjectID) {
                    return lines
                }

                // Blob 读取失败时自动回退整文件补丁路径。
                guard let fallbackDiff = await entireFileDiff() else {
                    return nil
                }

                return await DiffEntireFile.newLines(in: fallbackDiff)
            })
        }

        return DiffEntireFile(read: { await entireFileDiff() })
    }

    /// 开着 Diff 着色时为显示的补丁着色：常规单文件优先经双侧 Blob 哈希直读着色，其余自动回退整文件补丁路径。
    ///
    /// - Parameters:
    ///   - diff: 正在显示的补丁；已经包含两侧全文时直接使用。
    ///   - diffOptions: 生效的 Diff 显示选项（忽略空白与显示整个文件）。
    ///   - syntaxEnabled: 有效 Diff 语法着色开关。
    ///   - warningKilobytes: 额外读取全文或 Blob 时的字节上限（KiB）。
    ///   - entireFile: 走整文件补丁回退路径时把已读到的整文件补丁交给它，供两栏展开折叠段直接复用。
    @MainActor
    func loadSyntax(
        for diff: RepositoryDiff,
        diffOptions: DiffOptions,
        syntaxEnabled: Bool,
        warningKilobytes: Int,
        entireFile: DiffEntireFile? = nil
    ) async -> SyntaxLoadResult {
        let oldPath = file.originalPath ?? file.path
        let newPath = file.path

        guard
            syntaxEnabled,
            DiffSyntax.mayColor(diff, oldPath: oldPath, newPath: newPath)
        else {
            return .completed(nil)
        }

        // 显示的补丁已包含两侧全文时直接着色，不发起额外读取。
        if DiffSyntax.isEntireFile(diff, options: diffOptions) {
            let highlighted = await DiffSyntax.make(from: diff, oldPath: oldPath, newPath: newPath)
            return Task.isCancelled ? .failed : .completed(highlighted)
        }

        // 常规单文件非二进制、非组合、非子模块 / 符号链接 Diff 优先走双侧 Blob 快路径。
        if let blobSyntaxLoader, let objectIDs = Self.regularBlobObjectIDs(in: diff) {
            let warningBytes = max(0, min(warningKilobytes, Int.max / 1000)) * 1000

            guard warningBytes > 0 else {
                return .completed(nil)
            }

            do {
                let highlighted = try await blobSyntaxLoader(
                    objectIDs.old,
                    oldPath,
                    objectIDs.new,
                    newPath,
                    warningBytes
                )

                return Task.isCancelled ? .failed : .completed(highlighted)
            } catch {
                return .failed
            }
        }

        // 组合 Diff、类型变更、子模块、符号链接或测试自定义整文件加载器自动回退 `fullDiffLoader`。
        let options = DiffOptions(showsEntireFile: true)
        let result = await fullDiffLoader(options, warningKilobytes)

        guard !Task.isCancelled, let result else {
            return .failed
        }

        // 超过大 Diff 阈值而未返回补丁属于确定的完成态，按纯文本显示并允许入缓存。
        guard let parsed = result.diff else {
            return .completed(nil)
        }

        entireFile?.store(parsed)

        let highlighted = await DiffSyntax.make(from: parsed, oldPath: oldPath, newPath: newPath)
        return Task.isCancelled ? .failed : .completed(highlighted)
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
    /// 驱动只读渲染准备与视图模式增量补齐的任务键。
    private struct TaskKey: Hashable {
        /// 决定缓存命中的 O(1) 渲染键。
        let rendering: ReadOnlyDiffCache.RenderingKey

        /// 当前单栏或两栏视图模式。
        let mode: DiffViewMode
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

    /// 当前仓库会话共享的只读 Diff 缓存；独立测试未注入时为 `nil`，自动退回局部状态。
    @Environment(\.readOnlyDiffCache)
    private var readOnlyDiffCache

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

    /// 局部缓存的渲染结果：供未注入环境缓存的独立测试、超大跳过条目或失败兜底使用。
    @State
    private var prepared: (key: ReadOnlyDiffCache.RenderingKey, content: DiffRendering, cacheable: Bool)?

    /// 补丁较长时只排版可见的行；命中会话缓存时首帧同步直出，不回退加载占位。
    var body: some View {
        let style = TextStyle(
            theme: TextTheme.current(dark: colorScheme == .dark, in: themes),
            tabWidth: tabWidth,
            showsInvisibles: showsInvisibles
        )

        let key = renderingKey

        // 视图偏好在这里读出：各块的内容是 `ForEach` 取用元素时才执行的闭包，
        // 只在闭包里读的话，SwiftUI 不把它记成本视图的依赖，偏好变了各块可能不跟着换
        let mode = viewMode
        let cached = readOnlyDiffCache?.rendering(for: key)
        let local = prepared?.key == key ? prepared?.content : nil
        let rendering = Self.preferredRendering(cached: cached, local: local, mode: mode)

        // 改由图片对照展示的 Git LFS 图片不展开文本块，也不需要等待语法着色。
        let path = source.file.path
        let hasHunks = result.diff?.files.contains {
            !$0.hunks.isEmpty && !ImageDiffView.isImage($0, path: path)
        } ?? false

        // 独立单文件模式保留惰性栈与吸顶块头；变更集内嵌模式使用普通纵向栈，使外层 AppKit 容器测得完整确定高度。
        diffContainer(style: style, key: key, mode: mode, hasHunks: hasHunks, rendering: rendering)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(style.color("background"))
            .task(id: TaskKey(rendering: key, mode: mode)) {
                await prepareRendering(for: key, mode: mode, hasHunks: hasHunks)
            }
    }

    /// 完整覆盖提交、路径、补丁内容摘要与生效设置的 O(1) 渲染缓存键；
    /// 主题、Tab 宽度与不可见字符不包含在内，切换时缓存继续命中并立即按新样式重绘。
    private var renderingKey: ReadOnlyDiffCache.RenderingKey {
        ReadOnlyDiffCache.RenderingKey(
            commit: source.commit,
            base: source.base,
            path: source.file.path,
            originalPath: source.file.originalPath,
            mergeMode: source.mergeMode,
            patchDigest: result.contentDigest,
            syntaxEnabled: colorsSyntax && colorsDiffSyntax,
            warningKilobytes: appSettings.diffWarningKilobytes,
            ignoresWhitespace: appSettings.diffIgnoresWhitespace,
            showsEntireFile: appSettings.current.diffOptions.showsEntireFile
        )
    }

    /// 在会话缓存与局部状态中选取当前帧最完整的渲染结果。
    private static func preferredRendering(
        cached: DiffRendering?,
        local: DiffRendering?,
        mode: DiffViewMode
    ) -> DiffRendering? {
        if let cached, cached.hasDetails(for: mode) {
            return cached
        }

        if let local, local.hasDetails(for: mode) {
            return local
        }

        return cached ?? local
    }
}

// MARK: - Private Rendering

extension ReadOnlyFileDiffView {
    /// 按呈现模式选择独立吸顶惰性栈或变更集内嵌确定高度纵向栈。
    @ViewBuilder
    private func diffContainer(
        style: TextStyle,
        key: ReadOnlyDiffCache.RenderingKey,
        mode: DiffViewMode,
        hasHunks: Bool,
        rendering: DiffRendering?
    ) -> some View {
        if presentation == .standalone {
            LazyVStack(alignment: .leading, spacing: 0, pinnedViews: [.sectionHeaders]) {
                diffBody(style: style, key: key, mode: mode, hasHunks: hasHunks, rendering: rendering)
            }
        } else {
            VStack(alignment: .leading, spacing: 0) {
                diffBody(style: style, key: key, mode: mode, hasHunks: hasHunks, rendering: rendering)
            }
        }
    }

    /// 补丁正文、仅空白提示、加载占位与大 Diff 放行入口的共用主体。
    @ViewBuilder
    private func diffBody(
        style: TextStyle,
        key: ReadOnlyDiffCache.RenderingKey,
        mode: DiffViewMode,
        hasHunks: Bool,
        rendering: DiffRendering?
    ) -> some View {
        if result.onlyWhitespaceChanges {
            DiffNotice(key: "diff.onlyWhitespace")
        }

        if let diff = result.diff {
            // 文件头和图片可直接显示，文本补丁在未命中缓存时等着色完成再第一次排版。
            if key.syntaxEnabled, hasHunks, rendering == nil {
                LoadingStateView()
                    .frame(height: 48)
            } else {
                ForEach(
                    DiffSegment.all(
                        in: diff,
                        viewMode: mode,
                        omitsHunks: { ImageDiffView.isImage($0, path: source.file.path) }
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

    /// 准备或增量补齐当前渲染结果；完整命中缓存时直接短路，失败或取消绝不写入会话缓存。
    private func prepareRendering(
        for key: ReadOnlyDiffCache.RenderingKey,
        mode: DiffViewMode,
        hasHunks: Bool
    ) async {
        guard hasHunks, let diff = result.diff else {
            return
        }

        let cached = readOnlyDiffCache?.rendering(for: key)
        let localEntry = prepared?.key == key ? prepared : nil

        if let cached, cached.hasDetails(for: mode) {
            // 将命中缓存的渲染结果同步保留至当前挂载视图的局部状态，避免在屏期间被 LRU 驱逐后重绘退回加载占位。
            if
                localEntry == nil
                || !(localEntry?.content.hasDetails(for: mode) ?? false)
                || localEntry?.cacheable != true
            {
                prepared = (key, cached, true)
            }

            return
        }

        // 仅缺另一视图模式明细时，复用已有语法与全文来源做增量补齐并覆盖写回同一键。
        if let existing = cached ?? localEntry?.content {
            guard !existing.hasDetails(for: mode) else {
                return
            }

            let upgraded = await existing.ensuringDetails(for: mode, diff: diff)

            guard !Task.isCancelled else {
                return
            }

            let cacheable = cached != nil || (localEntry?.cacheable ?? false)

            if cacheable {
                readOnlyDiffCache?.storeRendering(upgraded, for: key)
            }

            prepared = (key, upgraded, cacheable)
            return
        }

        // 换提交、文件或设置时取消旧任务，不能把旧的语法与行内范围套到新行上。
        let entireFile = source.entireFile(for: diff)
        var syntaxOutcome = CommitFileDiffSource.SyntaxLoadResult.completed(nil)

        var diffOptions = appSettings.current.diffOptions
        diffOptions.ignoresWhitespace = key.ignoresWhitespace
        diffOptions.showsEntireFile = key.showsEntireFile

        let content = await DiffRendering(diff: diff, viewMode: mode, entireFile: entireFile) {
            let outcome = await source.loadSyntax(
                for: diff,
                diffOptions: diffOptions,
                syntaxEnabled: key.syntaxEnabled,
                warningKilobytes: key.warningKilobytes,
                entireFile: entireFile
            )

            syntaxOutcome = outcome

            if case .completed(let syntax) = outcome {
                return syntax
            }

            return nil
        }

        guard !Task.isCancelled else {
            return
        }

        let cacheable = syntaxOutcome != .failed

        if cacheable {
            readOnlyDiffCache?.storeRendering(content, for: key)
        }

        prepared = (key, content, cacheable)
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
                highlights: rendering?.highlights(for: segment.id) ?? [:],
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
