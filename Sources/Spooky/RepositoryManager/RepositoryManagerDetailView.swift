import Foundation
import SpookyMacAdapters
import SwiftUI

// MARK: - RepositoryManagerDetailView

/// 仓库管理的详情区：按侧边栏的选择显示拖放页、仓库详情或多选页；打开仓库期间底部显示进度。
struct RepositoryManagerDetailView: View {
    /// 所在窗口的仓库管理。
    let manager: RepositoryManagerController

    /// 顶部按需展示未落盘提示条，主体内容占满详情区，打开进度叠在底部。
    var body: some View {
        VStack(spacing: 0) {
            PendingPersistenceBanner(engine: manager.session.engine)

            content
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .frame(minWidth: 400, maxWidth: .infinity, minHeight: 300, maxHeight: .infinity)
        .onChange(of: unfinishedCloneID) { oldValue, newValue in
            // 正常路径会由 cloneDidFinish(at:) 提前把 detailState 置为 .loading，此处仅作防御性兜底
            if oldValue != nil, newValue == nil, manager.detailState == nil {
                manager.reloadDetail()
            }
        }
        .overlay(alignment: .bottom) {
            if manager.session.isOpening {
                ProgressView(AppLocalization.text("loading.open"))
                    .controlSize(.small)
                    .padding(12)
            }
        }
    }

    /// 当前选中书签对应未完成克隆的标识；用于在视图未卸载的外层捕捉克隆完成切回详情的时机。
    private var unfinishedCloneID: UUID? {
        guard
            case .repository(let bookmark) = manager.content,
            let location = bookmark.location
        else {
            return nil
        }

        return manager.coordinator?.clones.unfinished(at: location)?.id
    }

    /// 选择对应的页面。
    @ViewBuilder
    private var content: some View {
        switch manager.content {
        case .dropZone:
            BookmarkDropZoneView(manager: manager)

        case .repository(let bookmark):

            // 还没有克隆完的仓库显示克隆进度；完成后由应用协调器刷新详情并挂载
            if
                let location = bookmark.location,
                let clones = manager.coordinator?.clones,
                let activity = clones.unfinished(at: location)
            {
                CloneProgressView(
                    activity: activity,
                    retry: { clones.restart(activity) }
                )
            } else {
                BookmarkRepositoryDetailView(manager: manager, bookmark: bookmark)
            }

        case .multiple(let count):
            EmptyStateView(
                title: AppLocalization.text("bookmarks.multiple.title", count),
                message: "",
                symbol: "square.stack"
            ) {
                EmptyStateButton(AppLocalization.text("bookmarks.multiple.delete")) {
                    manager.confirmDelete(manager.selection)
                }
                .accessibilityIdentifier("delete-bookmarks")
            }
        }
    }
}
