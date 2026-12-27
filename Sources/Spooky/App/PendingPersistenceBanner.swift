import Foundation
import Observation
import SpookyDomain
import SpookyServices
import SwiftUI

// MARK: - PendingPersistenceState

/// 跨窗口共享的持久化待保存状态，驱动界面提示条与退出前保护逻辑。
@MainActor
@Observable
final class PendingPersistenceState {
    /// 当前是否仍有尚未落盘到磁盘的挂起持久化写操作。
    var hasPendingWrites = false

    /// 最近一次手动或自动重试冲刷是否遇到了并发冲突并已重新加载磁盘最新数据。
    var lastConflictNotice = false

    /// 偏好重置 / 清空失败恢复确认弹窗是否正处于等待用户决策期间；激活时阻断后台自动冲刷。
    var isPreferencesResetPromptActive = false
}

// MARK: - SpookyEngine + PendingPersistence

extension SpookyEngine {
    /// 当前是否存在尚未保存到磁盘的挂起持久化写操作。
    var hasPendingPersistenceWrites: Bool {
        pendingPersistence.hasPendingWrites
    }

    /// 最近一次重试冲刷是否因并发冲突而重新加载了磁盘最新数据。
    var lastPersistenceConflictNotice: Bool {
        pendingPersistence.lastConflictNotice
    }

    /// 偏好重置 / 清空失败恢复弹窗当前是否正等待用户决策。
    var isPreferencesResetPromptActive: Bool {
        pendingPersistence.isPreferencesResetPromptActive
    }

    /// 同步底层文件持久化存储的挂起待写状态到可观察属性；仅值实际变化时写入，避免无效 `@Observable` 广播重绘。
    func refreshPendingPersistenceState() {
        let hasPending = (persistence as? FilePersistenceStore)?.hasPendingWrites ?? false

        if pendingPersistence.hasPendingWrites != hasPending {
            pendingPersistence.hasPendingWrites = hasPending
        }

        if hasPending, pendingPersistence.lastConflictNotice {
            pendingPersistence.lastConflictNotice = false
        }
    }

    /// 关闭冲突重载后的提示横幅状态。
    func dismissPersistenceConflictNotice() {
        if pendingPersistence.lastConflictNotice {
            pendingPersistence.lastConflictNotice = false
        }
    }

    /// 若当前存在挂起未落盘写操作且未处于重置 / 清空确认弹窗期间，主动尝试冲刷一次。
    func flushPendingPersistenceIfNeeded() {
        guard !pendingPersistence.isPreferencesResetPromptActive else {
            return
        }

        refreshPendingPersistenceState()

        guard pendingPersistence.hasPendingWrites else {
            return
        }

        _ = retryPendingPersistenceWrites()
    }

    /// 取消失败的重置或清空后，核对恢复出的挂起队列是否已与并发磁盘变更冲突；
    /// 若检出冲突则主动重载受影响存储并点亮冲突提示，避免界面停留在无提示的陈旧数据上。
    func reconcilePendingPersistenceConflictsAfterCancel() {
        refreshPendingPersistenceState()

        guard let fileStore = persistence as? FilePersistenceStore else {
            return
        }

        let hasConflict = fileStore.hasPendingConflict(forKey: RepositoryBookmarks.key)
            || fileStore.hasPendingConflict(forKey: UserProfiles.key)
            || fileStore.hasPendingConflict(forKey: CustomToolbarButtonStore.key)
            || fileStore.hasPendingConflict(forKey: PullRequestAssociations.key)

        guard hasConflict else {
            return
        }

        reloadConflictedStores(using: fileStore)
        pendingPersistence.hasPendingWrites = fileStore.hasPendingWrites
        pendingPersistence.lastConflictNotice = true
    }

