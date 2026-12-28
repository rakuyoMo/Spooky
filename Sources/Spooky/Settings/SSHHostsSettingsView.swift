import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - SSHHostsSettingsView

/// SSH Hosts 设置页：`~/.ssh/config` 里的主机别名与各自的服务器地址、用户名、端口和私钥路径，底部可以添加、删除与编辑。
///
/// 页面出现与 App 回到前台时重新读取文件；读写失败的原因写在说明下方。
struct SSHHostsSettingsView: View {
    /// 表格里的一行：别名与它在列表里的位置。
    private struct Row: Identifiable {
        /// 别名在列表里的位置。
        let id: Int

        /// 这一行的别名。
        let alias: SSHHostAlias
    }

    /// 等待确认的删除。
    private struct Deletion {
        /// 要删除的一行。
        let row: Row

        /// 点下删除时列表里的配置。
        let listed: SSHConfigFile
    }

    /// 别名改名时同步迁移跨平台存储的持久化端口；为 nil 时回退应用引擎端口。
    private let persistence: (any PersistencePort)?

    /// 别名改名时同步迁移的仓库书签；为 nil 时回退应用委托书签。
    private let bookmarks: RepositoryBookmarks?

    /// 配置文件的读写状态。
    @State
    private var model: SSHHostsModel

    /// 等待确认的删除。
    @State
    private var deleting: Deletion?

    /// 持久化进度锚点中待恢复的主机别名迁移列表。
    @State
    private var pendingMigrations: [PendingHostAliasMigrationSummary] = []

    /// 最近一次重试或取消主机别名迁移未能彻底收敛时的本地化错误说明。
    @State
    private var migrationError: String? = nil

    /// 表格、操作条、说明、待恢复迁移提示与读写失败的原因。
    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(spacing: 0) {
                table

                Divider()

                actions
            }
            .overlay(Rectangle().stroke(AppPalette.color("general_border_color")))

            if !pendingMigrations.isEmpty {
                pendingMigrationsBanner
            }

            Text(AppLocalization.text("sshHosts.help"))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            if let failure = model.failure {
                SettingsFailureView(title: Self.title(of: failure), details: Self.details(of: failure))
            } else if let migrationError {
                SettingsFailureView(
                    title: AppLocalization.text("sshHosts.error.write"),
                    details: migrationError
                )
            }
        }
        .padding(20)
        .frame(width: 900, height: 381)
        .alert(
            AppLocalization.text("sshHosts.delete.title"),
            isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }),
            presenting: deleting
        ) { deletion in
            Button(AppLocalization.text("sshHosts.delete.submit"), role: .destructive) { delete(deletion) }
            Button(AppLocalization.text("action.cancel"), role: .cancel) { deleting = nil }
        } message: { deletion in
            Text(AppLocalization.text("sshHosts.delete.message", deletion.row.alias.alias))
        }
        .onAppear {
            model.reload()
            refreshPendingMigrations()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            model.reload()
            refreshPendingMigrations()
        }
    }

    /// 创建 SSH Hosts 页。
    ///
    /// - Parameters:
    ///   - model: 配置文件的读写状态；测试传入读写临时文件的状态。
    ///   - persistence: 跨平台持久化端口；由设置窗口注入当前引擎端口。
    ///   - bookmarks: 仓库书签；由设置窗口注入当前引擎书签。
    init(
        model: SSHHostsModel = SSHHostsModel(),
        persistence: (any PersistencePort)? = nil,
        bookmarks: RepositoryBookmarks? = nil
    ) {
        _model = State(initialValue: model)
        self.persistence = persistence
        self.bookmarks = bookmarks
    }
}

// MARK: - Private

extension SSHHostsSettingsView {
    /// 列表里的各行。
    private var rows: [Row] {
        model.file.aliases.enumerated().map { Row(id: $0.offset, alias: $0.element) }
    }

    /// 选中的一行。
    private var selected: Row? {
        rows.first { $0.id == model.selection }
    }

    /// 文件读不出：列表不是文件现在的内容，不能在它上面增删改，也不能说没有别名。
    private var isUnreadable: Bool {
        if case .read = model.failure { true } else { false }
    }

