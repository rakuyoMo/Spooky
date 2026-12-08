import ApplicationServices
import SwiftUI
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - RemoteCallbackDialogTests

/// 回调中继的询问：标题按询问的种类写，说明是主机与私钥路径或提示原文；用户名用普通输入框，密码与口令用安全输入框，
/// 输入为空时 OK 不可用；编辑器请求是等宽编辑区，按钮是 Continue。
///
/// 控件经辅助功能接口读取，进程没有辅助功能权限时跳过这一项。
@MainActor
struct RemoteCallbackDialogTests {

    /// 口令、用户名与编辑器三种询问的控件与按钮。
    @Test("口令、用户名与编辑器询问的控件", .enabled(if: AXIsProcessTrusted(), "需要辅助功能权限"))
    func controls() async throws {
        try await Self.expectPasswordControls()
        try await Self.expectUsernameField()
        try await Self.expectEditorControls()
    }
}

// MARK: - Dialogs

extension RemoteCallbackDialogTests {
    /// 私钥口令：“Password:” 标签加安全输入框，从输入列伸到右边距 20；钥匙串勾选框在输入框那一列、默认不勾；
    /// 按钮是 Cancel 与 OK，空口令时 OK 不可用。点 Cancel 先关掉对话框，再交回取消。
    private static func expectPasswordControls() async throws {
        let prompt = Self.prompt(.sshAskpass, "Enter passphrase for key '/tmp/id_test': ")
        let cancel = AppLocalization.text("action.cancel")
        var events: [String] = []

        let dialog = RemoteCallbackDialog(prompt: prompt, close: { events.append("close") }) { value, saves in
            events.append("answer \(value ?? "nil") \(saves)")
        }

        let elements = await AccessibilityProbe.elements(until: { Self.buttons(in: $0).count == 2 }) {
            dialog
        }

        let label = AppLocalization.text("callback.password.label")
        let field = try #require(elements.first { $0.role == "AXTextField" && $0.title == label })
        let save = try #require(elements.first { $0.role == "AXCheckBox" })

        #expect(field.subrole == "AXSecureTextField")
        #expect(abs(field.frame.minX - DialogMetrics.inputColumn) <= 1)
        #expect(abs(field.frame.maxX - 460) <= 1)
        #expect(save.name == AppLocalization.text("callback.saveKeychain"))
        #expect(save.value == "0")
        #expect(abs(save.frame.minX - field.frame.minX) <= 1)
        #expect(elements.contains { $0.role == "AXStaticText" && $0.value == prompt.title })
        #expect(elements.contains { $0.role == "AXStaticText" && $0.value == prompt.message })

        let buttons = Self.buttons(in: elements)

        #expect(buttons.map(\.name) == [cancel, AppLocalization.text("action.ok")])
        #expect(buttons.map(\.isEnabled) == [true, false])

        // 点 Cancel
        _ = await AccessibilityProbe.elements(pressing: [cancel], until: { _ in !events.isEmpty }) {
            dialog
        }

        #expect(events == ["close", "answer nil false"])
    }

    /// 用户名：“Username:” 标签加普通输入框，空输入时 OK 不可用。
    private static func expectUsernameField() async throws {
        let prompt = Self.prompt(.askpass, "Username for 'https://example.com': ")

        let elements = await AccessibilityProbe.elements(until: { Self.buttons(in: $0).count == 2 }) {
            RemoteCallbackDialog(prompt: prompt, close: { }, answer: { _, _ in })
        }

        let label = AppLocalization.text("callback.username.label")
        let field = try #require(elements.first { $0.role == "AXTextField" && $0.title == label })

        #expect(field.subrole != "AXSecureTextField")
        #expect(Self.buttons(in: elements).map(\.isEnabled) == [true, false])
    }

    /// 编辑器请求：等宽编辑区写着要编辑的文本、占满内容区的宽度，没有钥匙串勾选框；
    /// 按钮是 Cancel 与 Continue，点 Continue 先关掉对话框，再交回编辑区的文本。
    private static func expectEditorControls() async throws {
        let prompt = Self.prompt(.editor, "/srv/repo/.git/COMMIT_EDITMSG", content: "Fix the parser\n")
        let cancel = AppLocalization.text("action.cancel")
        let submit = AppLocalization.text("action.continue")
        var events: [String] = []

        let dialog = RemoteCallbackDialog(prompt: prompt, close: { events.append("close") }) { value, saves in
            events.append("answer \(value ?? "nil") \(saves)")
        }

        // 先读排好版的样子，再另开一次按 Continue
        let elements = await AccessibilityProbe.elements(
            until: { elements in
                Self.buttons(in: elements).count == 2
                    && elements.contains { $0.role == "AXTextArea" }
                    && elements.contains { $0.role == "AXScrollArea" }
            }
        ) {
            dialog
        }

        let editor = try #require(elements.first { $0.role == "AXTextArea" })

        // 宽度量外面的滚动区：系统显示常驻滚动条时，文本区让出滚动条的宽度
        let area = try #require(elements.first {
            $0.role == "AXScrollArea" && $0.frame.contains(editor.frame.origin)
        })

        #expect(editor.name == AppLocalization.text("callback.editor"))
        #expect(editor.value == "Fix the parser\n")
        #expect(abs(area.frame.minX - 21) <= 1)
        #expect(abs(area.frame.maxX - 459) <= 1)
        #expect(!elements.contains { $0.role == "AXCheckBox" })
        #expect(Self.buttons(in: elements).map(\.name) == [cancel, submit])

        // 点 Continue
        _ = await AccessibilityProbe.elements(pressing: [submit], until: { _ in !events.isEmpty }) {
            dialog
        }

        #expect(events == ["close", "answer Fix the parser\n false"])
    }
}

// MARK: - Helpers

extension RemoteCallbackDialogTests {
    /// 一次可以询问用户的回调请求要显示的内容。
    ///
    /// - Parameters:
    ///   - kind: 回调类别。
    ///   - text: 提示原文。
    ///   - host: 主机别名或本机仓库路径。
    ///   - content: 编辑器的初始文本。
    private static func prompt(
        _ kind: RemoteCallbackRequest.Kind,
        _ text: String,
        host: String = "/tmp/repository",
        content: String? = nil
    ) -> RemoteCallbackPrompt {
        let request = RemoteCallbackRequest(
            host: host,
            id: UUID().uuidString,
            operation: UUID().uuidString,
            kind: kind,
            prompt: text,
            content: content,
            isInteractive: true
        )

        return RemoteCallbackPrompt(request: request)
    }

    /// 底栏的按钮，从左到右；不含窗口标题栏上的按钮。
    private static func buttons(in elements: [AccessibilityProbe.Element]) -> [AccessibilityProbe.Element] {
        elements
            .filter { $0.role == "AXButton" && $0.frame.minY > 30 && !$0.name.isEmpty }
            .sorted { $0.frame.minX < $1.frame.minX }
    }
}