    /// 主动重试将挂起未落盘的持久化变更冲刷到磁盘；若遇并发冲突，同步刷新最新磁盘数据并提示用户。
    ///
    /// - Returns: 本次冲刷的结构化结果。
    @discardableResult
    func retryPendingPersistenceWrites() -> PersistenceFlushOutcome {
        guard let fileStore = persistence as? FilePersistenceStore else {
            pendingPersistence.hasPendingWrites = false
            pendingPersistence.lastConflictNotice = false
            return .succeeded
        }

        let outcome = fileStore.flushPendingWritesOutcome()

        switch outcome {
        case .succeeded:
            syncNonConflictedStoresAfterFlush(using: fileStore)
            pendingPersistence.lastConflictNotice = false
            refreshPendingPersistenceState()

        case .transientFailure:
            syncNonConflictedStoresAfterFlush(using: fileStore)
            refreshPendingPersistenceState()

        case .conflicted:
            reloadConflictedStores(using: fileStore)
            syncNonConflictedStoresAfterFlush(using: fileStore)
            pendingPersistence.hasPendingWrites = fileStore.hasPendingWrites
            pendingPersistence.lastConflictNotice = true
        }

        return outcome
    }

    /// 冲刷完成后同步所有未处于挂起冲突状态的业务存储快照，确保跨实例合并结果立即反映在界面上且不误清未解冲突。
    private func syncNonConflictedStoresAfterFlush(using fileStore: FilePersistenceStore) {
        if !fileStore.hasPendingConflict(forKey: RepositoryBookmarks.key) {
            bookmarks.reload()
        }

        if !fileStore.hasPendingConflict(forKey: UserProfiles.key) {
            userProfiles.reload()
        }

        if !fileStore.hasPendingConflict(forKey: CustomToolbarButtonStore.key) {
            toolbarButtons.reload()
        }

        if !fileStore.hasPendingConflict(forKey: PullRequestAssociations.key) {
            credentials.reload()
        }

        appSettings.reload()
        themes.reload()
        accounts.reload()
        core.worktrees.reload()
        onDidSyncAfterPersistenceFlush?()
    }

    /// 将处于结构化重放冲突状态的业务存储同步刷新为最新磁盘数据，消费已上报冲突以便用户核对后继续操作。
    private func reloadConflictedStores(using fileStore: FilePersistenceStore) {
        if fileStore.hasPendingConflict(forKey: RepositoryBookmarks.key) {
            bookmarks.reload()
        }

        if fileStore.hasPendingConflict(forKey: UserProfiles.key) {
            userProfiles.reload()
        }

        if fileStore.hasPendingConflict(forKey: CustomToolbarButtonStore.key) {
            toolbarButtons.reload()
        }

        if fileStore.hasPendingConflict(forKey: PullRequestAssociations.key) {
            fileStore.clearPending(forKey: PullRequestAssociations.key)
            credentials.reload()
        }
    }
}

// MARK: - PendingPersistenceBanner

/// 轻量待保存状态横幅：存在未落盘更改时提供 “重试” 入口，冲突重载后提供明确说明与关闭按钮。
struct PendingPersistenceBanner: View {
    /// 应用级共享引擎，提供可观察待保存状态与重试入口。
    let engine: SpookyEngine

    /// 按挂起状态或冲突重载状态显示对应提示条；重置 / 清空确认弹窗激活或状态正常时不占布局空间。
    var body: some View {
        if !engine.isPreferencesResetPromptActive {
            if engine.hasPendingPersistenceWrites {
                bannerRow(
                    message: AppLocalization.text("storage.pending.message"),
                    buttonTitle: AppLocalization.text("action.retry")
                ) {
                    guard !engine.isPreferencesResetPromptActive else {
                        return
                    }

                    _ = engine.retryPendingPersistenceWrites()
                }
            } else if engine.lastPersistenceConflictNotice {
                bannerRow(
                    message: AppLocalization.text("storage.pending.conflictReloaded"),
                    buttonTitle: AppLocalization.text("action.close")
                ) {
                    engine.dismissPersistenceConflictNotice()
                }
            }
        }
    }

    /// 单行警告提示条：左侧折行说明，右侧紧凑操作按钮。
    private func bannerRow(
        message: String,
        buttonTitle: String,
        action: @escaping () -> Void
    ) -> some View {
        HStack(spacing: 8) {
            Text(message)
                .font(.system(size: 12))
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)

            Button(buttonTitle, action: action)
                .controlSize(.small)
                .fixedSize()
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(AppPalette.color("general_warning_bg_color"))
    }
}
