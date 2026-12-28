import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryOperationState

/// 仓库里进行到一半、等待提交或继续的 Git 操作。
public enum RepositoryOperationState: String, Sendable {
    /// 普通合并等待提交。
    case merge

    /// 压缩合并等待提交。
    case squash

    /// 变基等待处理。
    case rebase

    /// 摘取等待处理。
    case cherryPick

    /// 反转等待处理。
    case revert

    /// 转换为 Rust FFI 进行中操作枚举。
    package var ffiValue: FfiRepositoryOperationState {
        switch self {
        case .merge:
            .merge

        case .squash:
            .squash

        case .rebase:
            .rebase

        case .cherryPick:
            .cherryPick

        case .revert:
            .revert
        }
    }

    /// 从 Rust FFI 进行中操作枚举构造领域模型。
    package init(ffi state: FfiRepositoryOperationState) {
        switch state {
        case .merge:
            self = .merge

        case .squash:
            self = .squash

        case .rebase:
            self = .rebase

        case .cherryPick:
            self = .cherryPick

        case .revert:
            self = .revert
        }
    }
}

// MARK: - WorkingCopyContext

/// 提交区需要的最近提交与进行中状态。
public struct WorkingCopyContext: Sendable {
    /// 最近一次提交信息，Amend 直接使用。
    public let lastMessage: String

    /// 已识别的进行中操作。
    public let operation: RepositoryOperationState?

    /// 进行中操作的两侧、序列进度与已解决的冲突；没有进行中的操作时为 nil。
    public let progress: OperationProgress?

    /// 提交区预填的信息，取自 Git 为进行中操作准备的信息文件，保留其中的注释行；没有时为空。
    public let preparedMessage: String

    /// 从 Rust FFI 上下文快照构造服务模型。
    package init(ffi context: FfiWorkingCopyContext) {
        lastMessage = context.lastMessage
        operation = context.operation.map(RepositoryOperationState.init(ffi:))
        progress = context.progress.map(OperationProgress.init(ffi:))
        preparedMessage = context.preparedMessage
    }
}

// MARK: - DiffSnapshot

/// 可写 Diff 连同生成时的完整文件快照。
public struct DiffSnapshot: Sendable {
    /// 用户选择的原始状态条目。
    public let entry: StatusEntry

    /// 当前显示的暂存侧。
    public let side: DiffSide

    /// 单次 Git 补丁的字节数，kB 按 1000 字节换算。
    public let byteCount: Int

    /// 超过警告阈值时保留空值，显式加载后才解析。
    public let diff: RepositoryDiff?

    /// 当前文件的工作区、暂存区与状态联合摘要，生成时的显示选项一并计入。
    public let fingerprint: Data

    /// 生成这份 Diff 的显示选项，写入前按同一选项重新核对快照。
    public let options: DiffOptions

    /// 忽略空白后这一侧没有剩下任何改动，逐字节比较仍有差异。
    public let onlyWhitespaceChanges: Bool
}

extension StatusEntry {
    /// 冲突不视为普通的已暂存改动。
    public var hasStagedChanges: Bool {
        kind == .tracked && staged != nil
    }

    /// 未跟踪与冲突同样需要暂存动作。
    public var hasUnstagedChanges: Bool {
        kind == .untracked || kind == .conflicted || unstaged != nil
    }

    /// 重命名必须包含原路径，复制只处理新文件。
    package var operationPaths: [String] {
        if staged == .renamed || unstaged == .renamed, let originalPath {
            return [originalPath, path]
        }

        return [path]
    }
}

// MARK: - WorkingCopyOperations

/// 工作区读写的跨平台薄桥接服务，Git 参数拼装、输出解析与写入编排均由 Rust 核心实现。
public struct WorkingCopyOperations: Sendable {
    /// 按单次补丁计算的大 Diff 默认阈值。
    public static let defaultWarningKilobytes = DiffOptions.defaultWarningKilobytes

    /// 本机与服务器共用命令执行器。
    public let runner: GitRunner

