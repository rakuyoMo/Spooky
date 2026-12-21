import AppKit
import SpookyDomain
import SwiftUI
import Testing

@testable import Spooky

// MARK: - DialogLayoutTests

/// 对话框骨架的单遍排布：头部图标、标题、备选底栏取消按钮与表单末尾状态行在首轮排版即刻落在最终对齐线，
/// 经历后续排版循环不发生水平位移。
@MainActor
struct DialogLayoutTests {
    /// 用于避免标题或说明依赖全局应用图标状态的测试图标。
    private static let testIcon = NSImage(size: NSSize(width: 32, height: 32))

    /// 默认 116 输入列的表单对话框：首次 `sizeThatFits` 与首轮窗口排版即刻让图标落在 36、标题与控件落在 116，后续零位移。
    @Test("默认 116 表单对话框首轮排版即对齐且零位移")
    func defaultFormAlignment() async throws {
        let probe = LayoutProbe()
        let dialog = DialogLayout(
            title: "Default Form",
            message: "Message body",
            icon: Self.testIcon,
            submitTitle: "OK",
            cancel: { },
            submit: { }
        ) {
            DialogForm {
                DialogFormRow(label: "Branch:") {
                    TextField("", text: .constant("main"))
                        .recordFrame(in: Self.testCoordinateSpace) { probe.fieldMinX.append($0.minX) }
                }
            }
        }
        .coordinateSpace(name: Self.testCoordinateSpace)

        let hosted = try Self.present(dialog)
        defer { hosted.close() }

        #expect(hosted.fittedSize.width == 480)
        #expect(abs(hosted.frame1.iconMinX - 36) <= 0.5)
        #expect(abs(hosted.frame1.titleMinX - 116) <= 0.5)
        #expect(probe.fieldMinX.allSatisfy { abs($0 - 116) <= 0.5 })
        #expect(!probe.fieldMinX.isEmpty)

        let settled = try await hosted.settle()

        #expect(abs(settled.iconMinX - hosted.frame1.iconMinX) == 0)
        #expect(abs(settled.titleMinX - hosted.frame1.titleMinX) == 0)
        #expect(probe.fieldMinX.allSatisfy { abs($0 - 116) <= 0.5 })
    }

    /// 自定义宽输入列（144）与超长单行标签（超出 116）的表单对话框：首轮即刻对齐真实输入列，后续零位移。
    @Test("宽输入列与超长标签表单首轮即对齐且零位移")
    func wideAndLongLabelFormAlignment() async throws {
        // 1. 自定义宽输入列 144
        let wideProbe = LayoutProbe()
        let wideDialog = DialogLayout(
            title: "Wide Column",
            message: "Message body",
            icon: Self.testIcon,
            inputColumn: 144,
            submitTitle: "OK",
            cancel: { },
            submit: { }
        ) {
            DialogForm {
                DialogFormRow(label: "Destination:") {
                    TextField("", text: .constant("origin"))
                        .recordFrame(in: Self.testCoordinateSpace) { wideProbe.fieldMinX.append($0.minX) }
                }
            }
        }
        .coordinateSpace(name: Self.testCoordinateSpace)

        let wideHosted = try Self.present(wideDialog)
        defer { wideHosted.close() }

        #expect(abs(wideHosted.frame1.iconMinX - (144 - 16 - 64)) <= 0.5)
        #expect(abs(wideHosted.frame1.titleMinX - 144) <= 0.5)
        #expect(wideProbe.fieldMinX.allSatisfy { abs($0 - 144) <= 0.5 })

        let wideSettled = try await wideHosted.settle()

        #expect(abs(wideSettled.iconMinX - wideHosted.frame1.iconMinX) == 0)
        #expect(abs(wideSettled.titleMinX - wideHosted.frame1.titleMinX) == 0)

        // 2. 不换行超长标签把输入列推过默认 116
        let longProbe = LayoutProbe()
        let longDialog = DialogLayout(
            title: "Long Label",
            message: "Message body",
            icon: Self.testIcon,
            submitTitle: "OK",
            cancel: { },
            submit: { }
        ) {
            DialogForm {
                DialogFormRow(label: "Supercalifragilisticexpialidocious:") {
                    TextField("", text: .constant("value"))
                        .recordFrame(in: Self.testCoordinateSpace) { longProbe.fieldMinX.append($0.minX) }
                }
            }
        }
        .coordinateSpace(name: Self.testCoordinateSpace)

        let longHosted = try Self.present(longDialog)
        defer { longHosted.close() }

        let fieldMinX = try #require(longProbe.fieldMinX.last)

        #expect(fieldMinX > DialogMetrics.inputColumn)
        #expect(abs(longHosted.frame1.titleMinX - fieldMinX) <= 0.5)
        #expect(abs(longHosted.frame1.iconMinX - (fieldMinX - 16 - 64)) <= 0.5)
        #expect(longProbe.fieldMinX.allSatisfy { abs($0 - fieldMinX) <= 0.5 })

        let longSettled = try await longHosted.settle()

        #expect(abs(longSettled.iconMinX - longHosted.frame1.iconMinX) == 0)
        #expect(abs(longSettled.titleMinX - longHosted.frame1.titleMinX) == 0)
    }

