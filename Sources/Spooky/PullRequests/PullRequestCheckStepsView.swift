import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestCheckStepsView

/// GitHub Actions 作业在等待或运行期间的步骤进度与网页入口。
struct PullRequestCheckStepsView: View {
    /// 当前作业，提供等待状态与网页地址。
    let check: PullRequestCheck

    /// 最近一次读到的步骤；尚未读到时为 nil。
    let steps: [PullRequestCheckStep]?

    /// 首次读取步骤的失败。
    let failure: CoreFailure?

    /// 用户发起的重试。
    let retry: () -> Void

    /// 提示和步骤一起缩进，首次读取期间仍可打开网页。
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            notice

            if let failure {
                FailureDetailsView(failure: failure, retry: retry)
            } else if let steps {
                if steps.isEmpty {
                    let message = check.state == .pending
                        ? AppLocalization.text("pullRequests.checks.steps.pending")
                        : AppLocalization.text("pullRequests.checks.steps.empty")

                    Text(message)
                        .foregroundStyle(.secondary)
                } else {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(steps) { step in
                            PullRequestCheckStepRow(step: step)
                        }
                    }
                }
            } else {
                ChangesetDiffLoadingView(title: AppLocalization.text("pullRequests.checks.steps.loading"))
            }
        }
        .font(.system(size: 13))
        .padding(.horizontal, 12)
        .padding(.bottom, 8)
    }

    /// 窗口窄时把文字按钮移到下一行，说明仍可完整阅读。
    private var notice: some View {
        let message = Text(AppLocalization.text("pullRequests.checks.steps.liveNotice"))
            .foregroundStyle(.secondary)

        return ViewThatFits(in: .horizontal) {
            HStack(spacing: 8) {
                message.fixedSize()

                Spacer(minLength: 0)

                browserButton
            }

            VStack(alignment: .leading, spacing: 6) {
                message.fixedSize(horizontal: false, vertical: true)

                browserButton
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(8)
        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
    }

    /// 在浏览器里打开作业的实时日志。
    @ViewBuilder
    private var browserButton: some View {
        if let url = check.webURL {
            Button(AppLocalization.text("pullRequests.checks.openInBrowser")) { NSWorkspace.shared.open(url) }
                .controlSize(.small)
                .fixedSize()
        }
    }
}

// MARK: - PullRequestCheckStepRow

/// 一步的状态、名称和耗时，只有运行中的步骤需要每秒更新耗时。
private struct PullRequestCheckStepRow: View {
    /// 当前步骤及托管服务给出的时间戳。
    let step: PullRequestCheckStep

    /// 完整名称与状态可由辅助功能读取，名称过长时由悬停提示补全。
    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: step.state.symbol)
                .foregroundStyle(step.state.color)
                .accessibilityLabel(step.state.title)

            Text(step.name)
                .lineLimit(1)
                .help(step.name)

            Spacer(minLength: 8)

            if step.state != .pending, let start = step.startedAt {
                if let end = step.completedAt {
                    duration(from: start, to: end)
                } else if step.state == .running {
                    TimelineView(.periodic(from: .now, by: 1)) {
                        duration(from: start, to: $0.date)
                    }
                }
            }
        }
        .accessibilityElement(children: .combine)
    }

    /// 耗时以整秒显示，容许本机与服务端时钟的偏差。
    private func duration(from start: Date, to end: Date) -> some View {
        let seconds = max(0, end.timeIntervalSince(start)).rounded(.down)

        return Text(Duration.seconds(seconds).formatted(.units(allowed: [.minutes, .seconds], width: .abbreviated)))
            .monospacedDigit()
            .foregroundStyle(.secondary)
            .fixedSize()
    }
}
