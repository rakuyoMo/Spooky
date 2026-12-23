import Foundation
import SpookyCoreBindings

// MARK: - SpookyURLError

/// 解析或校验外部链接时返回的结构化错误类别。
public enum SpookyURLError: Error, Equatable, Sendable {
    /// 链接语法或百分号编码损坏。
    case malformedURL

    /// 链接协议不受支持。
    case unsupportedScheme

    /// `spooky://` 链接动作不受支持。
    case unsupportedAction

    /// 仓库位置或种类无效。
    case invalidRepositoryLocation

    /// 视图、分支或提交参数无效。
    case invalidDestination

    /// 克隆地址无效。
    case invalidCloneURL

    /// GitHub Desktop 链接指向不受信任或格式非法的仓库地址。
    case invalidGitHubRepository

    // swiftformat:disable acronyms
    /// 从 Rust UniFFI 错误类型还原领域层错误。
    package init(ffi: FfiSpookyUrlError) {
        switch ffi {
        case .MalformedUrl: self = .malformedURL

        case .UnsupportedScheme: self = .unsupportedScheme

        case .UnsupportedAction: self = .unsupportedAction

        case .InvalidRepositoryLocation: self = .invalidRepositoryLocation

        case .InvalidDestination: self = .invalidDestination

        case .InvalidCloneUrl: self = .invalidCloneURL

        case .InvalidGitHubRepository: self = .invalidGitHubRepository
        }
    }

    // swiftformat:enable acronyms
}

// MARK: - SpookyURL

/// App 接收的链接：打开仓库并切到某个视图、提交或分支，或者打开克隆对话框。
///
/// - `spooky://open?repository=<位置>[&view=…][&commit=<哈希>][&branch=<分支>]`：位置是本机绝对路径，或 `<主机别名>:<远端路径>`；
///   `view` 取 `workingCopy`、`history`、`commit`、`stashes`、`reflog`、`pullRequests`、`branchesReview`、`settings`、`remote`、
///   `submodule`、`worktree`、`fileHistory`、`file`，另可带 `ref`、`commit`、`remote`、`path`、`revision`、`mode`，
///   与窗口恢复的视图引用相同
/// - `spooky://clone?url=<远端地址>`
/// - github.com 的 “Open with Desktop” 链接 `x-github-client://openRepo/<仓库网址>` 与 `github-mac://openRepo/<仓库网址>`：
///   只接受 github.com 的 https 仓库网址，打开克隆对话框
///
/// 解析不出、参数不全或地址不可信的链接抛出结构化错误或返回 nil，App 只显示错误、不执行任何动作。
public enum SpookyURL: Equatable, Sendable {
    /// 打开仓库；视图为 nil 时显示仓库保存的视图状态。
    case open(RepositoryLocation, RepositoryDestination?)

    /// 打开克隆对话框，预填远端地址。
    case clone(String)

    /// App 自己的链接协议。
    public static let scheme = "spooky"

    /// github.com 的 “Open with Desktop” 链接使用的两个协议。
    public static let githubSchemes = ["x-github-client", "github-mac"]

    /// 编码为规范 `spooky://` 链接字符串。
    public var string: String {
        // swiftformat:disable:next acronyms
        spookyUrlEncode(url: ffiValue)
    }

    // swiftformat:disable acronyms
    /// 转为 Rust UniFFI 导出的外部链接枚举。
    package var ffiValue: FfiSpookyUrl {
        switch self {
        case .open(let location, let destination):
            .open(location: location.ffiValue, destination: destination?.ffiValue)

        case .clone(let url):
            .clone(url: url)
        }
    }

    /// 从 Rust UniFFI 导出的外部链接还原领域模型。
    package init(ffi: FfiSpookyUrl) {
        switch ffi {
        case .open(let location, let destination):
            self = .open(
                RepositoryLocation(ffi: location),
                destination.map(RepositoryDestination.init(ffi:))
            )

        case .clone(let url):
            self = .clone(url)
        }
    }

    // swiftformat:enable acronyms

    /// 解析链接文本；不认识或不可信时返回 nil。
    public init?(string: String) {
        guard let parsed = try? Self.parse(string) else {
            return nil
        }

        self = parsed
    }

    /// 解析链接；不认识或不可信时返回 nil。
    public init?(_ url: URL) {
        guard let parsed = try? Self.parse(url) else {
            return nil
        }

        self = parsed
    }

    // swiftformat:disable acronyms
    /// 解析外部链接文本；无效或不可信时抛出结构化 ``SpookyURLError``。
    ///
    /// - Parameter string: 待解析的原始链接文本。
    public static func parse(_ string: String) throws(SpookyURLError) -> Self {
        do {
            return try Self(ffi: spookyUrlParse(input: string))
        } catch let error as FfiSpookyUrlError {
            throw SpookyURLError(ffi: error)
        } catch {
            throw .malformedURL
        }
    }

    // swiftformat:enable acronyms

    /// 解析 `URL` 形式的外部链接；无效或不可信时抛出结构化 ``SpookyURLError``。
    ///
    /// - Parameter url: 待解析的系统 `URL`。
    public static func parse(_ url: URL) throws(SpookyURLError) -> Self {
        try Self.parse(url.absoluteString)
    }

    /// 编码为字符串并经解析器往返校验后构造 `URL`，确保发往系统与 CLI 的链接完全合法。
    public func validatedURL() throws(SpookyURLError) -> URL {
        let encoded = string
        let reparsed = try Self.parse(encoded)

        guard reparsed == self, let url = URL(string: encoded) else {
            throw .malformedURL
        }

        return url
    }
}