    /// 别名、服务器地址、用户名、端口与私钥路径五列；双击一行，或选中后按回车，编辑它。
    private var table: some View {
        Table(rows, selection: $model.selection) {
            TableColumn(AppLocalization.text("sshHosts.column.alias")) { row in
                Text(row.alias.alias)
            }

            TableColumn(AppLocalization.text("sshHosts.column.hostName")) { row in
                Text(row.alias.hostName)
            }

            TableColumn(AppLocalization.text("sshHosts.column.user")) { row in
                Text(row.alias.user)
            }

            TableColumn(AppLocalization.text("sshHosts.column.port")) { row in
                Text(row.alias.port)
            }
            .width(60)

            TableColumn(AppLocalization.text("sshHosts.column.identityFile")) { row in
                Text(row.alias.identityFile)
                    .truncationMode(.middle)
                    .help(row.alias.identityFile)
            }
        }
        .alternatingRowBackgrounds(.disabled)
        .contextMenu(forSelectionType: Row.ID.self) { _ in
        } primaryAction: { ids in
            // 与 Edit… 的可用性一致：文件读不出时不编辑
            guard !isUnreadable, let row = rows.first(where: { ids.contains($0.id) }) else {
                return
            }

            edit(row)
        }
        .accessibilityIdentifier("ssh-hosts")
        .overlay {
            if rows.isEmpty, !isUnreadable {
                Text(AppLocalization.text("sshHosts.empty"))
                    .foregroundStyle(.secondary)
            }
        }
    }

    /// 底部 22 pt 的操作条：添加、删除与编辑；没有选中别名时后两项不可用，文件读不出时三项都不可用。
    private var actions: some View {
        HStack(spacing: 0) {
            Button {
                edit(nil)
            } label: {
                Image(systemName: "plus").frame(width: 24, height: 20)
            }
            .disabled(isUnreadable)
            .accessibilityLabel(AppLocalization.text("sshHosts.add"))

            Button {
                deleting = selected.map { Deletion(row: $0, listed: model.file) }
            } label: {
                Image(systemName: "minus").frame(width: 24, height: 20)
            }
            .disabled(selected == nil || isUnreadable)
            .accessibilityLabel(AppLocalization.text("sshHosts.delete.title"))

            Spacer(minLength: 0)

            Button(AppLocalization.text("sshHosts.edit")) { edit(selected) }
                .disabled(selected == nil || isUnreadable)
                .padding(.trailing, 8)
        }
        .buttonStyle(.borderless)
        .frame(height: 22)
    }

