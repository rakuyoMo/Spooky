import Foundation
import JavaScriptCore
import SpookyDomain

// MARK: - SyntaxActor

/// 语法着色的全局 actor，负责 highlight.js 上下文的借还；脚本不在这里执行，每份上下文在自己的串行队列上运行。
@globalActor
public actor SyntaxActor {
    /// 唯一实例。
    public static let shared = SyntaxActor()
}

// MARK: - HighlightRuntime

/// 一份载入了 highlight.js 全部语言的 JavaScript 上下文，负责语言名查找、按内容识别与着色。
///
/// 上下文在自己的串行队列上创建，之后也只在这条队列上使用，同一个上下文不会被多个线程同时使用。
public actor HighlightRuntime {
    /// highlight.js 里纯文本的语言名，按它着色没有任何记号。
    public static let plaintext = "plaintext"

    /// 随 `SpookyMacAdapters` 资源包打包的 HighlightJS 目录，供关于窗口读取许可证。
    public static var highlightJSDirectory: URL? {
        Bundle.module.url(forResource: "HighlightJS", withExtension: nil)
    }

    /// 执行这份上下文全部脚本的串行队列。
    private let queue: DispatchSerialQueue

    /// 运行脚本的上下文。
    private let context: JSContext

    /// 脚本里的全局对象 `hljs`。
    private let hljs: JSValue

    /// 小写的语言名与别名对应的语言名。
    private let names: [String: String]

    /// actor 的任务都在这份上下文的串行队列上执行。
    public nonisolated var unownedExecutor: UnownedSerialExecutor {
        queue.asUnownedSerialExecutor()
    }

    /// 依次执行核心脚本与其余各语言的脚本；随应用交付的脚本无法执行时直接终止。
    ///
    /// - Parameter queue: 这份上下文专用的串行队列，构造本身也在这条队列上调用。
    public init(queue: DispatchSerialQueue) {
        guard
            let directory = Self.highlightJSDirectory,
            let context = JSContext()
        else { preconditionFailure("highlight.js 无法载入") }

        let core = directory.appending(path: "highlight.min.js")
        let languages = (try? FileManager.default.contentsOfDirectory(
            at: directory.appending(path: "languages"),
            includingPropertiesForKeys: nil
        )) ?? []

        Self.evaluate(core, in: context)

        let hljs: JSValue = context.objectForKeyedSubscript("hljs")

        // 其余语言各有一个脚本，执行时注册到同一个 hljs
        for file in languages.sorted(by: { $0.lastPathComponent < $1.lastPathComponent }) {
            Self.evaluate(file, in: context)
        }

        self.queue = queue
        self.context = context
        self.hljs = hljs
        names = Self.languageNames(of: hljs)
    }

    /// 按语言名或别名查找语言，不区分大小写，规则与 highlight.js 的 `getLanguage` 相同。
    public func language(named name: String) -> String? {
        names[name.lowercased()]
    }

    /// 由 highlight.js 在全部允许自动识别的语言中按内容判断；判断不出时为空。
    public func detectLanguage(in text: String) -> String? {
        let result = hljs.invokeMethod("highlightAuto", withArguments: [text])

        defer { context.exception = nil }

        guard
            context.exception == nil,
            let language = result?.forProperty("language"),
            language.isString
        else { return nil }

        return language.toString()
    }

    /// 给整段文本着色，把 highlight.js 输出的 HTML 按行还原成片段。
    ///
    /// - Returns: 与文本行一一对应的片段；排到时所在任务已经取消、或脚本出错时为空。
    public func highlight(_ text: String, as language: String) -> [[SyntaxSpan]]? {
        // 等上下文期间视图已经换掉了内容，不再执行脚本
        guard !Task.isCancelled else {
            return nil
        }

        let options: [String: Any] = ["language": language, "ignoreIllegals": false]
        let result = hljs.invokeMethod("highlight", withArguments: [text, options])

        // 未知语言等异常按纯文本处理
        guard
            context.exception == nil,
            let html = result?.forProperty("value"),
            html.isString,
            let string = JSValueToStringCopy(context.jsGlobalContextRef, html.jsValueRef, nil)
        else {
            context.exception = nil
            return nil
        }

        defer { JSStringRelease(string) }

        // 直接读取脚本字符串的 UTF-16 码元，不再转成 Swift 字符串
        let units = UnsafeBufferPointer(
            start: JSStringGetCharactersPtr(string),
            count: JSStringGetLength(string)
        )

        return HighlightMarkup.lines(of: units, language: language)
    }
}

