import AppKit
import SpookyMacAdapters

// MARK: - AboutLibrary

/// App 使用的第三方资源：名称、版本、主页、许可证名称，以及随 App 附带的许可证全文。
struct AboutLibrary: Equatable {
    /// 内置编辑器配色的来源与许可证，随 SwiftPM 资源包分发。
    static let editorThemes: [Self] = [
        Self(
            name: "One Dark Theme",
            version: nil,
            homepage: "https://github.com/one-dark/jetbrains-one-dark-theme",
            licenseName: "ISC License",
            licenseURL: Bundle.module.url(forResource: "OneDark-LICENSE", withExtension: "txt")
        ),
        Self(
            name: "Dracula for JetBrains",
            version: nil,
            homepage: "https://github.com/dracula/jetbrains",
            licenseName: "MIT License",
            licenseURL: Bundle.module.url(forResource: "Dracula-LICENSE", withExtension: "txt")
        ),
        Self(
            name: "Material Theme UI Lite",
            version: nil,
            homepage: "https://github.com/AtomMaterialUI/material-theme-ui-lite",
            licenseName: "MIT License",
            licenseURL: Bundle.module.url(forResource: "MaterialThemeUILite-LICENSE", withExtension: "txt")
        ),
        Self(
            name: "Mariana · Rakuyo",
            version: nil,
            homepage: "https://github.com/rakuyoMo/xcode-theme",
            licenseName: "MIT License",
            licenseURL: Bundle.module.url(forResource: "RakuyoXcodeTheme-LICENSE", withExtension: "txt")
        ),
    ]

    /// 库的名称。
    let name: String

    /// 编进 App 的版本；从上游提交取配色时省略版本。
    let version: String?

    /// 项目主页。
    let homepage: String

    /// 许可证的名称。
    let licenseName: String

    /// 许可证全文的位置；文件不存在时只列上面几项。
    let licenseURL: URL?

    /// 编进 App 的第三方库，版本与 `Package.resolved`、`Cargo.lock` 及 README 的第三方列表一致。
    ///
    /// - Parameters:
    ///   - resources: App 包的 `Contents/Resources`，放着打包时拷进来的 Sparkle 与 Rust 依赖的许可证。
    ///   - octicons: 资源包里 Octicons 的目录，许可证与图标放在一起。
    ///   - primer: 资源包里 Primer Primitives 的许可证，内置的 GitHub 主题取它的配色。
    static func bundled(resources: URL?, octicons: URL?, primer: URL?) -> [Self] {
        [
            Self(
                name: "Sparkle",
                version: "2.10.0",
                homepage: "https://sparkle-project.org",
                licenseName: "MIT License",
                licenseURL: resources?.appending(path: "Sparkle-LICENSE.txt")
            ),
            Self(
                name: "Octicons",
                version: "19.43.0",
                homepage: "https://primer.style/octicons",
                licenseName: "MIT License",
                licenseURL: octicons?.appending(path: "LICENSE")
            ),
            Self(
                name: "Primer Primitives",
                version: "11.10.0",
                homepage: "https://github.com/primer/primitives",
                licenseName: "MIT License",
                licenseURL: primer
            ),
        ] + rustCoreLibraries(resources: resources)
    }

