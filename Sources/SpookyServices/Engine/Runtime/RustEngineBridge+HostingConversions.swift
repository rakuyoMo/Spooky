import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Hosting, Credentials & Inventory Conversions

extension EngineFFI {
    /// 将 ``FfiHostingService`` 转为领域层 ``HostingService``。
    static func fromFFI(_ service: FfiHostingService) -> HostingService {
        switch service {
        case .gitHub: .github
        case .gitLab: .gitlab
        }
    }

    /// 将领域层 ``HostingService`` 转为 ``FfiHostingService``。
    static func toFFI(_ service: HostingService) -> FfiHostingService {
        switch service {
        case .github: .gitHub
        case .gitlab: .gitLab
        }
    }

    // swiftformat:disable acronyms

    /// 将领域层 ``HostingInstance`` 转为 ``FfiHostingInstance``。
    static func toFFI(_ instance: HostingInstance) -> FfiHostingInstance {
        FfiHostingInstance(
            service: toFFI(instance.service),
            webUrl: instance.webURL.absoluteString
        )
    }

    /// 将 ``FfiHostingInstance`` 转为领域层 ``HostingInstance``。
    static func fromFFI(_ instance: FfiHostingInstance) -> HostingInstance {
        let mappedService = fromFFI(instance.service)

        if let url = URL(string: instance.webUrl) {
            return HostingInstance(service: mappedService, webURL: url)
        }

        return mappedService == .github ? .github : .gitlabCom
    }

    // swiftformat:enable acronyms

    /// 将领域层 ``HostingAuthentication`` 转为 ``FfiHostingAuthentication``。
    static func toFFI(_ auth: HostingAuthentication) -> FfiHostingAuthentication {
        switch auth {
        case .oauth: .oAuth
        case .personalAccessToken: .personalAccessToken
        case .password: .password
        }
    }

    /// 将 ``FfiHostingAuthentication`` 转为领域层 ``HostingAuthentication``。
    static func fromFFI(_ auth: FfiHostingAuthentication) -> HostingAuthentication {
        switch auth {
        case .oAuth: .oauth
        case .personalAccessToken: .personalAccessToken
        case .password: .password
        }
    }

    // swiftformat:disable acronyms

    /// 将领域层 ``HostingUser`` 转为 ``FfiHostingUser``。
    static func toFFI(_ user: HostingUser) -> FfiHostingUser {
        FfiHostingUser(
            username: user.username,
            name: user.name,
            avatarUrl: user.avatarURL?.absoluteString
        )
    }

    /// 将 ``FfiHostingUser`` 转为领域层 ``HostingUser``。
    static func fromFFI(_ user: FfiHostingUser) -> HostingUser {
        HostingUser(
            username: user.username,
            name: user.name,
            avatarURL: user.avatarUrl.flatMap(URL.init(string:))
        )
    }

    // swiftformat:enable acronyms

    /// 将领域层 ``OAuthToken`` 转为 ``FfiOAuthToken``。
    static func toFFI(_ token: OAuthToken) -> FfiOAuthToken {
        FfiOAuthToken(
            accessToken: token.accessToken,
            refreshToken: token.refreshToken,
            expiresAtEpochSecs: token.expiresAt?.timeIntervalSince1970
        )
    }

    /// 将 ``FfiPendingCredentialRemoval`` 转为领域层 ``PendingCredentialRemoval``。
    static func fromFFI(_ removal: FfiPendingCredentialRemoval) -> PendingCredentialRemoval {
        PendingCredentialRemoval(
            id: UUID(uuidString: removal.id) ?? UUID(),
            instance: fromFFI(removal.instance),
            username: removal.username
        )
    }

    /// 将 ``FfiHostingAccount`` 转为领域层 ``HostingAccount``。
    static func fromFFI(_ account: FfiHostingAccount) -> HostingAccount {
        HostingAccount(
            id: UUID(uuidString: account.id) ?? UUID(),
            instance: fromFFI(account.instance),
            username: account.username,
            name: account.name,
            authentication: fromFFI(account.authentication),
            needsReauthentication: account.needsReauthentication,
            credentialRevision: account.credentialRevision
        )
    }

    /// 将领域层 ``HostingAccount`` 转为 ``FfiHostingAccount``。
    static func toFFI(_ account: HostingAccount) -> FfiHostingAccount {
        FfiHostingAccount(
            id: account.id.uuidString,
            instance: toFFI(account.instance),
            username: account.username,
            name: account.name,
            authentication: toFFI(account.authentication),
            needsReauthentication: account.needsReauthentication,
            credentialRevision: account.credentialRevision
        )
    }

