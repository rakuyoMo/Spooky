import Foundation
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - CustomTerminalTests

/// General 页添加的其他终端：参数模板的展开、配置的保存与选中，以及只能启动时提示的内容。
struct CustomTerminalTests {
    /// 参数模板先按空白与引号切分再替换占位符：引号括起的内容连空白算同一个参数，两种引号互不转义，
    /// 空内容是空参数，没闭合的引号延续到末尾；替换进去的目录或 SSH 命令含空格、引号与 `$` 时仍是一个完整的参数，
    /// 不会被切开、解析引号或被 shell 解释；占位符可以嵌在参数中间，也可以在引号里。
    @Test("参数模板按空白与引号切分，占位符换成的值是一个完整的参数")
    func argumentTemplates() {
        let directory = "/tmp/仓 库'\"$HOME"

        #expect(
            CustomTerminal.arguments(
                "  --working-directory\t{directory}  ",
                replacing: CustomTerminal.directoryPlaceholder,
                with: directory
            ) == ["--working-directory", directory]
        )

        // 占位符嵌在参数中间
        #expect(
            CustomTerminal.arguments(
                "start --cwd={directory}",
                replacing: CustomTerminal.directoryPlaceholder,
                with: directory
            ) == ["start", "--cwd=" + directory]
        )

        // 完整的交互式 SSH 命令换进去后仍是一个参数
        let command = RepositoryLocation.remote(host: "alias", path: "/srv/my repo").terminalCommand

        #expect(
            CustomTerminal.arguments(
                "-e /bin/sh -c {command}",
                replacing: CustomTerminal.commandPlaceholder,
                with: command
            ) == ["-e", "/bin/sh", "-c", command]
        )

        // 模板里没有占位符时只按空白切分
        #expect(
            CustomTerminal.arguments(
                "--new-window  -q",
                replacing: CustomTerminal.directoryPlaceholder,
                with: directory
            ) == ["--new-window", "-q"]
        )

        // 引号括起的内容连空白算同一个参数，引号本身去掉；引号与前后的文字连成一个参数
        #expect(
            CustomTerminal.arguments(
                "--title \"My  Term\" 'a b' --name=\"x y\"z",
                replacing: CustomTerminal.directoryPlaceholder,
                with: directory
            ) == ["--title", "My  Term", "a b", "--name=x yz"]
        )

        // 括起空内容的引号是一个空参数
        #expect(
            CustomTerminal.arguments(
                "--class \"\" '' -q",
                replacing: CustomTerminal.directoryPlaceholder,
                with: directory
            ) == ["--class", "", "", "-q"]
        )

        // 两种引号互相包含，没有转义；没闭合的引号延续到模板末尾
        #expect(
            CustomTerminal.arguments(
                "\"it's here\" 'say \"hi\"' -e \"open  end ",
                replacing: CustomTerminal.directoryPlaceholder,
                with: directory
            ) == ["it's here", "say \"hi\"", "-e", "open  end "]
        )

        // 引号里的占位符照样替换，换进去的值不再切分，也不解析引号
        #expect(
            CustomTerminal.arguments(
                "--cwd \"{directory}\" '--at={directory}/a b'",
                replacing: CustomTerminal.directoryPlaceholder,
                with: directory
            ) == ["--cwd", directory, "--at=" + directory + "/a b"]
        )

        #expect(
            CustomTerminal.arguments(
                "-e /bin/sh -c \"{command}\"",
                replacing: CustomTerminal.commandPlaceholder,
                with: command
            ) == ["-e", "/bin/sh", "-c", command]
        )
    }

    /// 保存的其他终端能读回并被选中；选中内置终端、或标记值在而配置缺失或损坏时回到内置终端。
    /// 只能启动的那类仓库才提示：本机给目录路径与 “Copy Path”，服务器给交互式 SSH 命令与 “Copy SSH Command”。
    @Test("其他终端的保存与选中，只能启动时提示的内容")
    @MainActor
    func selectionAndNotice() throws {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.terminal." + UUID().uuidString)

        let domain = directory.appending(path: "defaults").path
        let defaults = try #require(UserDefaults(suiteName: domain))

        defer { try? FileManager.default.removeItem(at: directory) }

        let local = RepositoryLocation.local(path: "/tmp/仓 库")
        let remote = RepositoryLocation.remote(host: "alias", path: "/srv/repo")

        var terminal = CustomTerminal(
            application: "/Applications/Alacritty.app",
            program: "/Applications/Alacritty.app/Contents/MacOS/alacritty",
            local: CustomTerminal.Launch(method: .runProgram, arguments: "--working-directory {directory}"),
            remote: CustomTerminal.Launch(method: .launchOnly, arguments: "")
        )

        // 保存后读回并选中；本机运行程序不提示，服务器只启动时提示
        #expect(CustomTerminal.selected(in: defaults) == nil)

        terminal.save(in: defaults)

        #expect(CustomTerminal.selected(in: defaults) == terminal)
        #expect(CustomTerminal.launchOnly(for: local, in: defaults) == nil)
        #expect(CustomTerminal.launchOnly(for: remote, in: defaults) == terminal)

        let remoteNotice = TerminalLaunchNotice(
            terminal: terminal,
            location: remote,
            close: { },
            open: { }
        )

        #expect(remoteNotice.title == AppLocalization.text("customTerminal.launchOnly.remote.title", "Alacritty"))
        #expect(remoteNotice.message == AppLocalization.text("customTerminal.launchOnly.remote.message", "Alacritty"))
        #expect(remoteNotice.text == remote.terminalCommand)
        #expect(remoteNotice.copyTitle == AppLocalization.text("customTerminal.copyCommand"))
        #expect(remoteNotice.submitTitle == AppLocalization.text("customTerminal.open", "Alacritty"))

        // 本机也只启动时，保存的配置替换原来的
        terminal.local.method = .launchOnly
        terminal.save(in: defaults)

        #expect(CustomTerminal.launchOnly(for: local, in: defaults) == terminal)

        let localNotice = TerminalLaunchNotice(
            terminal: terminal,
            location: local,
            close: { },
            open: { }
        )

        #expect(localNotice.title == AppLocalization.text("customTerminal.launchOnly.local.title", "Alacritty"))
        #expect(localNotice.message == AppLocalization.text("customTerminal.launchOnly.local.message", "Alacritty"))
        #expect(localNotice.text == "/tmp/仓 库")
        #expect(localNotice.copyTitle == AppLocalization.text("action.copyPath"))

        // 选中内置终端时不走其他终端，配置仍保留
        defaults.set(TerminalApplication.iTerm.rawValue, forKey: TerminalApplication.key)

        #expect(CustomTerminal.selected(in: defaults) == nil)
        #expect(CustomTerminal.launchOnly(for: local, in: defaults) == nil)
        #expect(CustomTerminal.saved(in: defaults) == terminal)

        // 标记值在而配置损坏或缺失时回到内置终端
        defaults.set(CustomTerminal.selectionTag, forKey: TerminalApplication.key)
        defaults.set(Data("{".utf8), forKey: CustomTerminal.key)

        #expect(CustomTerminal.selected(in: defaults) == nil)

        defaults.removeObject(forKey: CustomTerminal.key)

        #expect(CustomTerminal.selected(in: defaults) == nil)
    }
}
