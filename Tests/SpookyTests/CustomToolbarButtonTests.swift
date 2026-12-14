import AppKit
import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - CustomToolbarButtonTests

/// 工具栏的自定义按钮：脚本怎样运行、拿到哪些变量，按钮怎样保存，以及工具栏上的标签、点按、编辑与删除。
@MainActor
struct CustomToolbarButtonTests {
    /// 用户在一个框里写脚本，换语言只靠第一行的 `#!`；脚本在仓库根目录运行，失败时错误框里要有输出与退出状态，
    /// 解释器不存在时系统只说脚本文件找不到，要写出 `#!` 这一行才看得出是哪个解释器。
    @Test("脚本按 #! 选解释器、在仓库根目录运行，失败时留下输出与结束的状态")
    func runsScripts() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let variables = CustomToolbarScript.variables(location: location, branch: nil, remotes: [])

        // 没有 #! 时交给 zsh，工作目录是仓库根目录
        try await CustomToolbarScript.run(
            #"print -r -- "$ZSH_VERSION|$(pwd -P)|$SPOOKY_REPOSITORY_PATH" > zsh.txt"#,
            variables: variables,
            location: location
        ) { _ in }

        let zsh = try String(contentsOf: directory.appending(path: "zsh.txt"), encoding: .utf8)

        let fields = zsh
            .trimmingCharacters(in: .newlines)
            .split(separator: "|", omittingEmptySubsequences: false)
            .map(String.init)

        try #require(fields.count == 3)

        #expect(!fields[0].isEmpty)
        #expect(fields[2] == directory.path)