    /// 待恢复的主机别名迁移提示区：展示排队、部分完成或冲突状态，并提供显式重试与取消入口。
    private var pendingMigrationsBanner: some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(pendingMigrations) { migration in
                HStack(alignment: .center, spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)

                    Text(Self.migrationStatusText(for: migration))
                        .font(.system(size: 11))
                        .fixedSize(horizontal: false, vertical: true)

                    Spacer(minLength: 0)

                    if Self.showsRetryAction(for: migration) {
                        Button(AppLocalization.text("action.retry")) {
                            retryMigration(migration)
                        }
                        .controlSize(.small)
                    }

                    Button(AppLocalization.text("action.cancel")) {
                        cancelMigration(migration)
                    }
                    .controlSize(.small)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Color.orange.opacity(0.08))
                .overlay(RoundedRectangle(cornerRadius: 5).stroke(Color.orange.opacity(0.35)))
                .clipShape(RoundedRectangle(cornerRadius: 5))
            }
        }
    }

    /// 处于取消清理中的记录不再展示无效的重试迁移按钮，仅保留取消按钮用于重试清理目标副本。
    static func showsRetryAction(for summary: PendingHostAliasMigrationSummary) -> Bool {
        !summary.isCancelling
    }

    /// 按待恢复迁移记录的状态生成本地化说明文本。
    static func migrationStatusText(for summary: PendingHostAliasMigrationSummary) -> String {
        let hasPartialProgress = summary.bookmarksCompleted
            || summary.dictionariesCompleted
            || summary.credentialsCompleted

        let key =
            if summary.isCancelling {
                "sshHosts.migration.cancelIncomplete"
            } else if summary.hasConflict {
                hasPartialProgress
                    ? "sshHosts.migration.conflictAfterPartial"
                    : "sshHosts.migration.conflict"
            } else if summary.partiallyCompleted {
                "sshHosts.migration.partial"
            } else {
                "sshHosts.migration.queued"
            }

        return AppLocalization.text(key, summary.oldAlias, summary.newAlias)
    }

    /// 失败说明的标题。
    private static func title(of failure: SSHHostsModel.Failure) -> String {
        switch failure {
        case .read: AppLocalization.text("sshHosts.error.read")
        case .write: AppLocalization.text("sshHosts.error.write")
        case .changed: AppLocalization.text("sshHosts.error.changed")
        }
    }

    /// 失败说明的正文：系统给出的原因，或文件被改过时的处理办法。
    private static func details(of failure: SSHHostsModel.Failure) -> String {
        switch failure {
        case .read(let reason), .write(let reason): reason
        case .changed: AppLocalization.text("sshHosts.error.changed.help")
        }
    }

    /// 在设置窗口上打开对话框：给了一行时编辑它，没有时添加别名。
    ///
    /// 对话框开着时列表可能重新读取，保存按打开时的配置核对。
    private func edit(_ row: Row?) {
        let listed = model.file

        SSHHostEditor.present(row?.alias, at: row?.id, in: listed, on: NSApp.keyWindow) { alias in
            save(alias, replacing: row, from: listed)
        }
    }

    /// 写入对话框里填的别名：编辑的原位更新，添加的写进文件后选中它。
    ///
    /// 编辑时改了别名的，先持久化迁移进度锚点，再改写 `~/.ssh/config`，落盘后推进关联书签、偏好与凭据迁移。
    private func save(_ alias: SSHHostAlias, replacing row: Row?, from listed: SSHConfigFile) {
        guard let row else {
            var added: Int? = nil

            if model.save(from: listed, { added = $0.add(alias) }) {
                model.selection = added
            }

            return
        }

        let controller = NSApp.delegate as? SpookyApplicationController
        let resolvedPersistence = persistence ?? controller?.engine.persistence
        let resolvedBookmarks = bookmarks ?? controller?.bookmarks

        guard alias.alias != row.alias.alias, let resolvedBookmarks else {
            _ = model.save(from: listed, { $0.replace(at: row.id, with: alias) })
            return
        }

        Self.saveRenamedAlias(
            RenameRequest(
                alias: alias,
                rowIndex: row.id,
                previousAlias: row.alias.alias,
                listed: listed
            ),
            model: model,
            bookmarks: resolvedBookmarks,
            persistence: resolvedPersistence
        )

        controller?.engine.refreshPendingPersistenceState()
        refreshPendingMigrations()
    }

    /// 重试指定的持久化主机别名迁移记录并同步待写状态与视图列表。
    private func retryMigration(_ summary: PendingHostAliasMigrationSummary) {
        let controller = NSApp.delegate as? SpookyApplicationController
        let resolvedPersistence = persistence ?? controller?.engine.persistence

        guard let resolvedBookmarks = bookmarks ?? controller?.bookmarks else {
            return
        }

        let outcome = HostAliasRecords.retry(
            summary,
            bookmarks: resolvedBookmarks,
            persistence: resolvedPersistence
        )

        if outcome == .persisted || outcome == .unchanged || outcome == .notFound {
            migrationError = nil
        }

        controller?.engine.refreshPendingPersistenceState()
        model.reload()
        refreshPendingMigrations()
    }

    /// 取消指定的持久化主机别名迁移记录并同步待写状态、错误反馈与视图列表。
    private func cancelMigration(_ summary: PendingHostAliasMigrationSummary) {
        let controller = NSApp.delegate as? SpookyApplicationController
        let resolvedPersistence = persistence ?? controller?.engine.persistence

        guard let resolvedBookmarks = bookmarks ?? controller?.bookmarks else {
            return
        }

        let outcome = HostAliasRecords.cancel(
            summary.id,
            bookmarks: resolvedBookmarks,
            persistence: resolvedPersistence
        )

        migrationError =
            if outcome == .cleanupIncomplete {
                AppLocalization.text(
                    "sshHosts.migration.cancelIncomplete",
                    summary.oldAlias,
                    summary.newAlias
                )
            } else {
                nil
            }

        controller?.engine.refreshPendingPersistenceState()
        model.reload()
        refreshPendingMigrations()
    }

    /// 从持久化进度锚点刷新待恢复的主机别名迁移列表。
    private func refreshPendingMigrations() {
        let controller = NSApp.delegate as? SpookyApplicationController
        let resolvedPersistence = persistence ?? controller?.engine.persistence

        guard let resolvedPersistence else {
            pendingMigrations = []
            return
        }

        pendingMigrations = HostAliasRecords.pendingMigrations(persistence: resolvedPersistence)
    }

    /// 确认后删除别名，其它主机与注释留在文件里。
    private func delete(_ deletion: Deletion) {
        deleting = nil

        if model.save(from: deletion.listed, { $0.remove(at: deletion.row.id) }) {
            model.selection = nil
        }
    }
}