    /// 无表单确认框：首轮即刻对齐 `DialogMetrics.alignment`（120），图标落在 40，后续零位移。
    @Test("无表单确认框首轮即对齐 120 且零位移")
    func formlessConfirmationAlignment() async throws {
        let dialog = ConfirmationDialog(
            title: "Discard Changes",
            message: "This cannot be undone.",
            submitTitle: "Discard",
            close: { }
        ) { _ in }

        let hosted = try Self.present(dialog)
        defer { hosted.close() }

        #expect(abs(hosted.frame1.iconMinX - (DialogMetrics.alignment - 16 - 64)) <= 0.5)
        #expect(abs(hosted.frame1.titleMinX - DialogMetrics.alignment) <= 0.5)

        let settled = try await hosted.settle()

        #expect(abs(settled.iconMinX - hosted.frame1.iconMinX) == 0)
        #expect(abs(settled.titleMinX - hosted.frame1.titleMinX) == 0)
    }

    /// 带备选底栏按钮与帮助按钮的对话框：取消按钮在首轮即与对齐线对齐，左下角帮助按钮固定在距左 20 处。
    @Test("备选底栏取消按钮首轮与对齐线对齐且不挤偏帮助按钮")
    func alternateFooterAlignment() async throws {
        // 1. 表单对话框 + 宽输入列 + 备选底栏 + 帮助按钮
        let formDialog = DialogLayout(
            title: "Alternate Form",
            message: "Message body",
            icon: Self.testIcon,
            inputColumn: 144,
            submitTitle: "Submit",
            cancelTitle: "Cancel",
            alternate: (title: "Other", action: { }),
            helpArticle: .publishRepository,
            cancel: { },
            submit: { }
        ) {
            DialogForm {
                DialogFormRow(label: "Branch:") {
                    TextField("", text: .constant("main"))
                }
            }
        }

        let formHosted = try Self.present(formDialog)
        defer { formHosted.close() }

        let formCancelX = try #require(formHosted.frame1.cancelMinX)
        let helpMinX = try #require(formHosted.frame1.helpMinX)

        #expect(abs(formCancelX - 144) <= 0.5)
        #expect(abs(helpMinX - 20) <= 0.5)

        let formSettled = try await formHosted.settle()

        #expect(formSettled.cancelMinX == formHosted.frame1.cancelMinX)

        // 2. 无表单对话框 + 备选底栏（对齐 120）
        let confirmation = ConfirmationDialog(
            title: "Alternate Confirm",
            message: "Message body",
            submitTitle: "Save",
            alternate: (title: "Discard", action: { _ in }),
            close: { }
        ) { _ in }

        let confirmHosted = try Self.present(confirmation)
        defer { confirmHosted.close() }

        let confirmCancelX = try #require(confirmHosted.frame1.cancelMinX)

        #expect(abs(confirmCancelX - DialogMetrics.alignment) <= 0.5)

        let confirmSettled = try await confirmHosted.settle()

        #expect(confirmSettled.cancelMinX == confirmHosted.frame1.cancelMinX)
    }

