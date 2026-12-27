import AppKit
import SpookyDomain
import SpookyServices
import SwiftUI

// MARK: - PreferencesResetFailureKind

/// 偏好重置或清空失败时的可恢复对话框状态分类。
enum PreferencesResetFailureKind: Equatable, Sendable {
    /// 尚未改动任何磁盘文件，因目录锁占用或文件删除 I/O 阻塞暂时失败，可沿原时间线基准重试。
    case transientFailure

    /// 已有部分磁盘文件被删除，但受阻文件与偏好域尚未清理，可重试继续清理剩余项或取消保留现状。
    case partiallyCompleted

    /// 尚未改动任何磁盘文件，等待清理期间其他实例写入了并发新数据导致基准冲突，须显式重新发起或取消保留新数据。
    case conflicted

    /// 已有部分磁盘文件被删除，且等待清理期间其他实例写入了并发新数据导致剩余项基准冲突。
    case partiallyCompletedConflicted
}

// MARK: - Developer

extension SpookyApplicationController {
    /// Developer 菜单：偏好的打印、重置与清空，崩溃测试，自动归档，新功能卡片，以及自动刷新的开关。
    ///
    /// 菜单总在主菜单里，是否显示绑定到 General 页的 Show Developer menu，勾选变化时立即出现或消失。
    func configureDeveloperMenu(in menu: NSMenu) {
        let developer = addMenu("menu.developer", to: menu)

        // 没有勾选时偏好里没有这个键，取反后为隐藏
        menu.items.last?.bind(
            .hidden,
            to: NSUserDefaultsController.shared,
            withKeyPath: "values." + DeveloperPreferences.showsMenuKey,
            options: [.valueTransformerName: NSValueTransformerName.negateBooleanTransformerName]
        )

        let defaults = addMenu("developer.userDefaults", to: developer)
        addItem("developer.logUserDefaults", action: #selector(logUserDefaults), target: self, to: defaults)
        addItem("developer.resetUserDefaults", action: #selector(resetUserDefaults), target: self, to: defaults)
        addItem("developer.clearUserDefaults", action: #selector(clearUserDefaults), target: self, to: defaults)

        let crash = addMenu("developer.testCrashReporting", to: developer)
        addItem("developer.crashWithException", action: #selector(crashWithException), target: self, to: crash)
        addItem("developer.crashWithBadAccess", action: #selector(crashWithBadAccess), target: self, to: crash)

        // Run Auto-Archive 经响应链交给前台的仓库窗口
        let archive = addMenu("developer.autoArchive", to: developer)
        addItem("developer.runAutoArchive", action: #selector(RepositoryWindowController.runAutoArchive), to: archive)
        addItem(
            "developer.resetAutoArchiveDates",
            action: #selector(resetAutoArchiveDates),
            target: self,
            to: archive
        )

        addItem("developer.showWhatsNewCard", action: #selector(showWhatsNewCard), target: self, to: developer)

        developer.addItem(.separator())
        addItem("developer.autoReload", action: #selector(toggleAutoReload), target: self, to: developer)
    }

    /// Developer › User Defaults › Log User Defaults：把偏好域里的全部键值按键名排列，每项一行写到标准输出。
    @objc
    func logUserDefaults() {
        let values = UserDefaults.standard.persistentDomain(forName: UserDefaults.appDomain) ?? [:]

        let lines = values
            .sorted { $0.key < $1.key }
            .map { "\($0.key) = \($0.value)\n" }

        FileHandle.standardOutput.write(Data(lines.joined().utf8))
    }

    /// Developer › User Defaults › Reset User Defaults：先询问，确认后删掉偏好域与跨平台配置里的设置，保留书签、身份档案与托管账号。
    @objc
    func resetUserDefaults() {
        beginResetUserDefaults(
            confirm: {
                await Self.confirmResetUserDefaults(in: NSApp.keyWindow ?? NSApp.mainWindow)
            },
            shouldRetry: { failureKind in
                await Self.confirmRetryPreferencesReset(
                    keepingData: true,
                    failureKind: failureKind,
                    in: NSApp.keyWindow ?? NSApp.mainWindow
                )
            }
        )
    }

    /// Developer › User Defaults › Clear User Defaults：不询问，直接删掉整个偏好域与跨平台存储；底层失败时弹出可恢复重试或冲突确认提示。
    @objc
    func clearUserDefaults() {
        beginClearUserDefaults { failureKind in
            await Self.confirmRetryPreferencesReset(
                keepingData: false,
                failureKind: failureKind,
                in: NSApp.keyWindow ?? NSApp.mainWindow
            )
        }
    }

    /// 启动带首轮确认框的 Reset User Defaults 流程：在弹出首个确认框之前即同步置位重入守卫，
    /// 取消或完成后统一释放守卫。
    @discardableResult
    func beginResetUserDefaults(
        in domain: String = UserDefaults.appDomain,
        of defaults: UserDefaults = .standard,
        confirm: @escaping @MainActor () async -> Bool,
        shouldRetry: @escaping @MainActor (PreferencesResetFailureKind) async -> Bool
    ) -> Task<Bool, Never>? {
        guard !isPreferencesResetInProgress, !engine.isPreferencesResetPromptActive else {
            (NSApp?.keyWindow ?? NSApp?.mainWindow)?.makeKeyAndOrderFront(nil)
            return nil
        }

        isPreferencesResetInProgress = true

        return Task { @MainActor in
            defer {
                isPreferencesResetInProgress = false
            }

            guard await confirm() else {
                return false
            }

            return await executePreferencesReset(
                keepingData: true,
                in: domain,
                of: defaults,
                shouldRetry: shouldRetry
            )
        }
    }

    /// 启动 Clear User Defaults 流程：在调度异步任务前即同步置位重入守卫，避免快速连点穿透。
    @discardableResult
    func beginClearUserDefaults(
        in domain: String = UserDefaults.appDomain,
        of defaults: UserDefaults = .standard,
        shouldRetry: @escaping @MainActor (PreferencesResetFailureKind) async -> Bool
    ) -> Task<Bool, Never>? {
        guard !isPreferencesResetInProgress, !engine.isPreferencesResetPromptActive else {
            (NSApp?.keyWindow ?? NSApp?.mainWindow)?.makeKeyAndOrderFront(nil)
            return nil
        }

        isPreferencesResetInProgress = true

        return Task { @MainActor in
            defer {
                isPreferencesResetInProgress = false
            }

            return await executePreferencesReset(
                keepingData: false,
                in: domain,
                of: defaults,
                shouldRetry: shouldRetry
            )
        }
    }

    /// 执行偏好重置或清空的控制器工作流：底层清理失败时保持 `UserDefaults` 与持久化归档不动，提供区分暂时失败与并发冲突的可恢复闭环。
    ///
    /// - Parameters:
    ///   - keepingData: `true` 表示 Reset User Defaults，`false` 表示 Clear User Defaults。
    ///   - domain: 目标偏好域名。
    ///   - defaults: 目标偏好实例。
    ///   - shouldRetry: 失败时按失败类型询问用户是否重试或重新发起的异步回调。
    /// - Returns: 最终是否成功完成了重置或清空。
    @discardableResult
    func performPreferencesReset(
        keepingData: Bool,
        in domain: String = UserDefaults.appDomain,
        of defaults: UserDefaults = .standard,
        shouldRetry: (PreferencesResetFailureKind) async -> Bool
    ) async -> Bool {
        guard !isPreferencesResetInProgress, !engine.isPreferencesResetPromptActive else {
            return false
        }

        isPreferencesResetInProgress = true
        defer {
            isPreferencesResetInProgress = false
        }

        return await executePreferencesReset(
            keepingData: keepingData,
            in: domain,
            of: defaults,
            shouldRetry: shouldRetry
        )
    }

    /// 在调用方已持有 `isPreferencesResetInProgress` 守卫的前提下执行偏好重置或清空与可恢复重试闭环。
    private func executePreferencesReset(
        keepingData: Bool,
        in domain: String,
        of defaults: UserDefaults,
        shouldRetry: (PreferencesResetFailureKind) async -> Bool
    ) async -> Bool {
        let initial = DeveloperPreferences.removeValuesOutcome(
            in: domain,
            of: defaults,
            keepingData: keepingData,
            persistence: engine.persistence
        )

        if initial == .succeeded {
            reloadAfterPreferencesReset(keepingData: keepingData)
            return true
        }

        // 等待用户决策期间阻断切回前台、关窗与横幅触发后台自动冲刷，确保清理重试或取消完全由确认框控制。
        engine.pendingPersistence.isPreferencesResetPromptActive = true
        defer {
            engine.pendingPersistence.isPreferencesResetPromptActive = false
        }

        var failureKind = resetFailureKind(keepingData: keepingData, executionOutcome: initial)

        while await shouldRetry(failureKind) {
            switch failureKind {
            case .transientFailure, .partiallyCompleted:
                let retryOutcome = DeveloperPreferences.retryPendingRemoveValues(
                    in: domain,
                    of: defaults,
                    keepingData: keepingData,
                    persistence: engine.persistence
                )

                guard let nextKind = failureKindAfterRetry(retryOutcome) else {
                    reloadAfterPreferencesReset(keepingData: keepingData)
                    return true
                }

                failureKind = nextKind

            case .conflicted, .partiallyCompletedConflicted:
                // 冲突态下用户显式确认重新发起：先放弃旧基准，再以当前最新磁盘状态重新执行重置或清空。
                DeveloperPreferences.cancelPendingRemoveValues(persistence: engine.persistence)

                let restarted = DeveloperPreferences.removeValuesOutcome(
                    in: domain,
                    of: defaults,
                    keepingData: keepingData,
                    persistence: engine.persistence
                )

                if restarted == .succeeded {
                    reloadAfterPreferencesReset(keepingData: keepingData)
                    return true
                }

                failureKind = resetFailureKind(keepingData: keepingData, executionOutcome: restarted)
            }
        }

        DeveloperPreferences.cancelPendingRemoveValues(persistence: engine.persistence)
        reloadAfterCancelledPreferencesReset()
        return false
    }

    /// Developer › Test Crash Reporting › Crash With Fake Exception：抛出没有人接住的 Objective-C 异常。
    @objc
    func crashWithException() {
        // 菜单动作里抛出的异常会被 NSApplication 接住、App 继续运行；放进主队列的下一个块里抛出，App 才会终止
        DispatchQueue.main.async {
            NSException(name: .genericException, reason: "Crash With Fake Exception", userInfo: nil).raise()
        }
    }

    /// Developer › Test Crash Reporting › Crash With Bad Access：写入无效的内存地址。
    @objc
    func crashWithBadAccess() {
        UnsafeMutablePointer<Int>(bitPattern: 0x10)?.pointee = 0
    }

    /// Developer › Auto-Archive Branches › Reset Auto-Archive Dates：清掉各仓库上次检查自动归档的时刻，下次读完引用时重新检查。
    @objc
    func resetAutoArchiveDates() {
        engine.persistence.removeObject(forKey: BranchArchiving.lastCheckKey)
    }

    /// Developer › Show What's New Card：在仓库窗口的侧边栏重新显示新功能卡片。
    @objc
    func showWhatsNewCard() {
        WhatsNewState.shared.showCardAgain()
    }

    /// Developer › Auto-Reload Repository：打开或关掉文件监听与轮询触发的刷新。
    @objc
    func toggleAutoReload() {
        engine.appSettings.autoReloadsRepository.toggle()
    }
}

// MARK: - Helpers

extension SpookyApplicationController {
    /// Reset User Defaults 的确认：骨架的确认版，Reset 是主按钮；有窗口时挂成 sheet，否则是应用级的模态对话框。
    ///
    /// - Parameter window: 挂 sheet 的窗口。
    /// - Returns: 用户选了 Reset。
    static func confirmResetUserDefaults(in window: NSWindow?) async -> Bool {
        await withCheckedContinuation { continuation in
            var answered = false

            let answer = { (confirmed: Bool) in
                guard !answered else { return }

                answered = true
                continuation.resume(returning: confirmed)
            }

            DialogWindow.present(on: window) { close in
                ConfirmationDialog(
                    title: AppLocalization.text("developer.resetUserDefaults.title"),
                    message: AppLocalization.text("developer.resetUserDefaults.message"),
                    submitTitle: AppLocalization.text("developer.resetUserDefaults.confirm"),
                    close: close,
                    cancel: { _ in answer(false) }
                ) { _ in
                    answer(true)
                }
            }

            // 应用级的模态对话框关闭后才回到这里；用标题栏的关闭按钮关掉时没有选任何按钮，按取消处理
            if window == nil {
                answer(false)
            }
        }
    }

    /// 构造偏好重置或清空失败时的可恢复提示框内容：暂时性失败主按钮为 Retry，并发冲突主按钮为重新发起 Reset / Clear。
    ///
    /// - Parameters:
    ///   - keepingData: `true` 表示 Reset User Defaults，`false` 表示 Clear User Defaults。
    ///   - failureKind: 暂时性失败或并发基准冲突。
    ///   - close: 关闭对话框的回调。
    ///   - cancel: 用户选择 Cancel 时的回调。
    ///   - retry: 用户选择主按钮（重试或重新发起）时的回调。
    static func preferencesResetFailureDialog(
        keepingData: Bool,
        failureKind: PreferencesResetFailureKind = .transientFailure,
        close: @escaping () -> Void,
        cancel: @escaping (_ checked: Bool) -> Void,
        retry: @escaping (_ checked: Bool) -> Void
    ) -> ConfirmationDialog {
        let titleKey = keepingData
            ? "developer.resetUserDefaults.failed.title"
            : "developer.clearUserDefaults.failed.title"

        let messageKey: String
        let submitKey: String

        switch failureKind {
        case .transientFailure:
            messageKey = keepingData
                ? "developer.resetUserDefaults.failed.message"
                : "developer.clearUserDefaults.failed.message"
            submitKey = "action.retry"

        case .partiallyCompleted:
            messageKey = keepingData
                ? "developer.resetUserDefaults.partialFailed.message"
                : "developer.clearUserDefaults.partialFailed.message"
            submitKey = "action.retry"

        case .conflicted:
            messageKey = keepingData
                ? "developer.resetUserDefaults.conflict.message"
                : "developer.clearUserDefaults.conflict.message"
            submitKey = keepingData
                ? "developer.resetUserDefaults.confirm"
                : "action.clear"

        case .partiallyCompletedConflicted:
            messageKey = keepingData
                ? "developer.resetUserDefaults.partialConflict.message"
                : "developer.clearUserDefaults.partialConflict.message"
            submitKey = keepingData
                ? "developer.resetUserDefaults.confirm"
                : "action.clear"
        }

        return ConfirmationDialog(
            title: AppLocalization.text(titleKey),
            message: AppLocalization.text(messageKey),
            submitTitle: AppLocalization.text(submitKey),
            cancelTitle: AppLocalization.text("action.cancel"),
            close: close,
            cancel: cancel,
            submit: retry
        )
    }

    /// 呈现偏好重置或清空失败后的可恢复提示框；有窗口时挂成 sheet，否则为应用级模态对话框。
    ///
    /// - Parameters:
    ///   - keepingData: `true` 表示 Reset User Defaults，`false` 表示 Clear User Defaults。
    ///   - failureKind: 暂时性失败或并发基准冲突。
    ///   - window: 挂 sheet 的窗口。
    /// - Returns: 用户选择主按钮时返回 `true`，选择 Cancel 或关闭对话框时返回 `false`。
    static func confirmRetryPreferencesReset(
        keepingData: Bool,
        failureKind: PreferencesResetFailureKind = .transientFailure,
        in window: NSWindow?
    ) async -> Bool {
        await withCheckedContinuation { continuation in
            var answered = false

            let answer = { (shouldRetry: Bool) in
                guard !answered else { return }

                answered = true
                continuation.resume(returning: shouldRetry)
            }

            DialogWindow.present(on: window) { close in
                preferencesResetFailureDialog(
                    keepingData: keepingData,
                    failureKind: failureKind,
                    close: close,
                    cancel: { _ in answer(false) },
                    retry: { _ in answer(true) }
                )
            }

            if window == nil {
                answer(false)
            }
        }
    }

    /// 偏好重置或清空后，统一刷新引擎状态、书签、打开窗口中的工作树列表与 App 图标；
    /// 全量清空完成后尽力重试清理仍保留在磁盘的待清理钥匙串旧凭据墓碑。
    private func reloadAfterPreferencesReset(keepingData: Bool) {
        engine.reloadAfterPreferencesReset(keepingData: keepingData)

        if !keepingData {
            _ = try? engine.accounts.retryPendingCredentialRemovals()
        }

        let fileStore = engine.persistence as? FilePersistenceStore
        let bookmarkHasConflict = fileStore?.hasPendingConflict(forKey: RepositoryBookmarks.key) ?? false

        if bookmarks !== engine.bookmarks, !keepingData || !bookmarkHasConflict {
            bookmarks.reload()
        }

        for controller in windows {
            if let sidebar = controller.outerSplit?.splitViewItems.first?.viewController as? BookmarkSidebarController {
                sidebar.worktrees.reload()
                sidebar.reload()
            }
        }

        // 所选的图标组随之回到默认的一组，Dock、⌘Tab 与访达跟着恢复
        if NSApp != nil {
            appIconController.reload()
        }
    }

    /// 持久化待写队列完成冲刷后，同步独立书签实例与所有打开窗口侧边栏的工作树和书签视图，跳过仍处于冲突态的书签分桶。
    func syncWindowStoresAfterPersistenceFlush() {
        let fileStore = engine.persistence as? FilePersistenceStore
        let bookmarkHasConflict = fileStore?.hasPendingConflict(forKey: RepositoryBookmarks.key) ?? false

        if bookmarks !== engine.bookmarks, !bookmarkHasConflict {
            bookmarks.reload()
        }

        for controller in windows {
            if let sidebar = controller.outerSplit?.splitViewItems.first?.viewController as? BookmarkSidebarController {
                sidebar.worktrees.reload()
                sidebar.reload()
            }
        }
    }

    /// 结合首次执行结果与底层冲突 / 部分完成状态，判定应展示的可恢复对话框失败类型。
    private func resetFailureKind(
        keepingData: Bool,
        executionOutcome: ClearExecutionOutcome
    ) -> PreferencesResetFailureKind {
        let fileStore = engine.persistence as? FilePersistenceStore
        let conflicted = fileStore?.hasConflictedPendingClear(keepingData: keepingData) ?? false
        let partial = executionOutcome == .failedPartiallyCompleted
            || (fileStore?.hasPartiallyCompletedPendingClear(keepingData: keepingData) ?? false)

        if conflicted {
            return partial ? .partiallyCompletedConflicted : .conflicted
        }

        return partial ? .partiallyCompleted : .transientFailure
    }

    /// 将范围化重试结果映射为下一次提示框失败分类；成功时返回 `nil`。
    private func failureKindAfterRetry(_ outcome: ClearRetryOutcome) -> PreferencesResetFailureKind? {
        switch outcome {
        case .succeeded:
            nil

        case .transientFailure:
            .transientFailure

        case .partiallyCompletedFailure:
            .partiallyCompleted

        case .conflicted:
            .conflicted

        case .partiallyCompletedConflicted:
            .partiallyCompletedConflicted
        }
    }

    /// 放弃失败的重置或清空后，按磁盘实际现状重加载各模块，绝不触发 `activities.clearPersisted()`；
    /// 若取消恢复出的挂起队列检出并发冲突，主动同步受影响存储并点亮冲突提示，避免无冲突独立书签重复重载。
    private func reloadAfterCancelledPreferencesReset() {
        let fileStore = engine.persistence as? FilePersistenceStore
        let hadBookmarkConflict = fileStore?.hasPendingConflict(forKey: RepositoryBookmarks.key) ?? false

        reloadAfterPreferencesReset(keepingData: true)
        engine.reconcilePendingPersistenceConflictsAfterCancel()

        if bookmarks !== engine.bookmarks, hadBookmarkConflict {
            bookmarks.reload()
        }
    }
}