    /// 编进 App 的 Rust 运行时核心依赖，许可证在打包时拷进 `Contents/Resources`。
    ///
    /// - Parameter resources: App 包的 `Contents/Resources` 目录。
    private static func rustCoreLibraries(resources: URL?) -> [Self] {
        [
            Self(
                name: "uniffi-rs",
                version: "0.33.0",
                homepage: "https://github.com/mozilla/uniffi-rs",
                licenseName: "MPL-2.0",
                licenseURL: resources?.appending(path: "uniffi-LICENSE.txt")
            ),
            Self(
                name: "flate2",
                version: "1.1.11",
                homepage: "https://github.com/rust-lang/flate2-rs",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "flate2-LICENSE.txt")
            ),
            Self(
                name: "tar",
                version: "0.4.47",
                homepage: "https://github.com/alexcrichton/tar-rs",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "tar-LICENSE.txt")
            ),
            Self(
                name: "getrandom",
                version: "0.4.4",
                homepage: "https://github.com/rust-random/getrandom",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "getrandom-LICENSE.txt")
            ),
            Self(
                name: "sha2",
                version: "0.11.3",
                homepage: "https://github.com/RustCrypto/hashes",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "sha2-LICENSE.txt")
            ),
            Self(
                name: "tracing",
                version: "0.1.45",
                homepage: "https://github.com/tokio-rs/tracing",
                licenseName: "MIT",
                licenseURL: resources?.appending(path: "tracing-LICENSE.txt")
            ),
            Self(
                name: "tokio",
                version: "1.54.2",
                homepage: "https://tokio.rs",
                licenseName: "MIT",
                licenseURL: resources?.appending(path: "tokio-LICENSE.txt")
            ),
            Self(
                name: "libc",
                version: "0.2.191",
                homepage: "https://github.com/rust-lang/libc",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "libc-LICENSE.txt")
            ),
            Self(
                name: "serde",
                version: "1.0.230",
                homepage: "https://serde.rs",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "serde-LICENSE.txt")
            ),
            Self(
                name: "serde_json",
                version: "1.0.157",
                homepage: "https://github.com/serde-rs/json",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "serde_json-LICENSE.txt")
            ),
            Self(
                name: "notify",
                version: "8.2.2",
                homepage: "https://github.com/notify-rs/notify",
                licenseName: "CC0-1.0",
                licenseURL: resources?.appending(path: "notify-LICENSE.txt")
            ),
        ]
            + rustExtraLibraries(resources: resources)
    }

    /// 编进 App 的 Rust 扩展依赖，涵盖 Unicode 文本处理、网络请求与语法高亮。
    ///
    /// - Parameter resources: App 包的 `Contents/Resources` 目录。
    private static func rustExtraLibraries(resources: URL?) -> [Self] {
        rustUnicodeLibraries(resources: resources)
            + rustNetworkingLibraries(resources: resources)
            + rustSyntaxLibraries(resources: resources)
    }

    /// 编进 App 的 Rust 语法高亮依赖，用于跨平台词法高亮、语法包嵌入与正则匹配。
    ///
    /// - Parameter resources: App 包的 `Contents/Resources` 目录。
    private static func rustSyntaxLibraries(resources: URL?) -> [Self] {
        [
            Self(
                name: "syntect",
                version: "5.3.0",
                homepage: "https://github.com/trishume/syntect",
                licenseName: "MIT",
                licenseURL: resources?.appending(path: "syntect-LICENSE.txt")
            ),
            Self(
                name: "two-face",
                version: "0.5.3",
                homepage: "https://github.com/CosmicHorrorDev/two-face",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "two-face-LICENSE.txt")
            ),
            Self(
                name: "fancy-regex",
                version: "0.16.2",
                homepage: "https://github.com/fancy-regex/fancy-regex",
                licenseName: "MIT",
                licenseURL: resources?.appending(path: "fancy-regex-LICENSE.txt")
            ),
        ]
    }

    /// 编进 App 的 Rust Unicode 处理依赖，用于行内 Diff 的字符分类、规范化与分词。
    ///
    /// - Parameter resources: App 包的 `Contents/Resources` 目录。
    private static func rustUnicodeLibraries(resources: URL?) -> [Self] {
        [
            Self(
                name: "unicode-general-category",
                version: "1.1.0",
                homepage: "https://github.com/yeslogic/unicode-general-category",
                licenseName: "Apache-2.0",
                licenseURL: resources?.appending(path: "unicode-general-category-LICENSE.txt")
            ),
            Self(
                name: "unicode-normalization",
                version: "0.1.26",
                homepage: "https://github.com/unicode-rs/unicode-normalization",
                licenseName: "MIT / Unicode-3.0",
                licenseURL: resources?.appending(path: "unicode-normalization-LICENSE.txt")
            ),
            Self(
                name: "unicode-segmentation",
                version: "1.14.0",
                homepage: "https://github.com/unicode-rs/unicode-segmentation",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "unicode-segmentation-LICENSE.txt")
            ),
        ]
    }

    /// 编进 App 的 Rust HTTP 与 TLS 依赖，用于托管平台接口请求与系统证书校验。
    ///
    /// - Parameter resources: App 包的 `Contents/Resources` 目录。
    private static func rustNetworkingLibraries(resources: URL?) -> [Self] {
        [
            Self(
                name: "reqwest",
                version: "0.13.5",
                homepage: "https://github.com/seanmonstar/reqwest",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "reqwest-LICENSE.txt")
            ),
            Self(
                name: "rustls",
                version: "0.23.49",
                homepage: "https://rustls.dev",
                licenseName: "Apache-2.0 / ISC / MIT",
                licenseURL: resources?.appending(path: "rustls-LICENSE.txt")
            ),
            Self(
                name: "rustls-graviola",
                version: "0.4.6",
                homepage: "https://github.com/ctz/graviola",
                licenseName: "Apache-2.0 / ISC / MIT-0",
                licenseURL: resources?.appending(path: "rustls-graviola-LICENSE.txt")
            ),
            Self(
                name: "graviola",
                version: "0.4.6",
                homepage: "https://github.com/ctz/graviola",
                licenseName: "Apache-2.0 / ISC / MIT-0",
                licenseURL: resources?.appending(path: "graviola-LICENSE.txt")
            ),
            Self(
                name: "rustls-platform-verifier",
                version: "0.7.1",
                homepage: "https://github.com/rustls/rustls-platform-verifier",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "rustls-platform-verifier-LICENSE.txt")
            ),
            Self(
                name: "url",
                version: "2.5.9",
                homepage: "https://github.com/servo/rust-url",
                licenseName: "MIT / Apache-2.0",
                licenseURL: resources?.appending(path: "url-LICENSE.txt")
            ),
        ]
    }
}