    /// 将 ``KeychainError`` 转为 ``FfiSecretStoreError``。
    static func toFfiSecretStoreError(_ error: KeychainError) -> FfiSecretStoreError {
        switch error {
        case .unsupportedItem: .UnsupportedItem
        case .exit(let code): .Exit(code: code)
        }
    }

    /// 将 ``FfiSecretStoreError`` 转为 ``KeychainError``。
    static func fromFfiSecretStoreError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiSecretStoreError else {
            return error
        }

        return mapSecretStoreError(ffiError)
    }

    /// 将强类型 ``FfiSecretStoreError`` 转为 ``KeychainError``。
    static func mapSecretStoreError(_ error: FfiSecretStoreError) -> KeychainError {
        switch error {
        case .UnsupportedItem:
            .unsupportedItem

        case .Exit(let code):
            .exit(code)
        }
    }

    /// 将 ``FfiHostingAccountStoreError`` 转为领域层 ``HostingAccountStoreError``。
    static func mapHostingAccountStoreError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiHostingAccountStoreError else {
            return fromFfiSecretStoreError(error)
        }

        switch ffiError {
        case .SecretStore(let inner):
            return HostingAccountStoreError.secretStore(mapSecretStoreError(inner))

        case .SecretRollbackFailed(let inner):
            return HostingAccountStoreError.secretRollbackFailed(mapSecretStoreError(inner))

        case .CredentialCleanupFailed(let inner):
            return HostingAccountStoreError.credentialCleanupFailed(mapSecretStoreError(inner))

        case .Conflict:
            return HostingAccountStoreError.conflict

        case .CorruptedStorage:
            return HostingAccountStoreError.corruptedStorage

        case .StorageWriteFailed:
            return HostingAccountStoreError.storageWriteFailed
        }
    }

    /// 将 Swift 错误转为 ``FfiHostingError``。
    static func toFfiHostingError(_ error: any Error) -> FfiHostingError {
        if error is CancellationError {
            return .Cancelled
        }

        guard let hostingError = error as? HostingError else {
            return .Incompatible(message: error.localizedDescription)
        }

        return mapHostingProtocolToFFI(hostingError)
            ?? mapHostingAuthToFFI(hostingError)
            ?? .Incompatible(message: String(describing: hostingError))
    }

    /// 将 ``FfiHostingError`` 映射为 ``HostingError`` 或 ``CancellationError``。
    static func mapHostingError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiHostingError else {
            return error
        }

        if case .Cancelled = ffiError {
            return CancellationError()
        }

        return mapHostingProtocolFromFFI(ffiError)
            ?? mapHostingAuthFromFFI(ffiError)
            ?? HostingError.incompatible(String(describing: ffiError))
    }

    /// 将 ``PullRequestAssociation`` 转为 ``FfiPullRequestAssociation``。
    static func toFFI(_ association: PullRequestAssociation) -> FfiPullRequestAssociation {
        FfiPullRequestAssociation(
            account: association.account.uuidString,
            project: association.project
        )
    }

    /// 将 ``FfiPullRequestAssociation`` 转为 ``PullRequestAssociation``。
    static func fromFFI(_ association: FfiPullRequestAssociation) -> PullRequestAssociation {
        PullRequestAssociation(
            account: UUID(uuidString: association.account) ?? UUID(),
            project: association.project
        )
    }

    /// 将 ``FfiPullRequestTarget`` 转为领域层 ``PullRequestTarget``。
    static func fromFFI(_ target: FfiPullRequestTarget) -> PullRequestTarget {
        switch target {
        case .resolved(let account, let project):
            .resolved(account: fromFFI(account), project: project)

        case .noAccount(let instance):
            .noAccount(fromFFI(instance))

        case .chooseAccount(let accounts, let project):
            .chooseAccount(accounts.map(fromFFI), project: project)

        case .unsupported:
            .unsupported
        }
    }

    /// 将领域层 ``StashEntry`` 转为 ``FfiStashEntry``。
    static func toFFI(_ entry: StashEntry) -> FfiStashEntry {
        FfiStashEntry(
            index: UInt64(entry.index),
            id: entry.id,
            parents: entry.parents,
            dateUnix: Int64(entry.date.timeIntervalSince1970),
            subject: entry.subject
        )
    }

    /// 将领域层 ``Submodule`` 转为 ``FfiSubmodule``。
    static func toFFI(_ submodule: Submodule) -> FfiSubmodule {
        FfiSubmodule(
            name: submodule.name,
            path: submodule.path,
            shared: submodule.shared.map(toFFI),
            local: submodule.local.map(toFFI),
            pointer: submodule.pointer,
            checkedOut: submodule.checkedOut,
            state: toFFI(submodule.state),
            problem: submodule.problem.map(toFFI),
            needsSynchronizing: submodule.needsSynchronizing
        )
    }

    /// 将领域层 ``SubmoduleSummary`` 转为 ``FfiSubmoduleSummary``。
    static func toFFI(_ summary: SubmoduleSummary) -> FfiSubmoduleSummary {
        FfiSubmoduleSummary(
            changes: UInt64(summary.changes),
            ahead: UInt64(summary.ahead),
            behind: UInt64(summary.behind)
        )
    }

    /// 将 ``SubmoduleSettings`` 转为 ``FfiSubmoduleSettings``。
    private static func toFFI(_ settings: SubmoduleSettings) -> FfiSubmoduleSettings {
        FfiSubmoduleSettings(
            path: settings.path,
            url: settings.url,
            fetchRecurseSubmodules: settings.fetchRecurseSubmodules,
            ignore: settings.ignore,
            update: settings.update
        )
    }

    /// 将 ``SubmoduleState`` 转为 ``FfiSubmoduleState``。
    private static func toFFI(_ state: SubmoduleState) -> FfiSubmoduleState {
        switch state {
        case .unknown: .unknown
        case .uninitialized: .uninitialized
        case .clean: .clean
        case .updated: .updated
        case .unmerged: .unmerged
        }
    }

    /// 将 ``SubmoduleProblem`` 转为 ``FfiSubmoduleProblem``。
    private static func toFFI(_ problem: SubmoduleProblem) -> FfiSubmoduleProblem {
        switch problem {
        case .missingConfiguration: .missingConfiguration
        case .missingPointer: .missingPointer
        }
    }

    /// 映射协议类 ``HostingError`` 为 ``FfiHostingError``。
    private static func mapHostingProtocolToFFI(_ error: HostingError) -> FfiHostingError? {
        switch error {
        case .unauthorized(let message): .Unauthorized(message: message)
        case .forbidden(let message): .Forbidden(message: message)
        case .rateLimited(let reset, let message):
            .RateLimited(resetEpochSecs: reset?.timeIntervalSince1970, message: message)
        case .notFound(let message): .NotFound(message: message)
        case .rejected(let status, let message): .Rejected(status: Int64(status), message: message)
        case .mergeConflict(let message): .MergeConflict(message: message)
        case .mergeFailed(let message): .MergeFailed(message: message)
        case .server(let status, let message): .Server(status: Int64(status), message: message)
        case .unreachable(let message): .Unreachable(message: message)
        case .untrustedCertificate(let message): .UntrustedCertificate(message: message)
        case .incompatible(let message): .Incompatible(message: message)
        default: nil
        }
    }

    /// 映射认证类 ``HostingError`` 为 ``FfiHostingError``。
    private static func mapHostingAuthToFFI(_ error: HostingError) -> FfiHostingError? {
        switch error {
        case .authorizationExpired: .AuthorizationExpired
        case .authorizationDenied: .AuthorizationDenied
        case .differentUser(let message): .DifferentUser(message: message)
        case .passwordRejected(let message): .PasswordRejected(message: message)
        case .clientCredentialsRequired(let message): .ClientCredentialsRequired(message: message)
        case .passwordGrantUnsupported(let message): .PasswordGrantUnsupported(message: message)
        default: nil
        }
    }

    /// 映射协议类 ``FfiHostingError`` 为 ``HostingError``。
    private static func mapHostingProtocolFromFFI(_ error: FfiHostingError) -> HostingError? {
        switch error {
        case .Unauthorized(let message): .unauthorized(message)
        case .Forbidden(let message): .forbidden(message)
        case .RateLimited(let reset, let message):
            .rateLimited(reset: reset.map(Date.init(timeIntervalSince1970:)), message: message)
        case .NotFound(let message): .notFound(message)
        case .Rejected(let status, let message): .rejected(status: Int(status), message: message)
        case .MergeConflict(let message): .mergeConflict(message)
        case .MergeFailed(let message): .mergeFailed(message)
        case .Server(let status, let message): .server(status: Int(status), message: message)
        case .Unreachable(let message): .unreachable(message)
        case .UntrustedCertificate(let message): .untrustedCertificate(message)
        case .Incompatible(let message): .incompatible(message)
        default: nil
        }
    }

    /// 映射认证类 ``FfiHostingError`` 为 ``HostingError``。
    private static func mapHostingAuthFromFFI(_ error: FfiHostingError) -> HostingError? {
        switch error {
        case .AuthorizationExpired: .authorizationExpired
        case .AuthorizationDenied: .authorizationDenied
        case .DifferentUser(let message): .differentUser(message)
        case .PasswordRejected(let message): .passwordRejected(message)
        case .ClientCredentialsRequired(let message): .clientCredentialsRequired(message)
        case .PasswordGrantUnsupported(let message): .passwordGrantUnsupported(message)
        default: nil
        }
    }
}
