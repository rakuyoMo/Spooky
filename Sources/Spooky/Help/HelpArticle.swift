import AppKit
import SpookyDomain

// MARK: - HelpArticle + Browser

extension HelpArticle {
    /// 这一节在官网上的地址。
    var url: URL? {
        URL(string: rawValue, relativeTo: HelpLinks.website)?.absoluteURL
    }

    /// 在默认浏览器里打开这一节。
    func open() {
        url.map { _ = NSWorkspace.shared.open($0) }
    }
}