// MARK: - Alias Rename Coordination

extension SSHHostsSettingsView {
    /// 主机别名改名请求：封装编辑后的别名、原行位、原别名与打开编辑器时的配置快照。
    struct RenameRequest {
        /// 编辑后的目标别名记录。
        let alias: SSHHostAlias

        /// 原别名在配置列表中的位置。
        let rowIndex: Int

        /// 修改前的原主机别名。
        let previousAlias: String

        /// 打开编辑器时冻结的配置文件快照。
        let listed: SSHConfigFile
    }

    /// 主机别名改名保存编排：先落盘迁移进度锚点，再改写 `~/.ssh/config` 并推进关联记录迁移；
    /// 锚点预置失败时不改写配置文件，并在 `model.failure` 记录明确写入失败提示。
    static func saveRenamedAlias(
        _ request: RenameRequest,
        model: SSHHostsModel,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)?,
        defaults: UserDefaults = .standard,
        keychain: any SecretStorePort = SecurityKeychain.shared
    ) {
        let baseline = HostAliasSSHConfigBaseline(
            configPath: model.fileURL.path,
            hostName: request.alias.hostName,
            user: request.alias.user,
            port: request.alias.port,
            identityFile: request.alias.identityFile
        )

        // 先落盘不含凭据的迁移进度锚点，确保 “SSH 配置已写、书签尚未落盘” 窗口可跨重启恢复。
        let beginResult = HostAliasRecords.beginWithSSHConfig(
            request.previousAlias,
            to: request.alias.alias,
            sshBaseline: baseline,
            bookmarks: bookmarks,
            persistence: persistence,
            defaults: defaults,
            keychain: keychain
        )

        switch beginResult {
        case .started(let migrationID):
            guard model.save(from: request.listed, { $0.replace(at: request.rowIndex, with: request.alias) }) else {
                HostAliasRecords.abortUnstarted(
                    migrationID,
                    persistence: persistence,
                    defaults: defaults
                )
                return
            }

            _ = HostAliasRecords.continueAfterSSHConfigPersisted(
                migrationID,
                from: request.previousAlias,
                to: request.alias.alias,
                bookmarks: bookmarks,
                persistence: persistence,
                defaults: defaults,
                keychain: keychain
            )

        case .earlyOutcome(.unchanged):
            _ = model.save(from: request.listed, { $0.replace(at: request.rowIndex, with: request.alias) })

        case .earlyOutcome(let outcome):
            // 锚点写入失败或冲突时绝不静默丢弃编辑，向用户明确反馈写入失败原因。
            model.recordWriteFailure(beginFailureDetails(for: outcome))
        }
    }

    /// 按锚点预置失败的结果生成面向用户的写入失败说明文案。
    static func beginFailureDetails(for outcome: HostAliasMigrationOutcome) -> String {
        switch outcome {
        case .conflict:
            AppLocalization.text("storage.error.conflict.help")

        case .queuedPending, .partiallyCompleted, .persisted, .unchanged, .notFound:
            AppLocalization.text("storage.error.writeFailed.help")
        }
    }
}
