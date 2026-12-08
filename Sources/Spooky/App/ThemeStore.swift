import Foundation
import Observation
import SpookyDomain

// MARK: - ThemeStore

/// Themes 目录里的主题与两种外观的主题选择。
///
/// 一个主题一个文件，文件名取主题名称；浅色、深色外观分别记住所选主题的标识。
/// 内置主题和本机 Xcode 的预设在 App 启动时写入，可以编辑，但不能改名和删除。
@MainActor
@Observable
final class ThemeStore {
    /// 主题所在的目录，首次写入时创建。
    let directory: URL

    /// 列表顺序：按名称排序的全部主题。
    private(set) var themes: [TextTheme] = []

    /// 无法解码，或无法保存独立名称、标识的主题文件。
    private(set) var invalidFiles: [URL] = []

    /// 浅色外观所选主题的标识；nil 表示按名称使用浅色外观的默认主题。
    private(set) var lightThemeID: String? = nil

    /// 深色外观所选主题的标识；nil 表示按名称使用深色外观的默认主题。
    private(set) var darkThemeID: String? = nil

    /// 记录外观选择的持久化端口，测试可注入内存实现或临时域。
    @ObservationIgnored
    private let persistence: any PersistencePort

    /// 要安装并按名称保护的预设，包括随 App 分发的主题与本机 Xcode 主题。
    @ObservationIgnored
    private let presets: [TextTheme]

    /// 主题标识到所在文件的对应；手动放进目录的文件，文件名可能与主题名称不同。
    @ObservationIgnored
    private var files: [String: URL] = [:]

    /// 记录可用预设，读取持久化端口里的外观选择与目录里的主题文件。
    ///
    /// - Parameters:
    ///   - directory: 主题所在的目录。
    ///   - persistence: 记录外观选择的持久化端口。
    ///   - additionalPresets: 从本机读取的额外预设。
    init(directory: URL, persistence: any PersistencePort, additionalPresets: [TextTheme] = []) {
        self.directory = directory
        self.persistence = persistence
        presets = TextTheme.builtin + additionalPresets

        lightThemeID = persistence.string(forKey: Self.lightKey)
        darkThemeID = persistence.string(forKey: Self.darkKey)
        reload()
    }

    /// 按名称识别受保护的预设；它们可以编辑，不能改名、删除。
    func isPreset(_ theme: TextTheme) -> Bool {
        presets.contains { Self.nameKey($0.name) == Self.nameKey(theme.name) }
    }

    /// 重新读取 Themes 目录，为外部放入的同名或同标识主题保存独立的名称与标识。
    func reload() {
        let urls =
            (try? FileManager.default.contentsOfDirectory(
                at: directory,
                includingPropertiesForKeys: nil,
                options: [.skipsHiddenFiles]
            )) ?? []

        var invalid: [URL] = []
        let candidates = urls
            .filter { $0.pathExtension.lowercased() == TextTheme.fileExtension }
            .sorted { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }
            .compactMap { url -> (url: URL, theme: TextTheme)? in
                guard let data = try? Data(contentsOf: url), let theme = try? TextTheme.decode(data) else {
                    invalid.append(url)
                    return nil
                }

                return (url, theme)
            }

        // 原来使用这一标识的文件优先。首次读取时优先登记与主题同名的文件。
        // Finder 给副本起的文件名即使排在原件前面，原件也保留名称、标识及外观选择。
        let ordered = candidates.sorted {
            reloadPriority(for: $0.theme, at: $0.url) < reloadPriority(for: $1.theme, at: $1.url)
        }

        var occupiedNames = Set(ordered.map { Self.nameKey($0.theme.name) })
        var loadedNames: Set<String> = []
        var loadedFiles: [String: URL] = [:]
        var loaded: [TextTheme] = []

        for (url, original) in ordered {
            var theme = original

            if loadedNames.contains(Self.nameKey(theme.name)) {
                let baseName = AppLocalization.text("themes.copyName", theme.name)
                theme.name = Self.uniqueName(baseName) { occupiedNames.contains(Self.nameKey($0)) }
                occupiedNames.insert(Self.nameKey(theme.name))
            }

            if loadedFiles[theme.id] != nil {
                theme.id = UUID().uuidString
            }

            // 只在发生冲突时写回原路径，让副本之后可独立编辑、选用和重新加载。
            if theme != original, (try? theme.encoded().write(to: url, options: .atomic)) == nil {
                invalid.append(url)
                continue
            }

            loadedNames.insert(Self.nameKey(theme.name))
            loadedFiles[theme.id] = url
            loaded.append(theme)
        }

        files = loadedFiles
        let sortedThemes = Self.sorted(loaded)
        let sortedInvalidFiles = invalid.sorted {
            $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending
        }

        if themes != sortedThemes {
            themes = sortedThemes
        }

        if invalidFiles != sortedInvalidFiles {
            invalidFiles = sortedInvalidFiles
        }
    }