    /// `isDialogFormStatus` 状态行：无论默认 116 还是自定义 144，首轮左缘即刻对齐 `alignment - 20`，后续零位移。
    @Test("isDialogFormStatus 状态行首轮即对齐输入列左侧 20 pt")
    func statusRowAlignment() async throws {
        try await Self.assertStatusRow(inputColumn: 116)
        try await Self.assertStatusRow(inputColumn: 144)
    }
}

// MARK: - Helpers

extension DialogLayoutTests {
    /// 测试用坐标空间名。
    private static let testCoordinateSpace = "dialog-layout-test-root"

    /// 核对指定输入列下状态行首轮与稳定后的横坐标。
    private static func assertStatusRow(inputColumn: CGFloat) async throws {
        let probe = LayoutProbe()
        let dialog = DialogLayout(
            title: "Status Dialog",
            message: "Message body",
            icon: Self.testIcon,
            inputColumn: inputColumn,
            submitTitle: "OK",
            cancel: { },
            submit: { }
        ) {
            DialogForm {
                DialogFormRow(label: "Branch:") {
                    TextField("", text: .constant("main"))
                }

                Text("Status line")
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .recordFrame(in: Self.testCoordinateSpace) { probe.statusMinX.append($0.minX) }
                    .containerValue(\.isDialogFormStatus, true)
            }
        }
        .coordinateSpace(name: Self.testCoordinateSpace)

        let hosted = try Self.present(dialog)
        defer { hosted.close() }

        let expected = inputColumn - 20

        #expect(!probe.statusMinX.isEmpty)
        #expect(probe.statusMinX.allSatisfy { abs($0 - expected) <= 0.5 })
        #expect(abs(hosted.frame1.titleMinX - inputColumn) <= 0.5)

        let settled = try await hosted.settle()

        #expect(abs(settled.titleMinX - hosted.frame1.titleMinX) == 0)
        #expect(probe.statusMinX.allSatisfy { abs($0 - expected) <= 0.5 })
    }

    /// 将对话框装入与 `DialogWindow` 相同配置的窗口并立即完成首轮排版。
    private static func present(_ view: some View) throws -> HostedDialog {
        let window = NSWindow()
        window.styleMask = [.titled]
        window.isReleasedWhenClosed = false

        let controller = NSHostingController(rootView: view)
        controller.sizingOptions = []
        window.contentViewController = controller

        let fittedSize = controller.sizeThatFits(in: DialogSizing.unconstrained)
        window.setContentSize(fittedSize)
        window.setFrameOrigin(NSPoint(x: -3000, y: -3000))
        window.orderFront(nil)
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let frame1 = try measure(in: controller.view, fittedSize: fittedSize)
        return HostedDialog(window: window, controller: controller, fittedSize: fittedSize, frame1: frame1)
    }

    /// 从当前渲染层与视图树读取图标、标题、备选底栏取消按钮与帮助按钮的横坐标。
    fileprivate static func measure(in rootView: NSView, fittedSize: CGSize) throws -> MeasuredLayout {
        let rootLayer = try #require(rootView.layer)
        let layers = collectLayers(in: rootLayer, root: rootLayer)

        let iconLayer = try #require(
            layers
                .filter { $0.frame.size == CGSize(width: 64, height: 64) }
                .min { $0.frame.minY < $1.frame.minY }
        )

