import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - PendingThemeReplace

/// 两阶段主题导入的不可变覆盖确认凭证：绑定阶段 1 固定的待导入主题、目标路径与原目标基准。
public struct PendingThemeReplace: Equatable, Sendable {
    /// 阶段 1 捕获的目标文件不可变基准。
    public enum Baseline: Equatable, Sendable {
        /// 目标位置当前是有效主题，锁定标识、名称与补齐预设色后的展示内容。
        case validTheme(id: String, name: String, displayed: TextTheme)

        /// 目标位置当前是无法解码的同名无效文件，锁定原始字节。
        case invalidFile(rawBytes: Data)
    }

    /// 阶段 1 读取并固定的待导入主题内容。
    public let incoming: TextTheme

    /// 目标磁盘文件 URL。
    public let destination: URL

    /// 捕获时刻的目标文件不可变基准。
    public let baseline: Baseline
}

// MARK: - ThemeImportPreparation

/// 两阶段主题导入的阶段 1 返回结果。
public enum ThemeImportPreparation: Equatable, Sendable {
    /// 无同名占用，已在目录锁内直接落盘。
    case imported(TextTheme)

    /// 存在同名占用，需向用户展示确认弹窗并在确认后提交该凭证。
    case needsConfirmation(PendingThemeReplace)
}

// MARK: - HeadlessThemeEngine

/// 文本区主题与外观选择无头引擎：薄转发至 Rust ``FfiThemeEngine``。
@MainActor
public final class HeadlessThemeEngine {
    /// 底层 Rust 主题引擎句柄。
    package let ffi: FfiThemeEngine

    /// 主题目录路径。
    public let directory: URL

    /// 按名称自然排序后的全部主题列表。
    public private(set) var themes: [TextTheme]

    /// 无法加载或写回失败的主题文件列表。
    public private(set) var invalidFiles: [URL]

    /// 浅色外观当前选中的主题标识。
    public private(set) var lightThemeID: String? = nil

    /// 深色外观当前选中的主题标识。
    public private(set) var darkThemeID: String? = nil

    /// 主题列表或外观选择变化回调。
    public var onChange: (@MainActor () -> Void)? = nil

    /// 是否已连接到 `CoreEngine` 事件总线。
    private let hasEventBus: Bool

    /// 标记当前 FFI 调用过程中是否已收到总线推送的事件。
    private var receivedBusEvent = false

    /// 本地已同步的 Rust 状态修订号，用于识别结算观察者已更新但总线尚未投递的增量变化。
    private var syncedRevision: UInt64 = 0

    /// 独立构造文本区主题引擎。
    ///
    /// - Parameters:
    ///   - directory: 主题所在目录。
    ///   - persistence: 记录外观选择的持久化端口。
    ///   - additionalPresets: 宿主额外预设主题。
    ///   - copyNameFormatter: 副本命名格式化闭包。
    public init(
        directory: URL,
        persistence: any PersistencePort,
        additionalPresets: [TextTheme] = [],
        copyNameFormatter: (@Sendable (String) -> String)? = nil
    ) {
        hasEventBus = false
        self.directory = directory
        ffi = FfiThemeEngine(
            directory: directory.path,
            persistence: PersistencePortBridge(persistence: persistence),
            additionalPresets: additionalPresets.map(EngineFFI.toFFI),
            copyNameFormatter: copyNameFormatter.map(CopyNameFormatterBridge.init)
        )
        themes = ffi.themes().map(EngineFFI.fromFFI)
        invalidFiles = ffi.invalidFiles().map { URL(fileURLWithPath: $0) }
        // swiftformat:disable acronyms
        lightThemeID = ffi.lightThemeId()
        darkThemeID = ffi.darkThemeId()
        // swiftformat:enable acronyms
        syncedRevision = ffi.revision()
    }

    /// 包装核心引擎持有的 ``FfiThemeEngine`` 句柄。
    ///
    /// - Parameter ffi: 底层 Rust 主题引擎句柄。
    package init(ffi: FfiThemeEngine) {
        hasEventBus = true
        self.ffi = ffi
        directory = URL(fileURLWithPath: ffi.directory(), isDirectory: true)
        themes = ffi.themes().map(EngineFFI.fromFFI)
        invalidFiles = ffi.invalidFiles().map { URL(fileURLWithPath: $0) }
        // swiftformat:disable acronyms
        lightThemeID = ffi.lightThemeId()
        darkThemeID = ffi.darkThemeId()
        // swiftformat:enable acronyms
        syncedRevision = ffi.revision()
    }