// MARK: - AboutDocument

/// 关于窗口以 sheet 显示的两份文档：Acknowledgements 列出第三方资源的许可证，License 是 Spooky 的 GPL-3.0 许可证。
enum AboutDocument {
    /// 许可证文件按固定列宽手动折行；不短于这个字符数的行视为被折断的行，下一行接回它后面。
    private static let wrappedLineLength = 60

    /// App 包里 Spooky 的许可证；`swift run` 没有 App 包时为 nil。
    static var licenseURL: URL? {
        Bundle.main.url(forResource: "LICENSE", withExtension: "txt")
    }

    /// 这个构建里的第三方库与配色：Sparkle 与 Rust 依赖的许可证在 App 包，其余的在 SwiftPM 资源包。
    static var libraries: [AboutLibrary] {
        AboutLibrary.bundled(
            resources: Bundle.main.resourceURL,
            octicons: PullRequestStateIcon.directory,
            primer: Bundle.module.url(forResource: "PrimerPrimitives-LICENSE", withExtension: "txt")
        ) + AboutLibrary.editorThemes
    }

    /// Acknowledgements 在标题下逐个列出第三方资源的名称、版本、主页与许可证全文。
    ///
    /// - Parameter libraries: 要列出的第三方资源，按顺序排列。
    static func acknowledgements(_ libraries: [AboutLibrary]) -> NSAttributedString {
        let document = NSMutableAttributedString()
        document.append(paragraph(AppLocalization.text("about.acknowledgements"), font: .systemFont(ofSize: 22, weight: .bold)))

        for library in libraries {
            let title = [library.name, library.version].compactMap { $0 }.joined(separator: " ")

            document.append(paragraph(""))
            document.append(paragraph(title, font: .systemFont(ofSize: 15, weight: .bold)))
            document.append(paragraph(library.homepage, link: URL(string: library.homepage)))
            document.append(paragraph(library.licenseName))

            // 许可证全文与上面几行隔一个空行；文件读不到时只留上面几行
            if let text = library.licenseURL.flatMap({ try? String(contentsOf: $0, encoding: .utf8) }) {
                document.append(paragraph(""))
                document.append(paragraph(reflow(text)))
            }
        }

        return document
    }

    /// License：许可证全文；文件读不到时为 nil。
    ///
    /// - Parameter url: 许可证文件。
    static func license(at url: URL) -> NSAttributedString? {
        guard let text = try? String(contentsOf: url, encoding: .utf8) else {
            return nil
        }

        return paragraph(reflow(text))
    }

    /// 把许可证里手动折断的行接回段落，交给文本视图按 sheet 的宽度折行。
    ///
    /// 空行分段，行首的缩进去掉；一行不短于 ``wrappedLineLength`` 个字符、下一行又不是列表项时，下一行接在它后面。
    /// 版权行、标题与分隔线这些短行，以及列表项，各自成行。
    ///
    /// - Parameter text: 许可证文件的原文。
    static func reflow(_ text: String) -> String {
        var lines: [String] = []
        var continues = false

        for raw in text.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = raw.trimmingCharacters(in: .whitespaces)

            if continues, !line.isEmpty, line.prefixMatch(of: /(\d+\.|\(\w+\)|[-*•])\s/) == nil {
                lines[lines.count - 1] += " " + line
            } else {
                lines.append(line)
            }

            // 按原文这一行的长度判断它是不是被折断的，接上去之后的长度不算
            continues = raw.count >= wrappedLineLength
        }