        // pwd -P 给出的是 /private/var 下的真实路径，两边按同一方式解析链接后比较
        #expect(
            URL(fileURLWithPath: fields[1]).resolvingSymlinksInPath().path
                == directory.resolvingSymlinksInPath().path
        )

        // 以 #! 开头时由这一行选解释器
        try await CustomToolbarScript.run(
            "#!/bin/bash\nprintf '%s' \"$BASH_VERSION\" > bash.txt\n",
            variables: variables,
            location: location
        ) { _ in }

        #expect(try !String(contentsOf: directory.appending(path: "bash.txt"), encoding: .utf8).isEmpty)

        // 以非零状态退出：原文是输出，空一行后是退出状态
        let failure = await #expect(throws: CustomToolbarScriptError.self) {
            try await CustomToolbarScript.run(
                "echo broken\nexit 3",
                variables: variables,
                location: location
            ) { _ in }
        }

        #expect(failure?.diagnostic == "broken\n\n" + AppLocalization.text("toolbarButtons.error.status", Int32(3)))

        // 解释器不存在时启动失败，原文先写 #! 这一行
        let missing = await #expect(throws: CustomToolbarScriptError.self) {
            try await CustomToolbarScript.run(
                "#!/nonexistent/interpreter\n",
                variables: variables,
                location: location
            ) { _ in }
        }

        #expect(try #require(missing).diagnostic.hasPrefix("#!/nonexistent/interpreter\n"))
        // 环境变量映射与清洗：界面状态变量按命令行参数取值写入，缺省时不设并清掉继承的同名变量
        let uiVariables = CustomToolbarScript.variables(
            location: location,
            branch: nil,
            remotes: [],
            diffView: .sideBySide,
            sidebarMode: .floating,
            sidebarVisible: false
        )

        #expect(uiVariables[.diffView] == "side-by-side")
        #expect(uiVariables[.sidebarMode] == "floating")
        #expect(uiVariables[.sidebarVisible] == "0")

        let clearedEnvironment = CustomToolbarScript.environment(
            inherited: [
                CustomToolbarScript.Variable.diffView.rawValue: "side-by-side",
                CustomToolbarScript.Variable.sidebarMode.rawValue: "floating",
                CustomToolbarScript.Variable.sidebarVisible.rawValue: "1",
            ],
            local: [:],
            variables: variables
        )

        #expect(clearedEnvironment[CustomToolbarScript.Variable.diffView.rawValue] == nil)
        #expect(clearedEnvironment[CustomToolbarScript.Variable.sidebarMode.rawValue] == nil)
        #expect(clearedEnvironment[CustomToolbarScript.Variable.sidebarVisible.rawValue] == nil)
    }

    /// 脚本用 `spooky` 命令要 Spooky 发通知、弹对话框，或切换 Diff 视图与侧边栏模式及显隐：
    /// 参数里的换行、引号与反斜杠原样传到，请求按调用的先后到达；
    /// 用错时写出用法、以 2 退出，脚本照常往下走，用法会出现在失败时的输出里；
    /// 命令与 `SPOOKY_*` 变量一样只在脚本的环境里，终端等别的环境用不了它。
    @Test("spooky 命令：参数原样传到、按先后到达，用错时写出用法并以 2 退出，只在脚本的环境里")
    func commands() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let recorder = RequestRecorder()

        try await CustomToolbarScript.run(
            """
            spooky notify "Deployed" "main → staging"
            spooky dialog "Result" "" $'line 1\\nline "2" \\\\ back'
            spooky dialog "Only title"
            spooky diff-view side-by-side
            spooky diff-view unified
            spooky diff-view toggle
            spooky sidebar floating
            spooky sidebar fixed
            spooky sidebar toggle
            spooky sidebar hide
            spooky sidebar show
            spooky sidebar toggle-visibility
            spooky notify 2> usage.txt
            print -r -- $? >> usage.txt
            spooky diff-view invalid 2> diff-usage.txt
            print -r -- $? >> diff-usage.txt
            spooky diff-view toggle extra 2>> diff-usage.txt
            print -r -- $? >> diff-usage.txt
            spooky sidebar 2> sidebar-usage.txt
            print -r -- $? >> sidebar-usage.txt
            spooky sidebar hidden 2>> sidebar-usage.txt
            print -r -- $? >> sidebar-usage.txt
            command -v spooky > command.txt
            """,
            variables: [:],
            location: .local(path: directory.path)
        ) { recorder.requests.append($0) }

        await until { recorder.requests.count == 12 }

        #expect(
            recorder.requests == [
                .notify(title: "Deployed", body: "main → staging"),
                .dialog(title: "Result", message: "", content: "line 1\nline \"2\" \\ back"),
                .dialog(title: "Only title", message: "", content: ""),
                .diffView(.sideBySide),
                .diffView(.unified),
                .diffView(.toggle),
                .sidebar(.floating),
                .sidebar(.fixed),
                .sidebar(.toggle),
                .sidebar(.hide),
                .sidebar(.show),
                .sidebar(.toggleVisibility),
            ]
        )

        // 解析器直接拒绝缺参、多参或未知取值的视图与侧边栏请求
        #expect(CustomToolbarScript.Request(arguments: ["diff-view"]) == nil)
        #expect(CustomToolbarScript.Request(arguments: ["diff-view", "split"]) == nil)
        #expect(CustomToolbarScript.Request(arguments: ["diff-view", "toggle", "extra"]) == nil)
        #expect(CustomToolbarScript.Request(arguments: ["sidebar"]) == nil)
        #expect(CustomToolbarScript.Request(arguments: ["sidebar", "hidden"]) == nil)
        #expect(CustomToolbarScript.Request(arguments: ["sidebar", "show", "extra"]) == nil)

        // 参数错误：用法包含全部子命令，写到标准错误，退出状态都是 2
        let expectedUsage = """
            usage: spooky notify <title> [<body>]
                   spooky dialog <title> [<message>] [<content>]
                   spooky diff-view <unified|side-by-side|toggle>
                   spooky sidebar <fixed|floating|toggle|show|hide|toggle-visibility>

            """

        let usage = try String(contentsOf: directory.appending(path: "usage.txt"), encoding: .utf8)
        let diffUsage = try String(contentsOf: directory.appending(path: "diff-usage.txt"), encoding: .utf8)
        let sidebarUsage = try String(contentsOf: directory.appending(path: "sidebar-usage.txt"), encoding: .utf8)

        #expect(usage == expectedUsage + "2\n")
        #expect(diffUsage == expectedUsage + "2\n" + expectedUsage + "2\n")
        #expect(sidebarUsage == expectedUsage + "2\n" + expectedUsage + "2\n")

        // 只在脚本的环境里：Spooky 自己的 PATH 里没有命令所在的目录，脚本结束后命令也不在了
        let command = try String(contentsOf: directory.appending(path: "command.txt"), encoding: .utf8)
            .trimmingCharacters(in: .newlines)

        try #require(command.hasSuffix("/bin/spooky"))

        let commands = URL(fileURLWithPath: command).deletingLastPathComponent().path

        let path = (ProcessInfo.processInfo.environment["PATH"] ?? "")
            .split(separator: ":")
            .map(String.init)

        #expect(!path.contains(commands))
        #expect(!FileManager.default.fileExists(atPath: command))
    }
}

// MARK: CustomToolbarButtonTests.RequestRecorder

extension CustomToolbarButtonTests {
    /// 记下脚本发来的请求。
    @MainActor
    final class RequestRecorder {
        /// 按到达的先后记下的请求。
        var requests: [CustomToolbarScript.Request] = []
    }
}
