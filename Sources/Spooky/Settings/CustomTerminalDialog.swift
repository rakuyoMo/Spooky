import AppKit
import SwiftUI
import UniformTypeIdentifiers

// MARK: - CustomTerminalDialog

/// 其他终端的配置对话框：选 App，再分别为本机与服务器仓库选启动方式；用到 “运行程序” 时填启动程序与参数。
///
/// 已有配置时预填它，同一个对话框兼做编辑；Save 写入配置并选中它，取消时一切不变。
struct CustomTerminalDialog: View {
    /// 关闭对话框。
    let close: () -> Void

    /// 所选 App 包的路径；还没有选时为 nil。
    @State
    private var application: String?

    /// 启动程序的路径。
    @State
    private var program: String

    /// 本机仓库的启动方式。
    @State
    private var localMethod: CustomTerminal.Method

    /// 本机仓库的参数模板。
    @State
    private var localArguments: String

    /// 服务器仓库的启动方式。
    @State
    private var remoteMethod: CustomTerminal.Method

    /// 服务器仓库的参数模板。
    @State
    private var remoteArguments: String

    /// 自上而下是应用程序、启动程序、本机仓库、服务器仓库与占位符的说明；后两者只在用到 “运行程序” 时出现。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text("customTerminal.title"),
            message: AppLocalization.text("customTerminal.message"),
            submitTitle: AppLocalization.text("customTerminal.save"),
            canSubmit: canSave,
            cancel: close,
            submit: save
        ) {
            DialogForm {
                applicationRow

                if usesProgram {
                    DialogFormRow(label: AppLocalization.text("customTerminal.program")) {
                        TextField("", text: $program)
                    }
                }

                launchRows(remote: false)

                launchRows(remote: true)

                if usesProgram {
                    DialogFormField {
                        Text(AppLocalization.text("customTerminal.placeholders"))
                            .font(.system(size: 11))
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
        }
    }

    /// 用已有的配置预填；没有配置时什么都没选，本机交给 App 打开目录，服务器只启动。
    ///
    /// - Parameters:
    ///   - terminal: 已保存的其他终端；为 nil 时是新添加。
    ///   - close: 关闭对话框。
    init(terminal: CustomTerminal?, close: @escaping () -> Void) {
        self.close = close
        _application = State(initialValue: terminal?.application)
        _program = State(initialValue: terminal?.program ?? "")
        _localMethod = State(initialValue: terminal?.local.method ?? .openDirectory)
        _localArguments = State(initialValue: terminal?.local.arguments ?? "")
        _remoteMethod = State(initialValue: terminal?.remote.method ?? .launchOnly)
        _remoteArguments = State(initialValue: terminal?.remote.arguments ?? "")
    }
}

// MARK: - Presenting

extension CustomTerminalDialog {
    /// 在设置窗口上以 sheet 打开对话框；没有窗口时不打开。
    ///
    /// - Parameters:
    ///   - terminal: 已保存的其他终端；为 nil 时是新添加。
    ///   - window: 设置窗口。
    @MainActor
    static func present(editing terminal: CustomTerminal?, on window: NSWindow?) {
        guard let window else {
            return
        }

        DialogWindow.present(on: window) { close in
            CustomTerminalDialog(terminal: terminal, close: close)
        }
    }
}

// MARK: - Private

extension CustomTerminalDialog {
    /// 还没有选任何 App 时的占位标识，不可能是任何有效路径。
    private static let noneTag = ""

    /// 应用程序菜单里 “Choose…” 一项的标识，不可能是任何有效路径。
    private static let chooseTag = "\u{0}choose"

    /// 本机或服务器任一方选了 “运行程序”：要填启动程序，并说明占位符。
    private var usesProgram: Bool {
        localMethod == .runProgram || remoteMethod == .runProgram
    }

    /// 已选 App，且用到 “运行程序” 时启动程序不为空。
    private var canSave: Bool {
        application != nil && (!usesProgram || !trimmedProgram.isEmpty)
    }

    /// 去掉首尾空白的启动程序路径。
    private var trimmedProgram: String {
        program.trimmingCharacters(in: .whitespaces)
    }

    /// 应用程序一行：填满输入列的弹出菜单；未选择时是灰掉的 “None Selected”，已选择时显示 16 pt 图标与名称，末尾是 “Choose…”。
    private var applicationRow: some View {
        DialogFormRow(label: AppLocalization.text("customTerminal.application")) {
            applicationPicker
        }
    }

    /// 应用程序弹出菜单。
    private var applicationPicker: some View {
        Picker(
            "",
            selection: Binding(
                get: { application ?? Self.noneTag },
                set: { selected in
                    guard selected == Self.chooseTag else {
                        return
                    }

                    MenuAction.afterDismissal { [weak window = NSApp.keyWindow] in
                        chooseApplication(on: window)
                    }
                }
            )
        ) {
            if let application {
                HStack(spacing: 8) {
                    Image(nsImage: NSWorkspace.shared.menuIcon(forFile: application))
                        .accessibilityHidden(true)

                    Text(CustomTerminal.displayName(of: application))
                }
                .tag(application)
            } else {
                Text(AppLocalization.text("submodule.path.none"))
                    .tag(Self.noneTag)
                    .disabled(true)
            }

            Divider()

            Text(AppLocalization.text("customTerminal.choose"))
                .tag(Self.chooseTag)
        }
        .labelsHidden()
        .flexibleButtonSizing()
        .accessibilityLabel(AppLocalization.text("customTerminal.application"))
    }

    /// 启动方式在弹出菜单里的名称。
    private static func title(of method: CustomTerminal.Method) -> String {
        switch method {
        case .openDirectory: AppLocalization.text("customTerminal.method.openDirectory")
        case .runProgram: AppLocalization.text("customTerminal.method.runProgram")
        case .launchOnly: AppLocalization.text("customTerminal.method.launchOnly")
        }
    }

    /// 一种仓库的启动方式弹出菜单，选 “运行程序” 时下面多出参数输入框；服务器仓库不提供 “交给 App 打开目录”。
    @ViewBuilder
    private func launchRows(remote: Bool) -> some View {
        let label = AppLocalization.text(remote ? "customTerminal.remote" : "customTerminal.local")
        let method = remote ? $remoteMethod : $localMethod
        let methods: [CustomTerminal.Method] = remote
            ? [.runProgram, .launchOnly]
            : [.openDirectory, .runProgram, .launchOnly]

        DialogFormRow(label: label) {
            Picker("", selection: animated(method)) {
                ForEach(methods, id: \.self) {
                    Text(Self.title(of: $0))
                        .tag($0)
                }
            }
            .labelsHidden()
            .flexibleButtonSizing()
            .accessibilityLabel(label)
        }

        if method.wrappedValue == .runProgram {
            DialogFormRow(label: AppLocalization.text("customTerminal.arguments")) {
                TextField(
                    "",
                    text: remote ? $remoteArguments : $localArguments,
                    prompt: Text(
                        verbatim: remote
                            ? "-e /bin/sh -c {command}"
                            : "--working-directory {directory}"
                    )
                )
            }
        }
    }

    /// 换启动方式时出现与收起的行随对话框高度一起动画。
    private func animated(_ method: Binding<CustomTerminal.Method>) -> Binding<CustomTerminal.Method> {
        Binding(
            get: { method.wrappedValue },
            set: { value in
                DialogAnimation.perform {
                    method.wrappedValue = value
                }
            }
        )
    }

    /// 以 sheet 在对话框上打开选择面板，只能选 App 包，从 /Applications 开始；
    /// 选定后启动程序预填成这个 App 的主可执行文件，启动方式回到本机交给 App 打开目录、服务器只启动。
    private func chooseApplication(on window: NSWindow?) {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.allowedContentTypes = [.applicationBundle]
        panel.directoryURL = URL(fileURLWithPath: "/Applications")

        let finish: (NSApplication.ModalResponse) -> Void = { response in
            guard response == .OK, let url = panel.url else {
                return
            }

            DialogAnimation.perform {
                application = url.path
                program = Bundle(url: url)?.executableURL?.path ?? ""
                localMethod = .openDirectory
                remoteMethod = .launchOnly
            }
        }

        guard let targetWindow = window ?? NSApp.keyWindow else {
            finish(panel.runModal())
            return
        }

        panel.beginSheetModal(for: targetWindow, completionHandler: finish)
    }

    /// 写入配置并选中它，再关闭对话框。
    private func save() {
        guard let application else {
            return
        }

        CustomTerminal(
            application: application,
            program: trimmedProgram,
            local: CustomTerminal.Launch(method: localMethod, arguments: localArguments),
            remote: CustomTerminal.Launch(method: remoteMethod, arguments: remoteArguments)
        )
        .save()

        close()
    }
}
