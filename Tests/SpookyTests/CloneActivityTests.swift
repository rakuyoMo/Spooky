import AppKit
import ApplicationServices
import Foundation
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - CloneActivityTests

/// 克隆：对话框的目标与校验、每台主机记住的目录，以及后台克隆与书签的生命周期。
@MainActor
struct CloneActivityTests {
    /// 每个用例独立的偏好域与它所在的临时目录；用例结束时删掉目录。
    private static func defaults() throws -> (UserDefaults, URL) {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-clone-" + UUID().uuidString)

        return (try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path)), directory)
    }

    /// `git ls-remote` 以 128 退出、标准错误是 `error` 的失败。
    private static func gitError(_ error: String, category: GitError.Category) -> GitError {
        let result = GitCommandResult(
            arguments: ["ls-remote", "--heads", "--", "/tmp/nope.git"],
            standardOutput: Data(),
            standardError: Data(error.utf8),
            terminationStatus: .exited(128),
            isCancelled: false
        )

        return GitError(result: result, category: category, diagnostic: nil)
    }

    /// 目标是所选目录下以仓库名命名的新目录；服务器目标沿用主机，地址不合法、主机别名或目录不完整时没有目标。
    /// 地址认不出远端时不提示、没有目标，认得出但不合法时提示；本机目标已是有内容的目录或文件时提示，空目录可以；地址没填时不提示。
    @Test("克隆目标与它的校验")
    func destinations() throws {
        let url = "git@github.com:rakuyoMo/Spooky.git"

        #expect(
            CloneTarget.destination(url: url, parent: .local(path: "/tmp/克隆 目录"))
                == .local(path: "/tmp/克隆 目录/Spooky")
        )
        #expect(CloneTarget.destination(url: url, parent: .local(path: "/")) == .local(path: "/Spooky"))
        #expect(
            CloneTarget.destination(url: url, parent: .remote(host: "spooky-test", path: "/srv/"))
                == .remote(host: "spooky-test", path: "/srv/Spooky")
        )
        #expect(CloneTarget.destination(url: url, parent: .remote(host: "", path: "/srv")) == nil)
        #expect(CloneTarget.destination(url: url, parent: .remote(host: "b", path: "srv")) == nil)
        #expect(CloneTarget.destination(url: "https://", parent: .local(path: "/tmp")) == nil)
        #expect(CloneTarget.destination(url: "-invalid", parent: .local(path: "/tmp")) == nil)
        #expect(CloneTarget.destination(url: "foo", parent: .local(path: "/tmp")) == nil)

        // 本机目标：空目录可以，有内容的目录与文件不行
        let root = FileManager.default.temporaryDirectory.appending(path: "spooky-clone-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: root.appending(path: "empty"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: root.appending(path: "full"), withIntermediateDirectories: true)
        try Data("x".utf8).write(to: root.appending(path: "full/file.txt"))
        try Data("x".utf8).write(to: root.appending(path: "file"))
        defer { try? FileManager.default.removeItem(at: root) }

        let parent = RepositoryLocation.local(path: root.path)

        let invalid = AppLocalization.text("clone.error.invalidURL")

        // 认不出远端的地址不写字，认得出但不能用的写 Invalid remote URL
        #expect(CloneTarget.problem(url: "", parent: parent) == nil)
        #expect(CloneTarget.problem(url: "foo", parent: parent) == nil)
        #expect(CloneTarget.problem(url: "--upload-pack=x", parent: parent) == nil)
        #expect(CloneTarget.problem(url: "https://", parent: parent) == invalid)
        #expect(CloneTarget.problem(url: "-x://example.invalid/a.git", parent: parent) == invalid)
        #expect(CloneTarget.problem(url: "git@example.invalid:team/new.git", parent: parent) == nil)
        #expect(CloneTarget.problem(url: root.path + "/source.git", parent: parent) == nil)
        #expect(CloneTarget.problem(url: "https://example.invalid/team/new.git", parent: parent) == nil)
        #expect(CloneTarget.problem(url: "https://example.invalid/team/empty.git", parent: parent) == nil)
        #expect(CloneTarget.problem(url: "https://example.invalid/team/full.git", parent: parent) != nil)
        #expect(CloneTarget.problem(url: "https://example.invalid/team/file", parent: parent) != nil)

        // 服务器目标由 B 上的 Git 检查，这里只要求绝对路径
        let server = { (path: String) in
            CloneTarget.problem(
                url: "https://example.invalid/a.git",
                parent: .remote(host: "b", path: path)
            )
        }

        #expect(server("srv") != nil)
        #expect(server("/srv") == nil)
    }

    /// 连接检查失败时，错误区写原因与 Git 原文，不写刷新失败的恢复说明；没有单独原因的失败只写原文。
    @Test("连接检查失败的说明")
    func connectionFailureNotice() throws {
        let refreshHelp = AppLocalization.text("error.refreshHelp")
        let destination = RepositoryLocation.local(path: "/tmp/克隆 目录/nope")

        // 远端仓库不存在：原因一句，接着是 Git 原文
        let missing = AppFailure(
            error: Self.gitError("fatal: '/tmp/nope.git' does not appear to be a git repository\n", category: .remoteNotFound),
            opening: false,
            location: destination
        )

        let notice = try #require(CloneTarget.notice(for: missing))

        #expect(missing.message.contains(refreshHelp))
        #expect(!notice.contains(refreshHelp))
        #expect(notice == AppLocalization.text("sync.error.remote") + "\n\n" + missing.details)

        // 其它命令失败：说明只有恢复说明，错误区只写 Git 原文
        let failed = AppFailure(
            error: Self.gitError("fatal: unable to read from remote\n", category: .commandFailed),
            opening: false,
            location: destination
        )

        #expect(CloneTarget.notice(for: failed) == failed.details)
        #expect(CloneTarget.notice(for: nil) == nil)
    }

    /// 每台主机记住上次克隆用的目录；选择机器时列出书签里的主机与克隆过的主机。
    @Test("每台主机的克隆目录")
    func serverDirectories() throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let bookmarks = RepositoryBookmarks(defaults: defaults)
        bookmarks.add(.remote(host: "nas", path: "/volume1/app"))
        bookmarks.add(.local(path: "/tmp/local"))

        #expect(ServerCloneDirectories.directory(for: "spooky-test", in: defaults) == nil)

        ServerCloneDirectories.remember("/Users/wgy/spooky-test", for: "spooky-test", in: defaults)
        #expect(ServerCloneDirectories.directory(for: "spooky-test", in: defaults) == "/Users/wgy/spooky-test")
        #expect(ServerCloneDirectories.hosts(in: bookmarks, defaults: defaults) == ["nas", "spooky-test"])
    }

    /// 克隆一开始书签就出现；失败后留着书签供重试，重试再加回书签，移除没有完成的克隆时连书签一起移除。
    @Test("克隆与书签的生命周期")
    func lifecycle() async throws {
        let (defaults, directory) = try Self.defaults()
        defer { try? FileManager.default.removeItem(at: directory) }

        let bookmarks = RepositoryBookmarks(defaults: defaults)
        let clones = CloneActivities(bookmarks: bookmarks)

        // 目标不是绝对路径，克隆在执行 Git 之前就失败
        let destination = RepositoryLocation.local(path: "relative/app")
        let activity = clones.start(RepositoryClone(url: "https://example.invalid/app.git", destination: destination))

        #expect(bookmarks.bookmark(for: destination) != nil)
        #expect(clones.unfinished(at: destination) === activity)

        await until { !activity.isRunning }
        guard case .failed = activity.state else {
            Issue.record("目标不是绝对路径时克隆应失败")
            return
        }

        // 失败后的页面标题写克隆失败，不再写正在克隆
        #expect(CloneProgressView.title(of: activity) == AppLocalization.text("clone.failed.title", activity.name))

        bookmarks.delete(bookmarks.repositories.map(\.id))
        clones.restart(activity)
        #expect(bookmarks.bookmark(for: destination) != nil)
        await until { !activity.isRunning }

        clones.clear()
        #expect(clones.isEmpty)
        #expect(bookmarks.bookmark(for: destination) == nil)
    }

    /// 文件夹路径与服务器主机别名很长时，表单与克隆对话框都不超出默认宽度 480；目标已存在时错误区同样保持宽度。
    @Test("长路径与长主机别名下克隆对话框保持默认宽度")
    func longPathAndHostKeepDialogWidth() async throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-clone-very-long-folder-name-without-spaces-" + UUID().uuidString)
            .appending(path: "AnotherVeryLongNestedDirectoryNameForLayoutCheck")

        let existing = root.appending(path: "Spooky")
        try FileManager.default.createDirectory(at: existing, withIntermediateDirectories: true)
        try Data("x".utf8).write(to: existing.appending(path: "file.txt"))
        defer { try? FileManager.default.removeItem(at: root.deletingLastPathComponent()) }

        let longHost = "very-long-production-server-hostname-for-testing-picker-overflow.example.com"
        let longParent = RepositoryLocation.local(path: root.path)
        let longURL = "https://github.com/organization-with-very-long-name/Spooky.git"

        // 表单里的机器菜单与路径行在 480 宽内排版，不被长主机别名或长路径撑宽
        let form = DialogForm {
            HostDirectoryPicker(
                label: AppLocalization.text("clone.to"),
                hosts: [longHost],
                directory: .constant(longParent)
            )
        }

        let formSize = NSHostingController(rootView: form)
            .sizeThatFits(in: CGSize(width: 480, height: 10_000))

        #expect(formSize.width <= 480)

        // 挂进对话框窗口后，长路径、长主机别名与带长路径的错误区都不会把窗口撑宽
        let parent = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1000, height: 700),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )

        parent.isReleasedWhenClosed = false
        parent.orderFront(nil)
        defer { parent.close() }

        DialogWindow.present(on: parent) { close in
            CloneRepositoryDialog(
                url: longURL,
                parent: longParent,
                hosts: [longHost],
                close: close,
                submit: { _ in }
            )
        }

        let sheet = try await PromptDialogTests.attachedSheet(of: parent)

        // 等 SwiftUI 完成几何回传，确认尺寸跟随没有把窗口撑宽
        await runLoopTurns(2) { sheet.contentView?.layoutSubtreeIfNeeded() }

        #expect(sheet.contentRect(forFrameRect: sheet.frame).width == 480)

        parent.endSheet(sheet)
        await until { parent.attachedSheet == nil }
    }

    /// 填了远端地址并修改文件夹后，“克隆到” 菜单仍只显示机器名，不随文件夹路径变化；所有控件留在 20 pt 右边距内。
    @Test("克隆到菜单只显示机器名且控件不贴近右缘", .enabled(if: AXIsProcessTrusted(), "需要辅助功能权限"))
    func cloneToShowsMachineOnlyAndFitsRightMargin() async throws {
        let longHost = "very-long-production-server-hostname-for-testing-picker-overflow.example.com"
        let longPath = "/Users/example/Documents/WorkSpace/VeryLongFolderNameWithoutSpaces/SubFolder"
        let url = "https://github.com/rakuyoMo/Spooky.git"

        // 本机目标：即使已有可用地址与长文件夹路径，“克隆到” 仍显示 “这台 Mac”
        let localElements = await AccessibilityProbe.elements(
            until: { elements in
                elements.contains { $0.role == "AXPopUpButton" }
                    && elements.contains { $0.role == "AXTextField" }
            }
        ) {
            CloneRepositoryDialog(
                url: url,
                parent: .local(path: longPath),
                hosts: [longHost],
                close: { },
                submit: { _ in }
            )
        }

        let localPicker = try #require(localElements.first { $0.role == "AXPopUpButton" })
        #expect(localPicker.value == AppLocalization.text("clone.machine.local"))

        // 排除探测窗口自己的标题栏文字，核对对话框内全部控件不超出 20 pt 右边距
        for element in localElements
            where ["AXTextField", "AXPopUpButton", "AXButton", "AXStaticText"].contains(element.role)
            && !element.value.hasPrefix("spooky-accessibility-")
        {
            #expect(element.frame.maxX <= 480 - 20 + 1, "\(element.role) \(element.name) \(element.value)")
        }

        // 服务器目标：即使已有可用地址与长目录路径，“克隆到” 仍只显示主机别名
        let remoteElements = await AccessibilityProbe.elements(
            until: { elements in
                elements.contains { $0.role == "AXPopUpButton" }
                    && elements.contains { $0.role == "AXTextField" }
            }
        ) {
            CloneRepositoryDialog(
                url: url,
                parent: .remote(host: "nas", path: "/srv/very/long/folder/name"),
                hosts: ["nas"],
                close: { },
                submit: { _ in }
            )
        }

        let remotePicker = try #require(remoteElements.first { $0.role == "AXPopUpButton" })
        #expect(remotePicker.value == "nas")
    }
}
