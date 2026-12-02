import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - SVNCloneDialog

/// 填写 SVN 来源、本机目标与要导入的目录布局。
struct SVNCloneDialog: View {
    /// 用户可选的三类目录布局。
    private enum Layout {
        /// 整个 URL 作为单一路径导入。
        case single

        /// 导入 trunk、branches 与 tags。
        case standard

        /// 从下面的输入框取各目录名。
        case custom
    }

    /// 关闭对话框。
    let close: () -> Void

    /// 在仓库管理中开始可取消的后台克隆。
    let submit: (RepositoryClone) -> Void

    /// 用户填写的 SVN URL。
    @State
    private var address = ""

    /// 包含仓库目录名的本机绝对路径。
    @State
    private var path = ""

    /// 选择的布局，默认克隆指定 URL 下的完整历史。
    @State
    private var layout = Layout.single

    /// 自定义布局的主线路径。
    @State
    private var trunk = ""

    /// 自定义布局的分支目录或模式，可留空。
    @State
    private var branches = ""

    /// 自定义布局的标签目录或模式，可留空。
    @State
    private var tags = ""

    /// SVN 地址与本机目标必填，自定义布局展开三个路径字段。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text("svn.clone"),
            message: AppLocalization.text("svn.clone.message"),
            width: 540,
            submitTitle: AppLocalization.text("clone.submit"),
            canSubmit: !address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                && expandedPath.hasPrefix("/")
                && (layout != .custom || !trunk.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty),
            cancel: close,
            submit: start
        ) {
            DialogForm {
                DialogFormRow(label: AppLocalization.text("clone.url")) {
                    TextField("", text: $address)
                        .accessibilityIdentifier("svn-clone-url")
                }

                DialogFormRow(label: AppLocalization.text("clone.to")) {
                    HStack {
                        TextField("", text: $path)
                            .accessibilityIdentifier("svn-clone-path")

                        Button(AppLocalization.text("bookmarks.create.choose"), action: chooseDirectory)
                    }
                }

                DialogFormRow(label: AppLocalization.text("svn.layout")) {
                    Picker("", selection: $layout) {
                        Text(AppLocalization.text("svn.layout.single")).tag(Layout.single)
                        Text(AppLocalization.text("svn.layout.standard")).tag(Layout.standard)
                        Text(AppLocalization.text("svn.layout.custom")).tag(Layout.custom)
                    }
                    .labelsHidden()
                }

                if layout == .custom {
                    DialogFormRow(label: AppLocalization.text("svn.trunk")) { TextField("", text: $trunk) }
                    DialogFormRow(label: AppLocalization.text("svn.branches")) { TextField("", text: $branches) }
                    DialogFormRow(label: AppLocalization.text("svn.tags")) { TextField("", text: $tags) }
                }
            }
        }
    }
}

// MARK: - Private

extension SVNCloneDialog {
    /// 展开家目录缩写，用户仍可直接输入一个尚未创建的目标目录。
    private var expandedPath: String {
        let path = path.trimmingCharacters(in: .whitespacesAndNewlines)
        guard path.hasPrefix("~/") else { return path }

        return FileManager.default.homeDirectoryForCurrentUser.path + path.dropFirst()
    }

    /// 关掉表单后交给共享的克隆列表，克隆进度与失败恢复均由列表呈现。
    private func start() {
        let options: SVNCloneLayout =
            switch layout {
            case .single: .single
            case .standard: .standard
            case .custom:
                .custom(
                    trunk: trunk.trimmingCharacters(in: .whitespacesAndNewlines),
                    branches: branches.trimmingCharacters(in: .whitespacesAndNewlines),
                    tags: tags.trimmingCharacters(in: .whitespacesAndNewlines)
                )
            }
        let clone = RepositoryClone(
            url: address.trimmingCharacters(in: .whitespacesAndNewlines),
            destination: .local(path: expandedPath),
            svnLayout: options
        )

        close()
        submit(clone)
    }

    /// 选定空目录作为克隆目标，也可以在面板里新建目录。
    private func chooseDirectory() {
        guard let window = NSApp.keyWindow else { return }

        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.directoryURL = URL(fileURLWithPath: CloneDirectory.current, isDirectory: true)
        panel.beginSheetModal(for: window) { response in
            guard response == .OK, let url = panel.url else { return }
            path = url.path
        }
    }
}