    /// 把可用预设写进 Themes 目录，App 启动时调用。
    ///
    /// 先清理较早版本写入的 Default 与 Default (Dark)，再逐个写入预设：
    /// 这个名称的文件缺少，或者读不出、解码失败时，用原始预设写入原位置；已有这个名称的主题时不另写一份。
    /// 文件名被一份能加载、名称不同的主题占着时跳过；文件在 Finder 里被删掉后，下次启动重新写入。
    func installDefaultThemes() throws {
        try retireLegacyDefaults()

        for var theme in presets {
            // 已有这个名称的主题时不另写一份。
            if themes.contains(where: { Self.nameKey($0.name) == Self.nameKey(theme.name) }) {
                continue
            }

            let standard = directory.appending(path: TextTheme.fileName(for: theme.name))

            // 无法加载的同名文件沿用它原来的文件名覆盖，文件名只差大小写时也不另起一份。
            let url = invalidFiles.first { Self.sameFile($0, standard) } ?? standard
            let loadable = (try? Data(contentsOf: url)).flatMap { try? TextTheme.decode($0) } != nil

            guard !loadable else {
                continue
            }

            // 目录里另一个主题仍用着预设的标识时，新写入的这份换一个标识，两份文件不共用标识。
            if themes.contains(where: { $0.id == theme.id }) {
                theme.id = UUID().uuidString
            }

            try write(theme, to: url)
        }
    }

    /// 把主题设为一种外观的所选主题。
    func select(_ identifier: String, dark: Bool) {
        if dark {
            darkThemeID = identifier
        } else {
            lightThemeID = identifier
        }

        persistence.set(identifier, forKey: dark ? Self.darkKey : Self.lightKey)
    }

    /// 以资源里这一外观的内置主题为底新建主题，并设为这一外观的所选主题。
    ///
    /// - Parameters:
    ///   - baseName: 新主题的默认名称；已被占用时依次加上 2、3……
    ///   - dark: 新建时所在的外观。
    @discardableResult
    func create(named baseName: String, dark: Bool) throws -> TextTheme {
        var theme = TextTheme.builtin[dark ? 1 : 0]
        theme.id = UUID().uuidString
        theme.name = Self.uniqueName(baseName) { isNameInUse($0, except: nil) }

        try write(theme, to: directory.appending(path: TextTheme.fileName(for: theme.name)))
        select(theme.id, dark: dark)
        return theme
    }

    /// 复制源主题的字体、颜色与字形，为当前外观选用可独立编辑的副本。
    func duplicate(_ identifier: String, dark: Bool) throws {
        // 副本不是预设：源主题显示时补上的颜色一并写进副本，两者显示得一样。
        guard var theme = themes.first(where: { $0.id == identifier }).map(displayed) else {
            return
        }

        // 副本使用新标识与独立文件，原件和占用目标文件名的文件都保留。
        let baseName = AppLocalization.text("themes.copyName", theme.name)
        theme.id = UUID().uuidString
        theme.name = Self.uniqueName(baseName) { isNameInUse($0, except: nil) }
        let url = directory.appending(path: TextTheme.fileName(for: theme.name))

        try write(theme, to: url, options: .withoutOverwriting)
        select(theme.id, dark: dark)
    }

    /// 用实际存放的位置定位主题，包括文件名与主题名称不同的文件。
    func fileURL(for identifier: String) -> URL? {
        files[identifier]
    }

    /// 修改主题的字体或颜色并写回文件；目录里没有这个主题时不做改动。
    func update(_ identifier: String, _ change: (inout TextTheme) -> Void) throws {
        guard
            let index = themes.firstIndex(where: { $0.id == identifier }),
            let url = files[identifier]
        else { return }

        var theme = themes[index]
        change(&theme)
        try write(theme, to: url)
    }