    /// 返回 Rust 内置标准主题列表。
    public static func builtin() -> [TextTheme] {
        ffiTextThemeBuiltin().map(EngineFFI.fromFFI)
    }

    /// 判断主题是否为受保护的预设。
    public func isPreset(_ theme: TextTheme) -> Bool {
        ffi.isPreset(theme: EngineFFI.toFFI(theme))
    }

    /// 重新扫描主题目录；底层修订号未变化时跳过跨 FFI 快照深拷贝。
    public func reload() {
        receivedBusEvent = false
        let changed = ffi.reload()
        let latestRevision = ffi.revision()

        if changed || latestRevision != syncedRevision, !hasEventBus || !receivedBusEvent {
            syncFromFFI()
            onChange?()
        }
    }

    /// 退役旧版默认主题并安装缺失或损坏的预设主题。
    public func installDefaultThemes() throws {
        try performThrowingMutation {
            try ffi.installDefaultThemes()
        }
    }

    /// 将指定主题设为浅色或深色外观选中项。
    public func select(_ identifier: String, dark: Bool) {
        performMutation {
            ffi.select(identifier: identifier, dark: dark)
        }
    }

    /// 基于内置对应外观主题新建主题并选中。
    @discardableResult
    public func create(named baseName: String, dark: Bool) throws -> TextTheme {
        let created = try performThrowingMutation {
            try ffi.create(baseName: baseName, dark: dark)
        }

        return EngineFFI.fromFFI(created)
    }

    /// 复制指定主题并选中副本。
    @discardableResult
    public func duplicate(_ identifier: String, dark: Bool) throws -> TextTheme? {
        let copied = try performThrowingMutation {
            try ffi.duplicate(identifier: identifier, dark: dark)
        }

        return copied.map(EngineFFI.fromFFI)
    }

    /// 返回指定主题标识对应的磁盘文件路径。
    public func fileURL(for identifier: String) -> URL? {
        ffi.filePath(identifier: identifier).map { URL(fileURLWithPath: $0) }
    }

    /// 更新指定主题并写回磁盘。
    public func update(_ theme: TextTheme) throws {
        try performThrowingMutation {
            try ffi.updateTheme(theme: EngineFFI.toFFI(theme))
        }
    }

    /// 基于显式观察基准更新主题并写回磁盘。
    public func update(basedOn expectedBase: TextTheme, _ theme: TextTheme) throws {
        try performThrowingMutation {
            try ffi.updateThemeBasedOn(
                expectedBase: EngineFFI.toFFI(expectedBase),
                theme: EngineFFI.toFFI(theme)
            )
        }
    }

    /// 修改指定标识的主题字体或配色并写回磁盘。
    public func update(_ identifier: String, _ change: (inout TextTheme) -> Void) throws {
        guard let base = themes.first(where: { $0.id == identifier }) else {
            return
        }

        var updated = base
        change(&updated)
        try update(basedOn: base, updated)
    }

    /// 重命名主题并移动磁盘文件。
    public func rename(_ identifier: String, to newName: String) throws {
        try performThrowingMutation {
            try ffi.rename(identifier: identifier, newName: newName)
        }
    }

    /// 基于显式观察基准重命名主题并移动磁盘文件。
    public func rename(from expectedBase: TextTheme, to newName: String) throws {
        try performThrowingMutation {
            try ffi.renameFrom(expectedBase: EngineFFI.toFFI(expectedBase), newName: newName)
        }
    }

    /// 删除指定主题文件。
    public func delete(_ identifier: String) throws {
        try performThrowingMutation {
            try ffi.delete(identifier: identifier)
        }
    }

    /// 基于确认删除时冻结的主题快照删除主题文件。
    public func delete(_ expectedBase: TextTheme) throws {
        try performThrowingMutation {
            try ffi.deleteTheme(expectedBase: EngineFFI.toFFI(expectedBase))
        }
    }

    /// 导入外部主题文件到主题目录。
    @discardableResult
    public func importTheme(at url: URL, replacing: Bool) throws -> TextTheme {
        let imported = try performThrowingMutation {
            try ffi.importTheme(path: url.path, replacing: replacing)
        }

        return EngineFFI.fromFFI(imported)
    }

