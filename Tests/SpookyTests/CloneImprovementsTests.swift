import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - CloneImprovementsTests

/// 克隆对话框与克隆生命周期改进测试：机器选择无缓存规则、挂载状态重置、真实 `NSPopUpButton` 首次切换、
/// 克隆期间不提前加载详情以及克隆完成后的挂载持久化与调度。
@MainActor
@Suite("克隆流程与弹窗改进")
struct CloneImprovementsTests {
    /// `HostDirectoryChoice` 切换与无缓存规则：首次切换各目标立即更新，手填主机与已知主机均不残留或读取缓存，
    /// `knownHosts(in:)` 仅返回书签中去重并排序的服务器主机别名。
    @Test("HostDirectoryChoice 切换立即生效、无缓存且 knownHosts 去重排序")
    func hostDirectoryChoiceSwitchingAndNoCache() throws {
        let persistence = InMemoryPersistence()
        let bookmarks = RepositoryBookmarks(persistence: persistence)
        try bookmarks.add(.local(path: "/tmp/local-repo"))
        try bookmarks.add(.remote(host: "zeta", path: "/srv/z"))
        try bookmarks.add(.remote(host: "alpha", path: "/srv/a"))
        try bookmarks.add(.remote(host: "alpha", path: "/srv/a2"))
        try bookmarks.add(.remote(host: "Beta", path: "/srv/b"))

        let folder = try bookmarks.addFolder(named: "Work")
        try bookmarks.add(.remote(host: "gamma", path: "/srv/g"), into: folder)

        #expect(HostDirectoryChoice.knownHosts(in: bookmarks) == ["alpha", "Beta", "gamma", "zeta"])

        let localDefault = "/tmp/spooky-clones"
        let choice = HostDirectoryChoice(
            directory: .local(path: localDefault),
            localDefaultPath: localDefault,
            hosts: ["alpha", "Beta"]
        )

        #expect(choice.selectedTag == HostDirectoryChoice.localTag)
        #expect(!choice.usesOtherHost)

        // 首次从本机切到 “其他服务器…”：立即进入手填模式且主机与路径均为空
        choice.selectMachine(HostDirectoryChoice.otherTag)
        #expect(choice.selectedTag == HostDirectoryChoice.otherTag)
        #expect(choice.usesOtherHost)
        #expect(choice.directory == .remote(host: "", path: ""))

        // 手填主机与路径后修改主机别名：立即清空路径，绝不残留旧路径
        choice.setCustomHost("custom-one")
        choice.setRemotePath("/srv/custom-one")
        #expect(choice.directory == .remote(host: "custom-one", path: "/srv/custom-one"))

        choice.setCustomHost("custom-two")
        #expect(choice.directory == .remote(host: "custom-two", path: ""))

        // 切到已知主机：先清空路径，不读取旧路径或持久化缓存
        choice.setRemotePath("/srv/custom-two")
        choice.selectMachine("alpha")
        #expect(choice.selectedTag == "alpha")
        #expect(!choice.usesOtherHost)
        #expect(choice.directory == .remote(host: "alpha", path: ""))

        // 切回本机：立即恢复本机默认路径并结束远端主目录任务
        choice.selectMachine(HostDirectoryChoice.localTag)
        #expect(choice.selectedTag == HostDirectoryChoice.localTag)
        #expect(!choice.usesOtherHost)
        #expect(choice.directory == .local(path: localDefault))

        choice.cancelTasks()
    }

    /// `AddRemoteMountChoice` 切换主机时重置为自动查找，并清空挂载目录与校验错误。
    @Test("AddRemoteMountChoice 切换主机重置状态与文件夹校验")
    func addRemoteMountChoiceResetsOnHostChange() throws {
        let tempDir = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let nonEmptyFolder = tempDir.appending(path: "non-empty", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: nonEmptyFolder, withIntermediateDirectories: true)
        try Data("occupied".utf8).write(to: nonEmptyFolder.appending(path: "file.txt"))

        let emptyFolder = tempDir.appending(path: "empty", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: emptyFolder, withIntermediateDirectories: true)

        let choice = AddRemoteMountChoice(
            mounter: RemoteMounter(
                methods: { _ in [.smb, .sshfs] },
                mountSMB: { _, _, _ in .success(()) },
                mountSSHFS: { _, _, _, _ in .success(()) }
            )
        )

        choice.setHost("staging")
        choice.select(.method(.sshfsMount))
        choice.selectMountFolder(nonEmptyFolder)
        #expect(choice.method == .sshfsMount)
        #expect(choice.mountFolder == nonEmptyFolder)
        #expect(choice.mountFolderProblem != nil)
        #expect(!choice.isReady)

        choice.selectMountFolder(emptyFolder)
        #expect(choice.mountFolderProblem == nil)
        #expect(choice.isReady)

        // 切换主机后必须重置为自动查找并清空挂载目录与错误
        choice.setHost("production")
        #expect(choice.method == .automatic)
        #expect(choice.mountFolder == nil)
        #expect(choice.mountFolderProblem == nil)
        #expect(choice.isReady)
    }