    /// 改名并把文件移到新名称；内置主题、名称为空或未变时不做改动。
    func rename(_ identifier: String, to newName: String) throws {
        let name = newName.trimmingCharacters(in: .whitespacesAndNewlines)

        guard
            let index = themes.firstIndex(where: { $0.id == identifier }),
            let url = files[identifier],
            !isPreset(themes[index]),
            !name.isEmpty,
            name != themes[index].name
        else { return }

        guard !isNameInUse(name, except: identifier) else {
            throw ThemeStoreError.nameInUse(name)
        }

        var theme = themes[index]
        theme.name = name

        // 先在原文件写入新名称，再移动文件：只改大小写时新旧路径指向同一个文件，不能写新删旧。
        try write(theme, to: url)

        let destination = directory.appending(path: TextTheme.fileName(for: name))

        guard destination.lastPathComponent != url.lastPathComponent else {
            return
        }

        try FileManager.default.moveItem(at: url, to: destination)
        files[identifier] = destination
    }

    /// 删除主题的文件；内置主题不做改动。
    ///
    /// 选着它的外观按名称回到同外观的默认主题，两种外观都选它时各自回退。
    ///
    /// - Parameter identifier: 要删除的主题。
    func delete(_ identifier: String) throws {
        guard
            let url = files[identifier],
            let theme = themes.first(where: { $0.id == identifier }),
            !isPreset(theme)
        else { return }

        try FileManager.default.removeItem(at: url)
        files[identifier] = nil
        themes.removeAll { $0.id == identifier }

        // 清掉指向它的外观选择，这一外观按名称回到内置主题；之后导入同标识的主题也不会被直接选用。
        if lightThemeID == identifier {
            lightThemeID = nil
            persistence.removeObject(forKey: Self.lightKey)
        }

        if darkThemeID == identifier {
            darkThemeID = nil
            persistence.removeObject(forKey: Self.darkKey)
        }
    }

    /// 导入一份主题文件，复制到 Themes 目录。
    ///
    /// 与已有主题同名时，不覆盖就抛出 `fileExists`。覆盖时沿用被覆盖主题的标识，外观选择不变。
    /// 标识与其它主题重复时换成新的标识。
    ///
    /// - Parameters:
    ///   - url: 要导入的文件。
    ///   - replacing: 用户已确认覆盖同名主题。
    @discardableResult
    func importTheme(at url: URL, replacing: Bool) throws -> TextTheme {
        var theme = try TextTheme.decode(Data(contentsOf: url))
        theme.name = theme.name.trimmingCharacters(in: .whitespacesAndNewlines)

        let existing = themes.first { Self.nameKey($0.name) == Self.nameKey(theme.name) }
        let standard = directory.appending(path: TextTheme.fileName(for: theme.name))
        let destination: URL

        // 手动放进目录的文件名可以和主题名不同。用独立路径保存导入的主题，保留占用文件名的另一套配色。
        if let existing, let url = files[existing.id] {
            destination = url
        } else if files.values.contains(where: { Self.sameFile($0, standard) }) {
            let name = Self.uniqueName(theme.name) { isNameInUse($0, except: nil) }
            destination = directory.appending(path: TextTheme.fileName(for: name))
        } else {
            destination = standard
        }

        // 同名的主题与占着这个文件名的无法加载的文件，都要用户确认后才覆盖。
        let occupied = existing != nil || invalidFiles.contains { Self.sameFile($0, destination) }

        if occupied, !replacing {
            throw ThemeStoreError.fileExists(destination)
        }

        if let existing {
            theme.id = existing.id
        } else if themes.contains(where: { $0.id == theme.id }) {
            theme.id = UUID().uuidString
        }

        try write(theme, to: destination)
        return theme
    }

    /// 清理较早版本写入的 Default 与 Default (Dark)，它们的位置由内置的 GitHub 主题接替。
    ///
    /// 字体、字号与全部颜色都等于某一版写入时的内容，就是用户没改过的，删掉文件；
    /// 改过的保留为普通主题，可以改名、删除，它所在的外观还没选过主题时选中它，文本区的样子不变。
    private func retireLegacyDefaults() throws {
        for (appearance, versions) in Self.legacyDefaults {
            guard
                let name = versions.first?.name,
                let theme = themes.first(where: { Self.nameKey($0.name) == Self.nameKey(name) }),
                let url = files[theme.id]
            else { continue }

            let dark = appearance == "dark"

            let untouched = versions.contains {
                $0.fontName == theme.fontName
                    && $0.fontSize == theme.fontSize
                    && $0.colors == theme.colors
                    && theme.fontStyles.isEmpty
            }

            guard untouched else {
                if (dark ? darkThemeID : lightThemeID) == nil {
                    select(theme.id, dark: dark)
                }

                continue
            }

            try FileManager.default.removeItem(at: url)
            files[theme.id] = nil
            themes.removeAll { $0.id == theme.id }
        }
    }