        return lines.joined(separator: "\n").trimmingCharacters(in: .newlines)
    }

    /// 一段 13 pt 的正文或指定字体的标题，以换行结尾；行距 1.5 pt。
    ///
    /// - Parameters:
    ///   - text: 这一段的文字，可以含有换行。
    ///   - font: 字体。
    ///   - link: 整段链接到的地址。
    private static func paragraph(
        _ text: String,
        font: NSFont = .systemFont(ofSize: 13),
        link: URL? = nil
    ) -> NSAttributedString {
        let style = NSMutableParagraphStyle()
        style.lineSpacing = 1.5

        let paragraph = NSMutableAttributedString(
            string: text + "\n",
            attributes: [.font: font, .foregroundColor: NSColor.textColor, .paragraphStyle: style]
        )

        // 链接只覆盖文字，不带上结尾的换行
        if let link {
            paragraph.addAttribute(.link, value: link, range: NSRange(text.startIndex..., in: text))
        }

        return paragraph
    }
}

// MARK: - AboutDocumentViewController

/// 关于窗口上以 sheet 显示的文档：360 × 460 的白底只读文本，可以选中、查找与滚动；左上角的按钮或 Esc 关闭。
final class AboutDocumentViewController: NSViewController {
    /// sheet 的尺寸。
    static let size = NSSize(width: 360, height: 460)

    /// 显示的文档。
    private let document: NSAttributedString

    /// 建立显示指定文档的 sheet。
    ///
    /// - Parameter document: 要显示的文档。
    init(document: NSAttributedString) {
        self.document = document
        super.init(nibName: nil, bundle: nil)
    }

    /// sheet 只由代码创建。
    @available(*, unavailable)
    required init?(coder _: NSCoder) {
        nil
    }

    /// 文本铺满整个 sheet，四周留 24 pt；关闭按钮浮在左上角，不随文本滚动。
    override func loadView() {
        let scrollView = NSTextView.scrollableTextView()
        scrollView.scrollerInsets = NSEdgeInsets(top: 4, left: 0, bottom: 4, right: 0)

        if let textView = scrollView.documentView as? NSTextView {
            configure(textView)
        }

        let closeButton = NSButton(
            image: NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: nil) ?? NSImage(),
            target: self,
            action: #selector(dismiss(_:) as (Any?) -> Void)
        )
        closeButton.isBordered = false
        closeButton.imageScaling = .scaleProportionallyUpOrDown
        closeButton.contentTintColor = .secondaryLabelColor
        closeButton.setAccessibilityLabel(AppLocalization.text("action.close"))

        let root = NSView(frame: NSRect(origin: .zero, size: Self.size))

        // 文档是白底的页面，深色外观下也按浅色外观取色
        root.appearance = NSAppearance(named: .aqua)

        for subview in [scrollView, closeButton] {
            subview.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview(subview)
        }

        NSLayoutConstraint.activate([
            scrollView.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            scrollView.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            scrollView.topAnchor.constraint(equalTo: root.topAnchor),
            scrollView.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            scrollView.widthAnchor.constraint(equalToConstant: Self.size.width),
            scrollView.heightAnchor.constraint(equalToConstant: Self.size.height),

            closeButton.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 10),
            closeButton.topAnchor.constraint(equalTo: root.topAnchor, constant: 10),
            closeButton.widthAnchor.constraint(equalToConstant: 13),
            closeButton.heightAnchor.constraint(equalToConstant: 13),
        ])

        view = root
    }

    /// Esc 关闭 sheet。
    override func cancelOperation(_: Any?) {
        dismiss(nil)
    }

    /// 只读、可选中与查找的文本，不提供撤销、字体面板与格式栏。
    private func configure(_ textView: NSTextView) {
        textView.textContainerInset = NSSize(width: 24, height: 24)
        textView.isEditable = false
        textView.allowsUndo = false
        textView.isSelectable = true
        textView.usesFontPanel = false
        textView.usesInspectorBar = false
        textView.usesFindPanel = true
        textView.textStorage?.setAttributedString(document)
    }
}