// MARK: - HighlightRuntime Private

extension HighlightRuntime {
    /// 执行一个随应用交付的脚本；读不到或执行出错时直接终止。
    private static func evaluate(_ file: URL, in context: JSContext) {
        guard let script = try? String(contentsOf: file, encoding: .utf8) else {
            preconditionFailure("highlight.js 无法载入")
        }

        context.evaluateScript(script, withSourceURL: file)

        guard context.exception == nil else {
            preconditionFailure("highlight.js 无法载入")
        }
    }

    /// 已注册的全部语言名。
    private static func languageList(of hljs: JSValue) -> [String] {
        hljs.invokeMethod("listLanguages", withArguments: [])?.toArray() as? [String] ?? []
    }

    /// 按 highlight.js 的规则建立名称表：后注册语言的别名覆盖先注册的，语言名优先于别名。
    private static func languageNames(of hljs: JSValue) -> [String: String] {
        let languages = languageList(of: hljs)
        var names: [String: String] = [:]

        for language in languages {
            let definition = hljs.invokeMethod("getLanguage", withArguments: [language])
            let aliases = definition?.forProperty("aliases")?.toArray() as? [String] ?? []

            for alias in aliases {
                names[alias.lowercased()] = language
            }
        }

        for language in languages {
            names[language] = language
        }

        return names
    }
}

// MARK: - HighlightSyntaxEngine

/// 基于 JavaScriptCore 与 highlight.js 的 ``SyntaxEnginePort`` 适配器，维护最多两份串行上下文。
package actor HighlightSyntaxEngine: SyntaxEnginePort {
    /// 进程内复用的默认语法引擎实例。
    package static let shared = HighlightSyntaxEngine()

    /// 同时存在的 highlight.js 上下文数目上限：一份被已取消的长任务占着时，新的请求由另一份接手。
    private static let runtimeLimit = 2

    /// 空闲上下文池。
    private var idleRuntimes: [HighlightRuntime] = []

    /// 已创建的上下文数目。
    private var runtimeCount = 0

    /// 上下文都在使用、数目已到上限时等待的请求，先到先得。
    private var waiters: [CheckedContinuation<HighlightRuntime, Never>] = []

    /// 创建独立的 highlight.js 语法引擎池。
    package init() { }

    /// 按语言名或别名查找语言规范名。
    package func language(named name: String) async -> String? {
        await withRuntime { await $0.language(named: name) }
    }

    /// 按内容自动检测语言规范名。
    package func detectLanguage(in text: String) async -> String? {
        await withRuntime { await $0.detectLanguage(in: text) }
    }

    /// 按指定语言对整段文本逐行着色。
    package func highlight(_ text: String, as language: String) async -> [[SyntaxSpan]]? {
        await withRuntime { await $0.highlight(text, as: language) }
    }

    /// 借一份空闲上下文执行一次识别或着色，用完交给等待队列或放回空闲池。
    private func withRuntime<Result: Sendable>(
        _ body: (HighlightRuntime) async -> Result
    ) async -> Result {
        let runtime = await checkOutRuntime()
        let result = await body(runtime)

        if waiters.isEmpty {
            idleRuntimes.append(runtime)
        } else {
            waiters.removeFirst().resume(returning: runtime)
        }

        return result
    }

    /// 取一份空闲上下文；没有空闲时新建，达到上限时排队等待。
    private func checkOutRuntime() async -> HighlightRuntime {
        if let runtime = idleRuntimes.popLast() {
            return runtime
        }

        guard runtimeCount < Self.runtimeLimit else {
            return await withCheckedContinuation { waiters.append($0) }
        }

        runtimeCount += 1
        let queue = DispatchSerialQueue(label: "com.rakuyo.spooky.syntax", qos: .userInitiated)

        return await withCheckedContinuation { continuation in
            queue.async {
                continuation.resume(returning: HighlightRuntime(queue: queue))
            }
        }
    }
}