    /// 写入主题文件并更新列表；目录不存在时先创建。
    private func write(_ theme: TextTheme, to url: URL, options: Data.WritingOptions = .atomic) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try theme.encoded().write(to: url, options: options)

        files[theme.id] = url
        themes = Self.sorted(themes.filter { $0.id != theme.id } + [theme])

        // 覆盖了无法加载的文件时，它已换成可用的主题。
        invalidFiles.removeAll { Self.sameFile($0, url) }
    }

    /// 主题名或对应的文件名是否被占用。实际文件名可能与主题名不同。
    private func isNameInUse(_ name: String, except identifier: String?) -> Bool {
        let key = Self.nameKey(name)
        let usedByTheme = themes.contains { $0.id != identifier && Self.nameKey($0.name) == key }
        let usedByFile = files.contains { $0.key != identifier && $0.value.lastPathComponent.lowercased() == key }
            || invalidFiles.contains { $0.lastPathComponent.lowercased() == key }

        return usedByTheme || usedByFile
    }

    /// 加载时保留已有文件与标识的对应，名称和文件名一致的主题其次。
    private func reloadPriority(for theme: TextTheme, at url: URL) -> Int {
        if let previous = files[theme.id], Self.sameFile(previous, url) {
            return 0
        }

        return url.lastPathComponent.lowercased() == Self.nameKey(theme.name) ? 1 : 2
    }
}

// MARK: - Presets

extension ThemeStore {
    /// 文本区与 Themes 页显示的主题：预设缺少修改色时取这个预设现在的值，主题文件保持原样。
    ///
    /// 较早写入目录的预设没有修改色。内置主题取资源里的值，Xcode 预设取它沿用的同外观 GitHub 默认主题的值；
    /// 不是预设的主题缺少修改色时，由文本区改用命名色。
    func displayed(_ theme: TextTheme) -> TextTheme {
        guard
            theme.colors["modified"] == nil,
            let preset = presets.first(where: { Self.nameKey($0.name) == Self.nameKey(theme.name) })
        else { return theme }

        var theme = theme
        theme.colors["modified"] = preset.colors["modified"]
        return theme
    }
}

// MARK: - Helpers

extension ThemeStore {
    /// 浅色外观所选主题的偏好键。
    private static let lightKey = "lightTheme"

    /// 深色外观所选主题的偏好键。
    private static let darkKey = "darkTheme"

    /// 较早版本写进 Themes 目录的 Default 与 Default (Dark) 各版的内容，按外观（`light`、`dark`）分组。
    static let legacyDefaults: [String: [TextTheme]] = {
        guard
            let url = Bundle.module.url(forResource: "LegacyBuiltinThemes", withExtension: "json"),
            let data = try? Data(contentsOf: url),
            let themes = try? JSONDecoder().decode([String: [TextTheme]].self, from: data)
        else { preconditionFailure("较早的内置主题资源无法读取") }

        return themes
    }()

    /// 在名称后依次加上 2、3……直到找到可用名称。
    private static func uniqueName(_ base: String, isTaken: (String) -> Bool) -> String {
        var name = base
        var number = 2

        while isTaken(name) {
            name = base + " " + String(number)
            number += 1
        }

        return name
    }

    /// 主题按名称的自然顺序排列。
    private static func sorted(_ themes: [TextTheme]) -> [TextTheme] {
        themes.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    /// 比较重名用的键：主题名称对应的文件名，不区分大小写，与 APFS 默认的文件名规则一致。
    private static func nameKey(_ name: String) -> String {
        TextTheme.fileName(for: name.trimmingCharacters(in: .whitespacesAndNewlines)).lowercased()
    }

    /// 同一目录下的两个文件名是否指向同一个文件，不区分大小写。
    private static func sameFile(_ lhs: URL, _ rhs: URL) -> Bool {
        lhs.lastPathComponent.lowercased() == rhs.lastPathComponent.lowercased()
    }
}
