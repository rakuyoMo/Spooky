import AppKit
import SpookyMacAdapters

// MARK: - CustomTerminal

/// General 页添加的其他终端：不在内置列表里的终端 App，以及本机与服务器两种仓库各自的启动方式。
///
/// 同一时间只保存一个，以 JSON 存在偏好 `customTerminal` 里；`terminalApplication` 取 `selectionTag` 时选中它。
struct CustomTerminal: Codable, Equatable {
    /// 偏好键，值为配置的 JSON。
    static let key = "customTerminal"

    /// `terminalApplication` 选中其他终端时的取值，不是任何 Bundle Identifier。
    static let selectionTag = "custom"

    /// App 包（`.app`）的绝对路径。
    var application: String

    /// “运行程序” 时启动的程序的绝对路径，本机与服务器仓库共用。
    var program: String

    /// 本机仓库的启动方式。
    var local: Launch

    /// 服务器仓库的启动方式；界面上不提供 “交给 App 打开目录”。
    var remote: Launch

    /// App 的名称，取自包名，不带 `.app`。
    ///
    /// - Parameter application: App 包的路径。
    static func displayName(of application: String) -> String {
        URL(fileURLWithPath: application).deletingPathExtension().lastPathComponent
    }
}

// MARK: - Launch

extension CustomTerminal {
    /// 一种仓库的启动方式与 “运行程序” 时的参数模板。
    struct Launch: Codable, Equatable {
        /// 启动方式。
        var method: Method

        /// 参数模板：按空白与引号切成参数，占位符换成目标位置；只在 “运行程序” 时使用。
        var arguments: String
    }

    /// 打开终端的方式。
    enum Method: String, Codable {
        /// 把目标目录交给 App 打开，只用于本机仓库。
        case openDirectory

        /// 以启动程序和展开后的参数起一个进程。
        case runProgram

        /// 只把 App 打开，目标位置由用户自己粘贴。
        case launchOnly
    }

    /// 这个位置所属那类仓库的启动方式。
    ///
    /// - Parameter location: 要在终端中打开的位置。
    func launch(for location: RepositoryLocation) -> Launch {
        switch location {
        case .local: local
        case .remote: remote
        }
    }
}

// MARK: - Arguments

extension CustomTerminal {
    /// 本机仓库参数模板里的占位符，换成目标目录的路径。
    static let directoryPlaceholder = "{directory}"

    /// 服务器仓库参数模板里的占位符，换成交互式 SSH 命令。
    static let commandPlaceholder = "{command}"

    /// 把参数模板展开成参数：先按空白与引号切分，再在每个参数里替换占位符。
    ///
    /// 空白分隔参数；单引号或双引号括起的内容原样属于同一个参数，空白也算在内，引号本身去掉，括起空内容是一个空参数。
    /// 两种引号行为相同，没有转义：要写某种引号字符，就用另一种引号括起来；没闭合的引号延续到模板末尾。
    ///
    /// 替换进去的值不再切分，也不解析引号，所以含空格、引号或 `$` 时仍是一个完整的参数。
    ///
    /// - Parameters:
    ///   - template: 参数模板。
    ///   - placeholder: 要替换的占位符。
    ///   - value: 占位符换成的值。
    static func arguments(
        _ template: String,
        replacing placeholder: String,
        with value: String
    ) -> [String] {
        var arguments: [String] = []
        var current = ""

        // 括起空内容的引号也算一个参数，所以另用标记，不看 current 是否为空
        var hasCurrent = false

        // 正在括起内容的引号字符；不在引号里时为 nil
        var quote: Character? = nil

        for character in template {
            // 引号里的内容原样收下，直到遇到同一种引号
            if let opening = quote {
                if character == opening {
                    quote = nil
                } else {
                    current.append(character)
                }

                continue
            }

            // 引号只界定内容，本身不进参数；紧挨着的文字仍属于同一个参数
            if character == "'" || character == "\"" {
                quote = character
                hasCurrent = true

                continue
            }

            // 引号外的空白结束当前参数
            if character.isWhitespace {
                if hasCurrent {
                    arguments.append(current)
                    current = ""
                    hasCurrent = false
                }

                continue
            }

            current.append(character)
            hasCurrent = true
        }

        // 模板末尾的参数没有空白收尾；没闭合的引号也在这里结束
        if hasCurrent {
            arguments.append(current)
        }

        return arguments.map { $0.replacingOccurrences(of: placeholder, with: value) }
    }
}