    /// 创建服务，不进行隐式写入。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 确认远端包装器就绪，经协作取消执行工作区 FFI 调用，并统一转换服务层错误。
    package func withWorkingCopyFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await runner.remote?.requireBundledWrapper()

        do {
            return try await withRustCancellation(operation)
        } catch {
            throw RustErrorMapping.mapWorkingCopyServiceError(error)
        }
    }

    /// 加载单文件补丁，由 Rust 核心判断阈值并直接返回解析结果与补丁字节。
    public func diff(
        for entry: StatusEntry,
        side: DiffSide,
        options: DiffOptions = DiffOptions(),
        warningKilobytes: Int = Self.defaultWarningKilobytes,
        showLarge: Bool = false
    ) async throws -> DiffSnapshot {
        let result = try await withWorkingCopyFFI { token in
            try await workingCopyDiff(
                runner: runner.ffi,
                entry: entry.ffiValue,
                side: side.ffiValue,
                options: options.ffiValue,
                warningKilobytes: UInt64(max(0, warningKilobytes)),
                showLarge: showLarge,
                cancelToken: token
            )
        }

        let parsed: RepositoryDiff? =
            if let patchBytes = result.patchBytes, let parsedDiff = result.parsedDiff {
                RepositoryDiff(patch: patchBytes, parsed: parsedDiff)
            } else {
                nil
            }

        return DiffSnapshot(
            entry: entry,
            side: side,
            byteCount: Int(result.byteCount),
            diff: parsed,
            fingerprint: result.fingerprint,
            options: options,
            onlyWhitespaceChanges: result.onlyWhitespaceChanges
        )
    }

    /// 暂存与取消暂存指定状态条目，经 NUL 路径输入按字面匹配。
    public func stage(_ entries: [StatusEntry], staged: Bool) async throws {
        guard !entries.isEmpty else {
            return
        }

        let ffiEntries = entries.map(\.ffiValue)

        try await withWorkingCopyFFI { token in
            try await workingCopyStage(
                runner: runner.ffi,
                entries: ffiEntries,
                staged: staged,
                cancelToken: token
            )
        }
    }

    /// 操作全部改动时先在写锁内取得当前条目，不把忽略文件或其它仓库纳入范围。
    public func stageAll(staged: Bool) async throws {
        try await withWorkingCopyFFI { token in
            try await workingCopyStageAll(
                runner: runner.ffi,
                staged: staged,
                cancelToken: token
            )
        }
    }

    /// 按块或行应用补丁，只向 Rust 核心传递目标块与选中行元数据。
    public func apply(
        _ snapshot: DiffSnapshot,
        file: Int,
        hunk: Int,
        lines: Set<Int> = [],
        discard: Bool = false
    ) async throws {
        let files = snapshot.diff?.files ?? []
        let hasValidTarget = files.indices.contains(file) && files[file].hunks.indices.contains(hunk)

        let hunkInput: FfiPatchHunkInput?
        let shownLines: [FfiMatchLineInput]

        if hasValidTarget {
            let diffFile = files[file]
            let diffHunk = diffFile.hunks[hunk]
            hunkInput = diffHunk.ffiPatchHunkInput(in: diffFile)

            if snapshot.options.ignoresWhitespace {
                shownLines = diffHunk.lines
                    .filter { $0.isChange && (lines.isEmpty || lines.contains($0.id)) }
                    .map(\.ffiMatchLineInput)
            } else {
                shownLines = []
            }
        } else {
            hunkInput = nil
            shownLines = []
        }

        let request = FfiApplyPatchRequest(
            entry: snapshot.entry.ffiValue,
            side: snapshot.side.ffiValue,
            options: snapshot.options.ffiValue,
            fingerprint: snapshot.fingerprint,
            fileCount: UInt64(files.count),
            hasValidTarget: hasValidTarget,
            hunkInput: hunkInput,
            shownLines: shownLines,
            selectedLines: lines.map(Int64.init),
            discard: discard
        )

        try await withWorkingCopyFFI { token in
            try await workingCopyApply(
                runner: runner.ffi,
                request: request,
                cancelToken: token
            )
        }
    }

    /// 丢弃选中文件的暂存与工作区改动：已跟踪的文件恢复到最后一次提交，未跟踪文件移进废纸篓。
    @discardableResult
    public func discard(
        _ entries: [StatusEntry],
        removal: FileRemoval = .trash
    ) async throws -> [TrashedItem] {
        guard !entries.isEmpty else {
            return []
        }

        let ffiEntries = entries.map(\.ffiValue)
        let ffiRemoval = removal.ffiValue

        let items = try await withWorkingCopyFFI { token in
            try await workingCopyDiscard(
                runner: runner.ffi,
                entries: ffiEntries,
                removal: ffiRemoval,
                cancelToken: token
            )
        }

        return items.map(TrashedItem.init(ffi:))
    }

    /// 把所选文件的暂存区与工作区恢复到指定版本，版本中不存在的文件随之删除。
    public func restore(_ paths: [String], to revision: String) async throws {
        guard !paths.isEmpty else {
            return
        }

        try await withWorkingCopyFFI { token in
            try await workingCopyRestore(
                runner: runner.ffi,
                paths: paths,
                revision: revision,
                cancelToken: token
            )
        }
    }

    /// NFC 与 UTF-8 只作用于提交信息，签名行为完全由仓库配置决定；传入期望基准时在写事务内先实时核对再提交。
    public func commit(
        subject: String,
        body: String,
        amend: Bool = false,
        signOff: Bool = false,
        skipHooks: Bool = false,
        allowEmpty: Bool = false,
        expectedAmendHead: String? = nil,
        expectedIndexBaseline: String? = nil,
        verifyOperation: Bool = false,
        expectedOperation: RepositoryOperationState? = nil,
        expectedTheirs: String? = nil
    ) async throws {
        try await withWorkingCopyFFI { token in
            try await workingCopyCommit(
                runner: runner.ffi,
                subject: subject,
                body: body,
                amend: amend,
                signOff: signOff,
                skipHooks: skipHooks,
                allowEmpty: allowEmpty,
                expectedAmendHead: expectedAmendHead,
                expectedIndexBaseline: expectedIndexBaseline,
                verifyOperation: verifyOperation,
                expectedOperation: expectedOperation?.ffiValue,
                expectedTheirs: expectedTheirs,
                cancelToken: token
            )
        }
    }

    /// 采用一侧后立即通过 Git 标记解决，缺失的一侧对应删除。
    public func resolve(_ entries: [StatusEntry], theirs: Bool) async throws {
        let ffiEntries = entries.map(\.ffiValue)

        try await withWorkingCopyFFI { token in
            try await workingCopyResolveConflicts(
                runner: runner.ffi,
                entries: ffiEntries,
                theirs: theirs,
                cancelToken: token
            )
        }
    }

    /// 中止、继续或跳过进行中的仓库操作。
    public func finish(_ operation: RepositoryOperationState, action: String) async throws {
        let ffiOperation = operation.ffiValue

        try await withWorkingCopyFFI { token in
            try await workingCopyFinishOperation(
                runner: runner.ffi,
                operation: ffiOperation,
                action: action,
                cancelToken: token
            )
        }
    }

    /// 一次读取状态文件快照与最近提交信息，组装提交区上下文。
    public func context(head: String?) async throws -> WorkingCopyContext {
        try await rawContext(head: head).context
    }

    /// 一次读取状态文件快照与最近提交信息，同时返回领域上下文与原始 FFI 结构。
    package func rawContext(head: String?) async throws -> (
        context: WorkingCopyContext,
        ffi: FfiWorkingCopyContext
    ) {
        let ffiContext = try await withWorkingCopyFFI { token in
            try await workingCopyContext(
                runner: runner.ffi,
                head: head,
                cancelToken: token
            )
        }

        return (WorkingCopyContext(ffi: ffiContext), ffiContext)
    }

    /// 工作区文件内容的对象哈希，文件不存在或无法读取时为 nil。
    public func worktreeHash(of entry: StatusEntry) async throws -> String? {
        try await withWorkingCopyFFI { token in
            try await workingCopyWorktreeHash(
                runner: runner.ffi,
                path: entry.path,
                cancelToken: token
            )
        }
    }
}
