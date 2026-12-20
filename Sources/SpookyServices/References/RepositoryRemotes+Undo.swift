import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RemoteRemovalRecord

/// 删除远端之前记下的内容，撤销删除时据此恢复。
public struct RemoteRemovalRecord: Sendable, Equatable {
    /// 要删除的远端名。
    package let names: [String]

    /// 这些远端在仓库配置里的全部项，按配置文件中的顺序。
    package let settings: [ConfigEntry]

    /// 这些远端的远端跟踪分支指向的对象，以完整引用名为键；符号引用记在 ``symbolicReferences``。
    package let references: [String: String]

    /// 远端跟踪分支里的符号引用，如 `refs/remotes/origin/HEAD`，值是它指向的引用名。
    package let symbolicReferences: [String: String]

    /// 跟踪这些远端或推送到这些远端的分支，各分支的配置段整段记下。
    package let branchSettings: [BranchSetting]

    /// `remote.pushDefault` 是其中一个远端时它的值。
    package let pushDefault: String?

    /// 转换为 Rust FFI 远端删除记录。
    package var ffiValue: FfiRemoteRemovalRecord {
        FfiRemoteRemovalRecord(
            names: names,
            settings: settings.map { FfiConfigEntry(key: $0.key, value: $0.value) },
            references: references,
            symbolicReferences: symbolicReferences,
            branchSettings: branchSettings.map(\.ffiValue),
            pushDefault: pushDefault
        )
    }

    /// 从 Rust FFI 远端删除记录构造服务模型。
    package init(ffi record: FfiRemoteRemovalRecord) {
        names = record.names
        settings = record.settings.map { ConfigEntry(key: $0.key, value: $0.value) }
        references = record.references
        symbolicReferences = record.symbolicReferences
        branchSettings = record.branchSettings.map(BranchSetting.init(ffi:))
        pushDefault = record.pushDefault
    }
}

// MARK: - Undo

extension RepositoryRemotes {
    /// 这个远端在仓库配置里的全部项，按配置文件中的顺序；修改远端设置之前记下，撤销时整段换回。
    public func settings(of name: String) async throws -> [ConfigEntry] {
        let entries = try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoRemoteSettings(
                runner: ffiRunner,
                name: name,
                cancelToken: token
            )
        }

        return entries.map { ConfigEntry(key: $0.key, value: $0.value) }
    }

    /// 撤销添加远端：前提是这个远端还在。
    public func undoAdd(_ name: String) async throws {
        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoUndoAddRemote(
                runner: ffiRunner,
                name: name,
                cancelToken: token
            )
        }
    }

    /// 撤销把 `name` 改成 `newName`：前提是 `newName` 还在、`name` 上没有远端；远端跟踪分支与跟踪设置随之改回。
    public func undoRename(_ name: String, to newName: String) async throws {
        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoUndoRenameRemote(
                runner: ffiRunner,
                name: name,
                newName: newName,
                cancelToken: token
            )
        }
    }

    /// 把远端的配置段换回记下的项，撤销修改地址、refspec 与 “获取全部”；前提是这个远端还在。
    ///
    /// - Parameter settings: 修改之前由 ``settings(of:)`` 读出的项。
    public func restoreSettings(_ settings: [ConfigEntry], of name: String) async throws {
        let ffiSettings = settings.map { FfiConfigEntry(key: $0.key, value: $0.value) }

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoRestoreRemoteSettings(
                runner: ffiRunner,
                settings: ffiSettings,
                name: name,
                cancelToken: token
            )
        }
    }

    /// 删除远端之前记下撤销要用的内容：配置段、远端跟踪分支、跟踪或推送到它们的分支段，以及 `remote.pushDefault`。
    ///
    /// 远端名按字面比较，不拼进正则。
    public func removalRecord(of names: [String]) async throws -> RemoteRemovalRecord {
        let record = try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoRemoteRemovalRecord(
                runner: ffiRunner,
                names: names,
                cancelToken: token
            )
        }

        return RemoteRemovalRecord(ffi: record)
    }

    /// 撤销删除远端：建回远端跟踪分支，按原顺序写回配置段，再把相关的分支段与 `remote.pushDefault` 恢复原样。
    ///
    /// 前提是这些名字上都没有远端，且相关的分支段只少了删除远端时去掉的项；只补现在缺少的引用。
    public func undoRemove(_ record: RemoteRemovalRecord) async throws {
        let ffiRecord = record.ffiValue

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoUndoRemoveRemotes(
                runner: ffiRunner,
                record: ffiRecord,
                cancelToken: token
            )
        }
    }
}