// MARK: - Persistence

extension CustomTerminal {
    /// 解开偏好里存的 JSON；没有或解不开时为 nil。
    ///
    /// - Parameter data: 偏好 `customTerminal` 的值。
    static func decode(_ data: Data?) -> CustomTerminal? {
        data.flatMap { try? JSONDecoder().decode(CustomTerminal.self, from: $0) }
    }

    /// 已保存的其他终端；没有或解不开时为 nil。
    ///
    /// - Parameter defaults: 读取的偏好，测试使用独立的域。
    static func saved(in defaults: UserDefaults = .standard) -> CustomTerminal? {
        decode(defaults.data(forKey: key))
    }

    /// 选中的其他终端：`terminalApplication` 是标记值且配置能读出时才有，否则沿用内置终端。
    ///
    /// - Parameter defaults: 读取的偏好，测试使用独立的域。
    static func selected(in defaults: UserDefaults = .standard) -> CustomTerminal? {
        guard defaults.string(forKey: TerminalApplication.key) == selectionTag else {
            return nil
        }

        return saved(in: defaults)
    }

    /// 选中的其他终端对这类仓库只能启动时返回它：“在终端中打开” 要先提示用户自己粘贴目标位置。
    ///
    /// - Parameters:
    ///   - location: 要在终端中打开的位置。
    ///   - defaults: 读取的偏好，测试使用独立的域。
    static func launchOnly(
        for location: RepositoryLocation,
        in defaults: UserDefaults = .standard
    ) -> CustomTerminal? {
        guard
            let terminal = selected(in: defaults),
            terminal.launch(for: location).method == .launchOnly
        else {
            return nil
        }

        return terminal
    }

    /// 保存这个配置，替换已有的其他终端，并选中它。
    ///
    /// - Parameter defaults: 写入的偏好，测试使用独立的域。
    func save(in defaults: UserDefaults = .standard) {
        guard let data = try? JSONEncoder().encode(self) else {
            return
        }

        defaults.set(data, forKey: Self.key)
        defaults.set(Self.selectionTag, forKey: TerminalApplication.key)
    }
}

// MARK: - TerminalLauncher + CustomTerminal

extension TerminalLauncher {
    /// 用其他终端打开位置：按这类仓库的启动方式交出目录、运行程序或只启动 App。
    ///
    /// - Parameters:
    ///   - location: 要在终端中打开的位置。
    ///   - terminal: 选中的其他终端。
    static func open(_ location: RepositoryLocation, in terminal: CustomTerminal) async throws {
        let application = URL(fileURLWithPath: terminal.application)

        guard FileManager.default.fileExists(atPath: application.path) else {
            throw TerminalLaunchError(
                diagnostic: AppLocalization.text(
                    "terminal.notInstalled",
                    CustomTerminal.displayName(of: terminal.application)
                )
            )
        }

        let launch = terminal.launch(for: location)

        switch (launch.method, location.localURL) {
        case (.openDirectory, let directory?):
            _ = try await NSWorkspace.shared.open(
                [directory],
                withApplicationAt: application,
                configuration: .init()
            )

        case (.runProgram, _):
            try run(terminal.program, arguments: arguments(launch.arguments, for: location))

        // 服务器仓库没有本机目录可交，与 “只启动” 相同
        case (.openDirectory, nil), (.launchOnly, _):
            _ = try await NSWorkspace.shared.openApplication(at: application, configuration: .init())
        }
    }
}

// MARK: - Private

extension TerminalLauncher {
    /// 展开参数模板：本机仓库替换目标目录，服务器仓库替换交互式 SSH 命令。
    private static func arguments(_ template: String, for location: RepositoryLocation) -> [String] {
        switch location {
        case .local(let path):
            CustomTerminal.arguments(
                template,
                replacing: CustomTerminal.directoryPlaceholder,
                with: path
            )

        case .remote:
            CustomTerminal.arguments(
                template,
                replacing: CustomTerminal.commandPlaceholder,
                with: location.terminalCommand
            )
        }
    }

    /// 起一个进程后不等它结束：启动程序可能就是终端本身，会一直运行到窗口关闭。
    ///
    /// 只有进程起不来时才失败，诊断是系统给的说明。
    private static func run(_ program: String, arguments: [String]) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: program)
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice

        do {
            try process.run()
        } catch {
            throw TerminalLaunchError(diagnostic: error.localizedDescription)
        }
    }
}
