import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - NestedRepositoryDetailView

/// 嵌套仓库只读详情视图：头部是图标与名称，下方列出名称、路径、当前版本与分支；
/// 扫描失败时展示错误详情与重试入口，刷新后已不存在时展示缺失空状态，首次读取完成前在线时展示加载中。
struct NestedRepositoryDetailView: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 头部固定 52 pt，内容区可滚动；连着仓库且首次清单尚未读出时显示读取中。
    var body: some View {
        VStack(spacing: 0) {
            header

            Divider()

            content
        }
        .frame(minWidth: 480, minHeight: 300)
    }

    /// 计算详情页分支显示文案：有分支引用时展示简短分支名，无分支引用时按是否存在提交区分不可用与分离 HEAD。
    static func branchDisplayValue(for nestedRepository: NestedRepository) -> String {
        if let branchName = nestedRepository.branchName {
            return branchName
        }

        return nestedRepository.head == nil
            ? AppLocalization.text("submodule.notAvailable")
            : AppLocalization.text("branch.detachedShort")
    }
}

// MARK: - Layout

extension NestedRepositoryDetailView {
    /// 32 pt 图标与嵌套仓库名称。
    private var header: some View {
        HStack(spacing: 8) {
            Image(systemName: "rectangle.stack")
                .font(.system(size: 22))
                .frame(width: 32, height: 32)
                .accessibilityHidden(true)

            Text(
                session.nestedRepositories.selected?.name
                    ?? session.nestedRepositories.selectedPath
                    ?? ""
            )
            .font(.system(size: 13))
            .lineLimit(1)

            Spacer()
        }
        .padding(.horizontal, 20)
        .frame(height: 52)
    }

    /// 内容区按优先级呈现：已选中详情（含后续刷新失败卡片）、首次扫描失败及重试、刷新后缺失空状态、在线加载中。
    @ViewBuilder
    private var content: some View {
        if let nestedRepository = session.nestedRepositories.selected {
            settings(of: nestedRepository)
        } else if let failure = session.nestedRepositories.failure {
            failureState(failure)
        } else if session.nestedRepositories.isLoaded {
            missingState
        } else if session.isConnected {
            LoadingStateView()
        } else {
            Color.clear
        }
    }

    /// 嵌套仓库刷新后已不存在时展示缺失空状态。
    private var missingState: some View {
        EmptyStateView(
            title: AppLocalization.text("nestedRepository.missing"),
            message: AppLocalization.text(
                "nestedRepository.missing.message",
                session.nestedRepositories.selectedPath ?? ""
            ),
            symbol: "rectangle.stack"
        )
    }

    /// 扫描失败时展示结构化错误详情与手动重试按钮。
    private func failureState(_ failure: CoreFailure) -> some View {
        ScrollView {
            failureCard(failure)
        }
    }

    /// 扫描失败的结构化错误卡片，供整页失败态与旧快照下方同步复用。
    private func failureCard(_ failure: CoreFailure) -> some View {
        FailureDetailsView(failure: failure) {
            session.refreshNestedRepositories()
        }
        .padding(12)
    }

    /// General 组：名称、路径、当前版本与分支；本机路径带在 Finder 打开的按钮，服务器上的路径带主机前缀。
    /// 若后续扫描失败，保留既有快照表格并在下方附带结构化错误详情与重试入口。
    private func settings(of nestedRepository: NestedRepository) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                SettingTable {
                    RemoteSettingsGroup(title: AppLocalization.text("nestedRepository.page.general"))

                    RemoteSettingRow(
                        label: AppLocalization.text("nestedRepository.field.name"),
                        value: nestedRepository.name
                    )

                    RemoteSettingRow(
                        label: AppLocalization.text("nestedRepository.field.path"),
                        location: session.location(of: nestedRepository)
                    )

                    RemoteSettingRow(
                        label: AppLocalization.text("nestedRepository.field.revision"),
                        value: nestedRepository.head ?? AppLocalization.text("submodule.notAvailable"),
                        secondary: nestedRepository.head == nil
                    )

                    RemoteSettingRow(
                        label: AppLocalization.text("nestedRepository.field.branch"),
                        value: Self.branchDisplayValue(for: nestedRepository),
                        secondary: nestedRepository.branch == nil
                    )
                }
                .padding(.vertical, 12)
                .frame(maxWidth: .infinity, alignment: .leading)

                if let failure = session.nestedRepositories.failure {
                    failureCard(failure)
                }
            }
        }
    }
}
