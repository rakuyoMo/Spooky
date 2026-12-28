import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - PullRequestTarget

// swiftformat:disable acronyms

/// 一个远端在托管服务上对应的账号与项目，或对应不上的原因。
public enum PullRequestTarget: Equatable, Sendable {
    /// 对应到账号与项目。
    case resolved(account: HostingAccount, project: String)

    /// 远端在已知的实例上，但还没有登录这个实例的账号。
    case noAccount(HostingInstance)

    /// 同一实例上有多个账号，需要选一个；带上候选与项目路径。
    case chooseAccount([HostingAccount], project: String)

    /// 远端地址不属于支持的托管服务，或别名、地址与实例不一致，需要手动关联。
    case unsupported

    /// 选中的远端对应的服务；对应不上时为 nil。
    public var service: HostingService? {
        switch self {
        case .resolved(let account, _): account.instance.service
        case .noAccount(let instance): instance.service
        case .chooseAccount(let accounts, _): accounts.first?.instance.service
        case .unsupported: nil
        }
    }

    /// 按手动关联、已登录账号的实例与已知实例的顺序找出远端对应的账号与项目。
    public static func resolve(
        remoteURL: String,
        accounts: [HostingAccount],
        associations: [String: PullRequestAssociation]
    ) -> Self {
        let resolved = ffiPullRequestTargetResolve(
            remoteUrl: remoteURL,
            accounts: accounts.map(EngineFFI.toFFI),
            associations: associations.mapValues(EngineFFI.toFFI)
        )

        return EngineFFI.fromFFI(resolved)
    }
}

// MARK: - PullRequestAssociation

// swiftformat:enable acronyms

/// 一个远端地址手动关联或选定的账号，以及手动填写的项目路径。
public struct PullRequestAssociation: Codable, Equatable, Sendable {
    /// 账号标识。
    public var account: UUID

    /// 手动填写的项目路径；为 nil 时按账号的实例从地址推出。
    public var project: String?

    /// 创建远端与托管账号的关联记录。
    public init(account: UUID, project: String? = nil) {
        self.account = account
        self.project = project
    }
}

// MARK: - PullRequestAssociations

/// 远端地址到账号与项目的手动关联，薄转发至 Rust ``ffiPullRequestAssociationsLoad`` / ``ffiPullRequestAssociationsSet``。
public enum PullRequestAssociations {
    /// 持久化键，值为远端地址到关联的 JSON。
    public static let key = "hostingAssociations"

    /// 读出全部关联；内容损坏时视为没有关联。
    public static func load(from persistence: any PersistencePort) -> [String: PullRequestAssociation] {
        let raw =
            if let fileStore = persistence as? FilePersistenceStore {
                ffiPullRequestAssociationsLoadInFile(persistence: fileStore.ffi)
            } else {
                ffiPullRequestAssociationsLoad(persistence: PersistencePortBridge(persistence: persistence))
            }

        return raw.mapValues(EngineFFI.fromFFI)
    }

    // swiftformat:disable acronyms

    /// 保存或删除一个远端地址的关联；持久化异常或目标账号无效时抛出 ``PullRequestAssociationError``。
    @discardableResult
    public static func set(
        _ association: PullRequestAssociation?,
        for remoteURL: String,
        in persistence: any PersistencePort
    ) throws -> PersistenceDisposition {
        do {
            let disposition: FfiPersistenceDisposition

            if let fileStore = persistence as? FilePersistenceStore {
                disposition = try ffiPullRequestAssociationsSetInFile(
                    association: association.map(EngineFFI.toFFI),
                    remoteUrl: remoteURL,
                    persistence: fileStore.ffi
                )
                fileStore.notifyDidWrite()
            } else {
                disposition = try ffiPullRequestAssociationsSet(
                    association: association.map(EngineFFI.toFFI),
                    remoteUrl: remoteURL,
                    persistence: PersistencePortBridge(persistence: persistence)
                )
            }

            return EngineFFI.fromFFI(disposition)
        } catch let error as FfiPullRequestAssociationError {
            throw EngineFFI.fromFFI(error)
        }
    }

    /// 携带打开对话框时冻结的原关联基准保存或删除远端关联；并发改写、离线冲突或账号失效时抛出 ``PullRequestAssociationError``。
    @discardableResult
    public static func set(
        _ association: PullRequestAssociation?,
        basedOn expectedBase: PullRequestAssociation?,
        for remoteURL: String,
        in persistence: any PersistencePort
    ) throws -> PersistenceDisposition {
        do {
            let disposition: FfiPersistenceDisposition

            if let fileStore = persistence as? FilePersistenceStore {
                disposition = try ffiPullRequestAssociationsSetBasedOnInFile(
                    expectedBase: expectedBase.map(EngineFFI.toFFI),
                    association: association.map(EngineFFI.toFFI),
                    remoteUrl: remoteURL,
                    persistence: fileStore.ffi
                )
                fileStore.notifyDidWrite()
            } else {
                disposition = try ffiPullRequestAssociationsSetBasedOn(
                    expectedBase: expectedBase.map(EngineFFI.toFFI),
                    association: association.map(EngineFFI.toFFI),
                    remoteUrl: remoteURL,
                    persistence: PersistencePortBridge(persistence: persistence)
                )
            }

            return EngineFFI.fromFFI(disposition)
        } catch let error as FfiPullRequestAssociationError {
            throw EngineFFI.fromFFI(error)
        }
    }

    // swiftformat:enable acronyms
}

// MARK: - PullRequestServices

/// 各仓库上次认出的托管服务，薄转发至 Rust ``ffiPullRequestServicesStored`` / ``ffiPullRequestServicesStore``。
public enum PullRequestServices {
    /// 持久化键，值以仓库的显示路径为键，记服务的原始值。
    public static let key = "hostingServices"

    /// 上次打开这个仓库时认出的服务；没有记过或记录无法识别时为 nil。
    public static func stored(for repository: RepositoryLocation, persistence: any PersistencePort) -> HostingService? {
        let raw =
            if let fileStore = persistence as? FilePersistenceStore {
                ffiPullRequestServicesStoredInFile(
                    repository: EngineFFI.toFFI(repository),
                    persistence: fileStore.ffi
                )
            } else {
                ffiPullRequestServicesStored(
                    repository: EngineFFI.toFFI(repository),
                    persistence: PersistencePortBridge(persistence: persistence)
                )
            }

        return raw.map(EngineFFI.fromFFI)
    }

    /// 记下这个仓库的服务；与已记的相同时不写存储。
    public static func store(
        _ service: HostingService?,
        for repository: RepositoryLocation,
        persistence: any PersistencePort
    ) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffiPullRequestServicesStoreInFile(
                service: service.map(EngineFFI.toFFI),
                repository: EngineFFI.toFFI(repository),
                persistence: fileStore.ffi
            )
            fileStore.notifyDidWrite()
        } else {
            ffiPullRequestServicesStore(
                service: service.map(EngineFFI.toFFI),
                repository: EngineFFI.toFFI(repository),
                persistence: PersistencePortBridge(persistence: persistence)
            )
        }
    }
}