    /// 两阶段主题导入阶段 1：读取并固定待导入主题，无冲突直接落盘，存在重名占用时返回确认凭证。
    public func prepareImport(at url: URL) throws -> ThemeImportPreparation {
        let prepared = try performThrowingMutation {
            try ffi.prepareImport(path: url.path)
        }

        return Self.fromFFI(prepared)
    }

    /// 两阶段主题导入阶段 2：在目录锁内核对原目标路径与基准未变更后，写入阶段 1 固定的待导入主题。
    @discardableResult
    public func confirmImport(_ pending: PendingThemeReplace) throws -> TextTheme {
        let imported = try performThrowingMutation {
            try ffi.confirmImport(pending: Self.toFFI(pending))
        }

        return EngineFFI.fromFFI(imported)
    }

    /// 在内存中补齐预设主题缺失的 `modified` 色并返回展示用主题。
    public func displayed(_ theme: TextTheme) -> TextTheme {
        EngineFFI.fromFFI(ffi.displayed(theme: EngineFFI.toFFI(theme)))
    }

    /// 按外观取当前有效主题。
    public func current(dark: Bool) -> TextTheme {
        EngineFFI.fromFFI(ffi.current(dark: dark))
    }

    /// 接收事件总线推送的主题变更事件并同步缓存。
    package func handleBusChanged() {
        receivedBusEvent = true
        syncFromFFI()
        onChange?()
    }

    /// 执行非抛出型状态修改并在未由总线同步时立即刷新缓存。
    private func performMutation(_ work: () -> Void) {
        receivedBusEvent = false
        work()

        if !hasEventBus || !receivedBusEvent {
            syncFromFFI()
            onChange?()
        }
    }

    /// 执行可抛出型状态修改，映射错误并在需要时刷新缓存。
    private func performThrowingMutation<T>(_ work: () throws -> T) throws -> T {
        receivedBusEvent = false

        do {
            let result = try work()

            if !hasEventBus || !receivedBusEvent {
                syncFromFFI()
                onChange?()
            }

            return result
        } catch {
            if !hasEventBus || !receivedBusEvent {
                syncFromFFI()
                onChange?()
            }

            throw EngineFFI.mapThemeError(error)
        }
    }

    /// 从 FFI 同步最新主题列表、无效文件与外观选择。
    private func syncFromFFI() {
        syncedRevision = ffi.revision()
        themes = ffi.themes().map(EngineFFI.fromFFI)
        invalidFiles = ffi.invalidFiles().map { URL(fileURLWithPath: $0) }
        // swiftformat:disable acronyms
        lightThemeID = ffi.lightThemeId()
        darkThemeID = ffi.darkThemeId()
        // swiftformat:enable acronyms
    }
}

// MARK: - FFI Conversion

extension HeadlessThemeEngine {
    /// 将 FFI 两阶段导入结果转为领域层 `ThemeImportPreparation`。
    private static func fromFFI(_ prepared: FfiThemeImportPreparation) -> ThemeImportPreparation {
        switch prepared {
        case .imported(let theme):
            return .imported(EngineFFI.fromFFI(theme))

        case .needsConfirmation(let pending):
            let baseline: PendingThemeReplace.Baseline =
                switch pending.baseline {
                case .validTheme(let id, let name, let displayed):
                    .validTheme(id: id, name: name, displayed: EngineFFI.fromFFI(displayed))

                case .invalidFile(let rawBytes):
                    .invalidFile(rawBytes: rawBytes)
                }

            return .needsConfirmation(
                PendingThemeReplace(
                    incoming: EngineFFI.fromFFI(pending.incoming),
                    destination: URL(fileURLWithPath: pending.destination),
                    baseline: baseline
                )
            )
        }
    }

    /// 将 Swift 确认凭证转为 FFI `FfiPendingThemeReplace`。
    private static func toFFI(_ pending: PendingThemeReplace) -> FfiPendingThemeReplace {
        let baseline: FfiPendingThemeReplaceBaseline =
            switch pending.baseline {
            case .validTheme(let id, let name, let displayed):
                .validTheme(id: id, name: name, displayed: EngineFFI.toFFI(displayed))

            case .invalidFile(let rawBytes):
                .invalidFile(rawBytes: rawBytes)
            }

        return FfiPendingThemeReplace(
            incoming: EngineFFI.toFFI(pending.incoming),
            destination: pending.destination.path,
            baseline: baseline
        )
    }
}