        let titleLayer = try #require(
            layers
                .filter {
                    $0.isLeaf
                        && $0.frame.minX > iconLayer.frame.maxX
                        && $0.frame.height >= 12
                        && $0.frame.height <= 24
                }
                .min { $0.frame.minY < $1.frame.minY }
        )

        let footerTop = fittedSize.height - 53
        let cancelMinX = layers
            .filter { $0.frame.minY >= footerTop && $0.frame.width >= 60 }
            .min { $0.frame.minX < $1.frame.minX }?
            .frame.minX

        let helpMinX = helpButtons(in: rootView).first.map {
            $0.convert($0.bounds, to: rootView).minX
        }

        return MeasuredLayout(
            iconMinX: iconLayer.frame.minX,
            titleMinX: titleLayer.frame.minX,
            cancelMinX: cancelMinX,
            helpMinX: helpMinX
        )
    }

    /// 递归收集相对于根视图（自上而下坐标系）的图层位置。
    private static func collectLayers(in layer: CALayer, root: CALayer) -> [(isLeaf: Bool, frame: CGRect)] {
        let converted = layer.convert(layer.bounds, to: root)
        let topY = root.isGeometryFlipped ? converted.minY : root.bounds.height - converted.maxY
        let normalized = CGRect(x: converted.minX, y: topY, width: converted.width, height: converted.height)
        let children = layer.sublayers ?? []
        var result = [(children.isEmpty, normalized)]

        for child in children {
            result.append(contentsOf: collectLayers(in: child, root: root))
        }

        return result
    }

    /// 递归收集视图树里的系统帮助按钮。
    private static func helpButtons(in view: NSView) -> [NSButton] {
        var buttons: [NSButton] = []

        if let button = view as? NSButton, button.bezelStyle == .helpButton {
            buttons.append(button)
        }

        for subview in view.subviews {
            buttons.append(contentsOf: helpButtons(in: subview))
        }

        return buttons
    }
}

// MARK: - LayoutProbe

/// 收集测试视图在坐标空间内每次几何更新的横坐标。
private final class LayoutProbe {
    /// 表单字段的左缘记录。
    var fieldMinX: [CGFloat] = []

    /// 表单状态行的左缘记录。
    var statusMinX: [CGFloat] = []
}

// MARK: - MeasuredLayout

/// 单次测量的关键控件横坐标。
private struct MeasuredLayout {
    /// 头部 64 pt 图标左缘。
    let iconMinX: CGFloat

    /// 头部标题左缘。
    let titleMinX: CGFloat

    /// 备选底栏取消按钮左缘。
    let cancelMinX: CGFloat?

    /// 左下角帮助按钮左缘。
    let helpMinX: CGFloat?
}

// MARK: - HostedDialog

/// 持有测试窗口与首轮排版快照，并在让出主队列后再测一次稳定坐标。
@MainActor
private struct HostedDialog {
    /// 呈现对话框的窗口。
    let window: NSWindow

    /// 承载内容的控制器。
    let controller: NSViewController

    /// `sizeThatFits` 报出的理想尺寸。
    let fittedSize: CGSize

    /// 首轮排版即刻测得的横坐标。
    let frame1: MeasuredLayout

    /// 让出当前主队列轮次后重新触发排版并测量，用于核对零位移。
    func settle() async throws -> MeasuredLayout {
        await Task.yield()
        await Task.yield()
        window.layoutIfNeeded()
        window.displayIfNeeded()
        return try DialogLayoutTests.measure(in: controller.view, fittedSize: fittedSize)
    }

    /// 关闭测试窗口。
    func close() {
        window.close()
    }
}

extension View {
    /// 记录视图在指定命名坐标空间里的框架。
    fileprivate func recordFrame(in space: String, action: @escaping (CGRect) -> Void) -> some View {
        onGeometryChange(for: CGRect.self) { $0.frame(in: .named(space)) } action: { action($0) }
    }
}
