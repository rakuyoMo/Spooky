import Foundation
import SpookyDomain

// MARK: - SyntaxHighlightCoordinator

/// 无头语法识别与着色协调器：按文件名、扩展名与 `#!` 解释器解析语言，
/// 将别名查找、内容自动检测与语法分词委托给注入的 `SyntaxEnginePort`，不直接依赖 JavaScriptCore。
public struct SyntaxHighlightCoordinator: Sendable {
    /// 路径识别的结果；明确的纯文本与需要全文判断的未知类型分开。
    public enum PathLanguage: Equatable, Sendable {
        /// 已知语言的规范名。
        case language(String)

        /// 明确对应纯文本，不按内容识别。
        case plaintext

        /// 文件名与扩展名都无法识别。
        case unknown
    }

    /// 纯文本语言名。
    public static let plaintext = "plaintext"

    /// 扩展名无法识别时，只对不超过这个字符数的内容按内容识别语言。
    public static let unknownFileLimit = 20_000

    /// 没有扩展名的常见文件按完整文件名对应语言。
    private static let fileNames = [
        "Makefile": "makefile",
        "makefile": "makefile",
        "GNUmakefile": "makefile",
        "Dockerfile": "dockerfile",
        "Containerfile": "dockerfile",
        "Gemfile": "ruby",
        "Rakefile": "ruby",
        "Podfile": "ruby",
        "Fastfile": "ruby",
        "Brewfile": "ruby",
        ".bashrc": "bash",
        ".zshrc": "bash",
        ".profile": "bash",
        ".bash_profile": "bash",
        ".zprofile": "bash",
        ".babelrc": "json",
        ".eslintrc": "json",
        ".gitconfig": "ini",
        ".gitmodules": "ini",
        ".editorconfig": "ini",
    ]

    /// 优先于引擎默认别名查找的小写扩展名映射表。
    private static let extensions = [
        "m": "objectivec",
        "pch": "objectivec",
        "sc": "scala",
        "pyw": "python",
        "pyi": "python",
        "rake": "ruby",
        "t": "perl",
        "ksh": "bash",
        "command": "bash",
        "geojson": "json",
        "webmanifest": "json",
        "cfg": "ini",
        "conf": "ini",
        "editorconfig": "ini",
        "xib": "xml",
        "storyboard": "xml",
        "xcscheme": "xml",
        "xcworkspacedata": "xml",
        "xslt": "xml",
        "entitlements": "xml",
        "stringsdict": "xml",
        "csproj": "xml",
        "resx": "xml",
        "htm": "xml",
        "vue": "xml",
        "sass": "css",
        "mdown": "markdown",
        "adb": "ada",
        "ads": "ada",
        "aj": "aspectj",
        "asm": "x86asm",
        "s": "x86asm",
        "bas": "basic",
        "cljc": "clojure",
        "cljs": "clojure",
        "csx": "csharp",
        "jl": "julia",
        "lhs": "haskell",
        "litcoffee": "coffeescript",
        "ma": "mathematica",
        "ml": "ocaml",
        "mli": "ocaml",
        "p": "prolog",
        "pro": "prolog",
        "pbxproj": "json",
        "php": "php-template",
        "rslib": "rust",
        "scpt": "applescript",
        "scptd": "applescript",
        "shtm": "xml",
        "shtml": "xml",
        "xht": "xml",
        "xhtm": "xml",
        "ss": "scheme",
        "strings": "objectivec",
        "svelte": "javascript",
        "vbe": "vbscript",
        "wsc": "vbscript",
        "wsf": "vbscript",
        "vhd": "vhdl",
    ]

    /// 首行 `#!` 中的解释器对应的语言。
    private static let interpreters = [
        "node": "javascript",
        "python": "python",
        "ruby": "ruby",
        "php": "php",
        "perl": "perl",
        "lua": "lua",
        "sh": "bash",
        "bash": "bash",
        "zsh": "bash",
        "ksh": "bash",
        "dash": "bash",
    ]

    /// 注入的语法着色引擎端口。
    private let engine: any SyntaxEnginePort

    /// 使用指定的语法引擎端口创建协调器。
    package init(engine: any SyntaxEnginePort) {
        self.engine = engine
    }

    /// 按首行 `#!` 的解释器识别，`/usr/bin/env python3` 与 `/bin/bash` 都能对应。
    public static func interpreterLanguage(of content: String) -> String? {
        guard content.hasPrefix("#!") else {
            return nil
        }

        let firstLine = content.dropFirst(2).prefix { $0 != "\n" }
        let words = firstLine
            .split(separator: " ")
            .map { $0.split(separator: "/").last.map(String.init) ?? "" }

        // env 之后的第一个非选项参数才是解释器
        let program = words.first == "env" ? words.dropFirst().first { !$0.hasPrefix("-") } : words.first

        // python3、python3.12 这类带版本号的名字按去掉版本号后的名字匹配
        let versionCharacters = CharacterSet.decimalDigits.union(CharacterSet(charactersIn: "."))

        return program
            .map { $0.trimmingCharacters(in: versionCharacters) }
            .flatMap { interpreters[$0] }
    }

    /// 识别文件的语言；识别不了时返回 nil，调用方按纯文本显示。
    public func language(forPath path: String, content: String?) async -> String? {
        switch await pathLanguage(forPath: path, content: content) {
        case .language(let language):
            return language

        case .plaintext:
            return nil

        case .unknown:
            break
        }

        // 扩展名不认识时才看内容：先看首行的 `#!`，再交由引擎自动检测
        guard let content, content.count <= Self.unknownFileLimit else {
            return nil
        }

        if let language = Self.interpreterLanguage(of: content) {
            return language
        }

        return await engine.detectLanguage(in: content)
    }

    /// 依次按完整文件名、头文件内容、自带扩展名与引擎语言别名识别。
    public func pathLanguage(forPath path: String, content: String?) async -> PathLanguage {
        let name = path.split(separator: "/").last.map(String.init) ?? path
        let pathExtension = name.lastIndex(of: ".").map { name[name.index(after: $0)...].lowercased() } ?? ""

        if let language = Self.fileNames[name] {
            return .language(language)
        }

        // `.h` 文件中的 Objective-C 标记不受未知文件识别上限限制
        if pathExtension == "h" {
            let markers = ["#import", "@class", "@interface", "@protocol", "@import", "@\""]
            let isObjectiveC = markers.contains { content?.contains($0) ?? false }
            return .language(isObjectiveC ? "objectivec" : "cpp")
        }

        if let language = Self.extensions[pathExtension] {
            return .language(language)
        }

        guard
            !pathExtension.isEmpty,
            let language = await engine.language(named: pathExtension)
        else { return .unknown }

        return language == Self.plaintext ? .plaintext : .language(language)
    }

    /// 对整段文本着色；任务已取消或引擎返回 nil 时返回空数组。
    public func highlight(_ text: String, as language: String) async -> [[SyntaxSpan]] {
        let lines = await engine.highlight(text, as: language)

        guard !Task.isCancelled, let lines else {
            return []
        }

        return lines
    }
}
