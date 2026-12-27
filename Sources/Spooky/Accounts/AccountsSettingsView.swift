import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - AccountsSettingsView

/// 托管账号区：已登录账号的服务、实例地址与用户名，底部可以添加、移除与重新认证。
///
/// 令牌被托管服务拒绝过的账号在用户名旁标出，需要重新认证。
struct AccountsSettingsView: View {

    /// 托管账号管理与认证服务。
    let accountEngine: HostingAccountEngine

    /// 选中的账号。
    @State
    private var selection: HostingAccount.ID?

    /// 等待确认移除的账号。
    @State
    private var removing: HostingAccount?

    /// 移除账号时持久化或凭据操作失败的提示错误。
    @State
    private var failure: AppFailure?

    /// App 共用的账号存储。
    private var accounts: HostingAccounts {
        accountEngine.accounts
    }

    /// 区标题、账号表与说明。
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(AppLocalization.text("accounts.hosting"))
                .fontWeight(.semibold)

            VStack(spacing: 0) {
                table

                Divider()

                actions
            }
            .frame(height: 180)
            .overlay(Rectangle().stroke(AppPalette.color("general_border_color")))

            Text(AppLocalization.text("accounts.help"))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .alert(
            AppLocalization.text("accounts.remove.title"),
            isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
            presenting: removing
        ) { account in
            Button(AppLocalization.text("accounts.remove.submit"), role: .destructive) { remove(account) }
            Button(AppLocalization.text("action.cancel"), role: .cancel) { removing = nil }
        } message: { account in
            Text(AppLocalization.text("accounts.remove.message", account.username, account.instance.displayName))
        }
        .alert(
            failure?.title ?? "",
            isPresented: Binding(get: { failure != nil }, set: { if !$0 { failure = nil } }),
            presenting: failure
        ) { _ in
            Button(AppLocalization.text("action.ok")) { failure = nil }
        } message: { failure in
            Text(failure.message)
        }
    }
}

// MARK: - Private

extension AccountsSettingsView {
    /// 服务、实例与用户名三列。
    private var table: some View {
        Table(accounts.items, selection: $selection) {
            TableColumn(AppLocalization.text("accounts.service")) { account in
                Text(Self.serviceTitle(account.instance))
            }

            TableColumn(AppLocalization.text("accounts.instance")) { account in
                Text(account.instance.displayName)
                    .textSelection(.enabled)
            }

            TableColumn(AppLocalization.text("accounts.username")) { account in
                HStack(spacing: 4) {
                    Text(account.username)

                    if account.needsReauthentication {
                        Label(
                            AppLocalization.text("accounts.needsReauthentication"),
                            systemImage: "exclamationmark.triangle.fill"
                        )
                        .foregroundStyle(.orange)
                        .font(.system(size: 11))
                    }
                }
            }
        }
        .alternatingRowBackgrounds(.disabled)
        .overlay {
            if accounts.items.isEmpty {
                Text(AppLocalization.text("accounts.empty"))
                    .foregroundStyle(.secondary)
            }
        }
    }

    /// 底部 20 pt 的操作条：添加菜单、移除与重新认证；没有选中账号时后两项不可用。
    private var actions: some View {
        HStack(spacing: 0) {
            addAccountMenu

            Button {
                removing = selected
            } label: {
                Image(systemName: "minus").frame(width: 24, height: 20)
            }
            .disabled(selected == nil)
            .accessibilityLabel(AppLocalization.text("accounts.remove"))

            Spacer(minLength: 0)

            Button(AppLocalization.text("accounts.reauthenticate")) {
                selected.map {
                    AccountDialog.present(.reauthenticate($0), accountEngine: accountEngine, in: NSApp.keyWindow)
                }
            }
            .disabled(selected == nil)
            .padding(.trailing, 8)
        }
        .buttonStyle(.borderless)
        .frame(height: 22)
    }

    /// 添加各托管服务账号的菜单。
    private var addAccountMenu: some View {
        Menu {
            ForEach(AccountDialog.Kind.allCases, id: \.self) { kind in
                Button(kind.menuTitle) {
                    MenuAction.afterDismissal { [weak window = NSApp.keyWindow] in
                        AccountDialog.present(
                            .add(kind),
                            accountEngine: accountEngine,
                            in: window ?? NSApp.keyWindow
                        )
                    }
                }
            }
        } label: {
            Image(systemName: "plus").frame(width: 24, height: 20)
        }
        .menuIndicator(.hidden)
        .fixedSize()
        .accessibilityLabel(AppLocalization.text("accounts.add"))
    }

    /// 选中的账号。
    private var selected: HostingAccount? {
        accounts.items.first { $0.id == selection }
    }

    /// 服务名：GitHub、GitLab 与私有部署的 GitLab。
    static func serviceTitle(_ instance: HostingInstance) -> String {
        switch instance.service {
        case .github: AppLocalization.text("accounts.kind.github")
        case .gitlab: AppLocalization.text(instance.isSelfManaged ? "accounts.kind.gitlabSelfManaged" : "accounts.kind.gitlab")
        }
    }

    /// 确认后移除账号；存储或凭据失败时弹出错误提示且保留选中项。
    private func remove(_ account: HostingAccount) {
        removing = nil

        do {
            try accounts.remove(account)

            if selection == account.id {
                selection = nil
            }
        } catch {
            failure = AppFailure(error: error, opening: false, location: nil, writing: true)
        }
    }
}
