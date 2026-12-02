import AppKit
import ApplicationServices
import SwiftUI
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - AddRemoteRepositoryViewTests

/// 添加服务器仓库的表单：体检失败时错误区写出修复方向与原始输出，路径不存在或不是工作区时可以在那里新建仓库；
/// 环境变量提醒是只有 Close 的提示版。
@MainActor
struct AddRemoteRepositoryViewTests {
    /// 错误区先写修复方向，空一行后是 ssh 的原始输出，没有失败时错误区收起；
    /// 只有路径不存在或还不是工作区时才能在那里新建仓库。
    @Test("体检失败的错误区与新建仓库的条件")
    func failure() throws {
        let result = GitCommandResult(
            arguments: ["ssh", "spooky-test"],
            standardOutput: Data(),
            standardError: Data("ls: /srv/missing: No such file or directory".utf8),
            terminationStatus: .exited(2),
            isCancelled: false
        )

        let failure = AppFailure(
            error: RemoteConnectionError(.pathUnavailable, result: result),
            opening: true,
            location: .remote(host: "spooky-test", path: "/srv/missing")
        )

        let notice = try #require(AddRemoteRepositoryView.notice(for: failure))

        #expect(notice.hasPrefix(failure.message + "\n\n"))
        #expect(notice.contains("No such file or directory"))
        #expect(AddRemoteRepositoryView.notice(for: nil) == nil)

        // 新建仓库的条件
        #expect(AddRemoteRepositoryView.canCreateRepository(after: .pathUnavailable))
        #expect(AddRemoteRepositoryView.canCreateRepository(after: .notWorkingTree))
        #expect(!AddRemoteRepositoryView.canCreateRepository(after: .authentication))
        #expect(!AddRemoteRepositoryView.canCreateRepository(after: nil))
    }

    /// 添加服务器仓库的主机别名选择：读取 `~/.ssh/config` 里的可管理别名，无别名时展开手动输入，
    /// 切换预设 / 手动输入 / 管理项，以及配置文件变化后重新加载的同步规则。
    @Test("主机别名选择：加载、切换与重载同步")
    func hostChoice() throws {
        let directory = FileManager.default.temporaryDirectory.appending(path: "spooky-host-choice-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let configURL = directory.appending(path: "config")

        // 配置文件不存在时没有候选，默认切到手动输入
        let emptyChoice = AddRemoteHostChoice(url: configURL)
        #expect(emptyChoice.aliases.isEmpty)
        #expect(emptyChoice.usesCustomHost)
        #expect(emptyChoice.host.isEmpty)
        #expect(emptyChoice.selectedTag == AddRemoteHostChoice.otherTag)

        // 写入配置后重载：原本没有别名且未手填时自动选中第一个，并过滤通配符与多主机行
        let initialConfig = """
            Host alpha
                HostName 10.0.0.1

            Host beta
                HostName 10.0.0.2

            Host alpha
                User duplicate

            Host foo bar
                HostName 10.0.0.3

            Host *
                ServerAliveInterval 60
            """
        try Data(initialConfig.utf8).write(to: configURL)

        #expect(emptyChoice.reload())
        #expect(emptyChoice.aliases == ["alpha", "beta"])
        #expect(!emptyChoice.usesCustomHost)
        #expect(emptyChoice.host == "alpha")
        #expect(emptyChoice.selectedTag == "alpha")

        // 切换到另一个别名、切到手动输入、点击管理项不改动当前选择
        emptyChoice.select("beta")
        #expect(emptyChoice.host == "beta")
        #expect(!emptyChoice.usesCustomHost)

        emptyChoice.select(AddRemoteHostChoice.manageTag)
        #expect(emptyChoice.host == "beta")
        #expect(!emptyChoice.usesCustomHost)

        emptyChoice.select(AddRemoteHostChoice.otherTag)
        #expect(emptyChoice.usesCustomHost)
        #expect(emptyChoice.host.isEmpty)
        #expect(emptyChoice.selectedTag == AddRemoteHostChoice.otherTag)

        emptyChoice.host = "gamma"
        #expect(emptyChoice.selectedTag == AddRemoteHostChoice.otherTag)

        // 手填的别名加入配置后重载，切回列表选中它
        let addedGamma = initialConfig + "\n\nHost gamma\n    HostName 10.0.0.4\n"
        try Data(addedGamma.utf8).write(to: configURL)

        #expect(emptyChoice.reload())
        #expect(!emptyChoice.usesCustomHost)
        #expect(emptyChoice.host == "gamma")
        #expect(emptyChoice.selectedTag == "gamma")

        // 当前选中的别名被删掉后回退到第一个，全部删掉后切回手动输入
        try Data("Host beta\n    HostName 10.0.0.2\n".utf8).write(to: configURL)
        #expect(emptyChoice.reload())
        #expect(emptyChoice.host == "beta")
        #expect(!emptyChoice.usesCustomHost)

        try Data("".utf8).write(to: configURL)
        #expect(emptyChoice.reload())
        #expect(emptyChoice.aliases.isEmpty)
        #expect(emptyChoice.usesCustomHost)
        #expect(emptyChoice.host.isEmpty)
    }

    /// 环境变量提醒的底栏只有 Close，说明写出主机与变量名。
    @Test("环境变量提醒是提示版", .enabled(if: AXIsProcessTrusted(), "需要辅助功能权限"))
    func environmentNotice() async throws {
        let close = AppLocalization.text("action.close")

        let elements = await AccessibilityProbe.elements(
            until: { elements in elements.contains { $0.role == "AXButton" && $0.name == close } }
        ) {
            ServerEnvironmentNotice(host: "spooky-test", variables: ["GIT_DIR"], close: { })
        }

        let buttons = elements.filter { $0.role == "AXButton" }
        let message = AppLocalization.text("remote.environment.message", "spooky-test", "GIT_DIR")

        #expect(buttons.map(\.name) == [close])
        #expect(elements.contains { $0.role == "AXStaticText" && $0.value == message })
    }
}
