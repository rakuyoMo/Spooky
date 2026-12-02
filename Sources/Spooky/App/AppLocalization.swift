import Foundation
import SpookyMacAdapters

// MARK: - AppLocalization

/// App 文案统一从资源包读取，语言由系统及应用的 AppleLanguages 偏好决定。
enum AppLocalization {
    /// 支持的语言；资源包的开发语言提供英文回退。
    static let languages = ["en", "zh-Hans", "zh-Hant", "ja", "ko", "de", "fr", "es"]

    /// 应用的 SwiftPM 资源包。
    static let bundle = Bundle.module

    /// 读取并格式化当前语言的文案，不以键名作为回退文本。
    static func text(_ key: String, _ arguments: CVarArg...) -> String {
        text(key, arguments: arguments)
    }

    /// 与 ``text(_:_:)`` 相同，格式参数以数组传入，供转发可变参数的调用方使用。
    static func text(_ key: String, arguments: [CVarArg]) -> String {
        String(format: format(key), locale: Locale.current, arguments: arguments)
    }

    /// 当前语言未经格式化的文案，供要自己按参数位置排版的调用方使用。
    static func format(_ key: String) -> String {
        let localized = bundle.localizedString(forKey: key, value: nil, table: nil)

        // 英文兜底独立于当前系统语言，缺失的翻译不能直接暴露资源键。
        guard
            localized == key,
            let url = bundle.url(forResource: "en", withExtension: "lproj"),
            let english = Bundle(url: url)
        else { return localized }

        return english.localizedString(forKey: key, value: "", table: nil)
    }
}

// MARK: - AppFailure

/// Git 错误框与内嵌错误共用的本地化展示模型：由核心层的结构化 ``CoreFailure`` 经 ``FailureLocalizer`` 渲染而成。
struct AppFailure: Identifiable {
    /// 底层纯结构化核心错误。
    let core: CoreFailure

    /// 每次错误的独立标识。
    var id: UUID { core.id }

    /// 用户可理解的错误类别。
    var kind: FailureKind { core.kind }

    /// 错误标题，是简短的名词短语。
    let title: String

    /// 说明：先写原因（标题已说清时没有这一句），再接用户可采取的恢复步骤。
    var message: String

    /// Git 输出或进程错误原文。
    let details: String

    /// 出错的仓库位置；服务器位置带主机前缀，打开前的校验失败也记录所选位置。
    var location: RepositoryLocation? { core.location }

    /// 打开失败时允许重新选择目录，刷新失败时允许重试读取。
    var isOpeningFailure: Bool { core.isOpeningFailure }

    /// 服务器失败的恢复入口仍打开服务器表单。
    var isRemoteFailure: Bool { core.isRemoteFailure }

    /// 类别与仓库位置两行说明，Git 错误框和内嵌错误使用同一格式。
    var context: String {
        FailureLocalizer.context(of: core)
    }

    /// 将核心层的结构化错误渲染为当前语言的界面错误。
    init(core: CoreFailure) {
        self.core = core
        title = FailureLocalizer.title(of: core)
        message = FailureLocalizer.message(of: core)
        details = FailureLocalizer.details(of: core)
    }

    /// 根据错误类别选择译文，外部工具的原始输出保持原样。
    ///
    /// - Parameters:
    ///   - error: 核心库或界面层抛出的错误。
    ///   - opening: 是否发生在打开仓库的校验阶段。
    ///   - location: 出错的仓库位置。
    ///   - writing: 是否为写操作；写操作失败使用写入的恢复说明，写入期间断线时提示先核对仓库，而不是直接重试。
    init(error: Error, opening: Bool, location: RepositoryLocation?, writing: Bool = false) {
        self.init(core: CoreFailure(error: error, opening: opening, location: location, writing: writing))
    }
}