    /// 在与 `DialogWindow.present` 一致配置的屏外 `NSWindow` 中验证 `CloneRepositoryDialog`
    /// 真实 AppKit `NSPopUpButton` 第一次选择即可立即切换界面与窗口高度。
    @Test("CloneRepositoryDialog 真实 NSPopUpButton 首次选择立即切换")
    func dialogPopUpButtonFirstSelectionSwitchesImmediately() async throws {
        let tempDir = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let window = NSWindow()
        window.styleMask = [.titled, .closable]
        window.isReleasedWhenClosed = false
        defer { window.close() }

        let sizing = DialogSizing(window: window)
        let dialog = CloneRepositoryDialog(
            parent: .local(path: tempDir.path),
            hosts: ["staging"],
            mounter: RemoteMounter(
                methods: { _ in [.smb, .sshfs] },
                mountSMB: { _, _, _ in .success(()) },
                mountSSHFS: { _, _, _, _ in .success(()) }
            ),
            close: { },
            submit: { _, _ in }
        )

        let controller = NSHostingController(rootView: DialogWindowContent(content: dialog, sizing: sizing))
        controller.sizingOptions = []
        window.contentViewController = controller
        window.setContentSize(controller.sizeThatFits(in: DialogSizing.unconstrained))
        window.setFrameOrigin(NSPoint(x: -3000, y: -3000))
        window.orderFront(nil)
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let root = try #require(window.contentView)
        let localTitle = AppLocalization.text("clone.machine.local")
        let otherTitle = AppLocalization.text("clone.machine.other")
        let mountLabel = AppLocalization.text("remote.mount")
        let hostPlaceholder = AppLocalization.text("remote.host.placeholder")
        let pathPlaceholder = AppLocalization.text("clone.directory.prompt")

        await until {
            Self.popUpButton(in: root, containingItemTitled: localTitle) != nil
        }

        let machinePopUp = try #require(Self.popUpButton(in: root, containingItemTitled: localTitle))
        #expect(machinePopUp.titleOfSelectedItem == localTitle)
        #expect(Self.popUpButton(in: root, labeled: mountLabel) == nil)
        #expect(Self.textField(in: root, placeholder: hostPlaceholder) == nil)
        #expect(Self.textField(in: root, placeholder: pathPlaceholder) == nil)

        let initialHeight = window.frame.height

        // 模拟用户第一次选择 "staging"：仅执行一次选择，立即切到服务器模式并撑高窗口
        try Self.choosePopUpItem(machinePopUp, titled: "staging")

        await until {
            Self.textField(in: root, placeholder: pathPlaceholder) != nil
                && Self.popUpButton(in: root, labeled: mountLabel) != nil
                && window.frame.height > initialHeight
        }

        #expect(Self.textField(in: root, placeholder: hostPlaceholder) == nil)
        #expect(machinePopUp.titleOfSelectedItem == "staging")

        let serverHeight = window.frame.height

        // 再模拟一次选择 “其他服务器…”：立即出现主机别名输入框且路径为空，窗口高度进一步增大
        try Self.choosePopUpItem(machinePopUp, titled: otherTitle)

        await until {
            Self.textField(in: root, placeholder: hostPlaceholder) != nil
                && window.frame.height > serverHeight
        }

        let pathField = try #require(Self.textField(in: root, placeholder: pathPlaceholder))
        #expect(pathField.stringValue.isEmpty)
        #expect(machinePopUp.titleOfSelectedItem == otherTitle)

        // 再切回 “这台 Mac”：主机别名行、远端路径行与挂载下拉菜单立即隐藏，窗口恢复初始高度
        try Self.choosePopUpItem(machinePopUp, titled: localTitle)

        await until {
            Self.textField(in: root, placeholder: hostPlaceholder) == nil
                && Self.textField(in: root, placeholder: pathPlaceholder) == nil
                && Self.popUpButton(in: root, labeled: mountLabel) == nil
                && abs(window.frame.height - initialHeight) <= 0.5
        }

        #expect(machinePopUp.titleOfSelectedItem == localTitle)
    }
}

// MARK: - Helpers

extension CloneImprovementsTests {
    /// 查找包含指定菜单项标题的 `NSPopUpButton`。
    private static func popUpButton(in root: NSView, containingItemTitled title: String) -> NSPopUpButton? {
        SettingsWindowTests.subviews(NSPopUpButton.self, in: root).first { button in
            button.itemTitles.contains(title)
        }
    }

    /// 查找指定辅助功能标签的 `NSPopUpButton`。
    private static func popUpButton(in root: NSView, labeled label: String) -> NSPopUpButton? {
        SettingsWindowTests.subviews(NSPopUpButton.self, in: root).first { button in
            button.accessibilityLabel() == label
        }
    }

    /// 查找指定占位提示文字的可编辑 `NSTextField`。
    private static func textField(in root: NSView, placeholder: String) -> NSTextField? {
        SettingsWindowTests.subviews(NSTextField.self, in: root).first { field in
            field.isEditable && field.placeholderString == placeholder
        }
    }

    /// 在 `NSPopUpButton` 中模拟用户一次性选定指定标题的菜单项。
    private static func choosePopUpItem(_ button: NSPopUpButton, titled title: String) throws {
        let index = button.indexOfItem(withTitle: title)
        try #require(index >= 0)

        button.selectItem(at: index)

        let action = try #require(button.action)
        let sent = button.sendAction(action, to: button.target)
        try #require(sent)
    }
}
