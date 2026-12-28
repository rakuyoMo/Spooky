import AppKit
import SpookyDomain
import SwiftUI

// MARK: - PullRequestWebActions

/// Pull Request / Merge Request 网页链接校验、浏览器打开与链接复制工具。
enum PullRequestWebActions {
    /// 校验并返回请求的合法网页地址；仅接受包含非空主机名的 `http` / `https` 绝对地址。
    static func validURL(for request: PullRequest) -> URL? {
        guard
            let url = request.webURL,
            let scheme = url.scheme?.lowercased(),
            scheme == "http" || scheme == "https",
            let host = url.host(),
            !host.isEmpty
        else {
            return nil
        }

        return url
    }

    /// 将请求的合法网页地址交给浏览器打开；地址缺失或不合法时返回 `false`。
    @discardableResult
    static func openInBrowser(
        _ request: PullRequest,
        opener: (URL) -> Bool = { NSWorkspace.shared.open($0) }
    ) -> Bool {
        guard let url = validURL(for: request) else {
            return false
        }

        return opener(url)
    }

    /// 将请求的合法网页地址写入剪贴板；地址缺失或不合法时不改动剪贴板并返回 `false`。
    @discardableResult
    static func copyURL(_ request: PullRequest, to pasteboard: NSPasteboard = .general) -> Bool {
        guard let url = validURL(for: request) else {
            return false
        }

        pasteboard.clearContents()
        return pasteboard.setString(url.absoluteString, forType: .string)
    }
}

// MARK: - PullRequestHeaderLinkButtons

/// 请求详情顶栏的 “在浏览器中打开” 与 “复制链接” 图标按钮。
///
/// 复制反馈状态隔离在本视图内部，点击复制时只重绘图标按钮，不触发外层详情子树重绘。
struct PullRequestHeaderLinkButtons: View {
    /// 当前显示的请求。
    let request: PullRequest

    /// 复制按钮的短暂已复制提示状态。
    @State
    private var copied = false

    /// 重置已复制提示状态的延时任务。
    @State
    private var copyTask: Task<Void, Never>? = nil

    /// 仅在请求带有合法网页地址时渲染两枚紧凑图标按钮，切换请求或离场时重置提示状态。
    var body: some View {
        if PullRequestWebActions.validURL(for: request) != nil {
            let openTitle = AppLocalization.text("pullRequests.openInBrowser")
            let copyTitle = AppLocalization.text(copied ? "pullRequests.copied" : "pullRequests.copyURL")

            HStack(spacing: 6) {
                Button {
                    PullRequestWebActions.openInBrowser(request)
                } label: {
                    Image(systemName: "arrow.up.right.square")
                        .font(.system(size: 12))
                        .frame(width: 16, height: 16)
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.borderless)
                .help(openTitle)
                .accessibilityLabel(openTitle)
                .accessibilityIdentifier("pull-request-open-in-browser")

                Button {
                    copyURL()
                } label: {
                    Image(systemName: copied ? "checkmark" : "link")
                        .font(.system(size: 12))
                        .frame(width: 16, height: 16)
                        .foregroundStyle(copied ? Color.accentColor : Color.secondary)
                }
                .buttonStyle(.borderless)
                .help(copyTitle)
                .accessibilityLabel(copyTitle)
                .accessibilityIdentifier("pull-request-copy-url")
            }
            .fixedSize()
            .onChange(of: request.id) {
                resetCopiedState()
            }
            .onDisappear {
                resetCopiedState()
            }
        }
    }
}

// MARK: - Private

extension PullRequestHeaderLinkButtons {
    /// 复制当前请求的网页地址并展示短暂的已复制图标反馈。
    private func copyURL() {
        guard PullRequestWebActions.copyURL(request) else {
            return
        }

        copied = true
        copyTask?.cancel()
        copyTask = Task {
            try? await Task.sleep(for: .seconds(1.5))

            guard !Task.isCancelled else {
                return
            }

            copied = false
        }
    }

    /// 立即清除已复制反馈并取消尚未到期的重置任务。
    private func resetCopiedState() {
        copyTask?.cancel()
        copyTask = nil
        copied = false
    }
}
