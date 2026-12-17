import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - PushResult

/// 推送一个远端引用的结果，由 `push --porcelain` 每行开头的标志得出。
public enum PushResult: Sendable, Equatable {
    /// 远端原来没有这个引用，推送新建了它（标志 `*`）。
    case created

    /// 远端原来就有这个引用，推送把它改指新的对象：快进（标志是空格）或强推（`+`）。
    case updated

    /// 远端的引用已经指向要推的对象，推送没有改动它（`=`）。
    case upToDate
}

// MARK: - RemoteReferenceUpdate

extension RemoteReferenceUpdate {
    /// 推送这个引用的结果；删除（`-`）与被拒（`!`）为 nil。
    public var pushResult: PushResult? {
        switch flag {
        case "*":
            .created

        case " ", "+":
            .updated

        case "=":
            .upToDate

        default:
            nil
        }
    }
}

// MARK: - PushLog

/// 一次写操作里推送分支与标签的逐条结果，按推送的先后排列；由写操作的执行器收集，
/// 撤销发布时据此判断推送是否新建了远端引用，不必为此另外连接远端。
public final class PushLog: Sendable {
    /// 底层跨平台 Rust FFI 推送日志对象。
    package let ffi: FfiPushLog

    /// 创建空的记录。
    public init() {
        ffi = FfiPushLog()
    }

    /// 最近一次推送到 `remote` 时 `reference` 的结果；这次写操作没有推送过它时为 nil。
    ///
    /// - Parameters:
    ///   - reference: 远端上的完整引用名，如 `refs/heads/main`。
    ///   - remote: 远端名。
    public func result(of reference: String, on remote: String) -> PushResult? {
        guard let result = ffi.resultOf(reference: reference, remote: remote) else {
            return nil
        }

        switch result {
        case .created:
            return .created

        case .updated:
            return .updated

        case .upToDate:
            return .upToDate
        }
    }

    /// 记下一次推送的逐条结果。
    package func append(_ updates: [RemoteReferenceUpdate], on remote: String) {
        let entries = updates.map { update in
            FfiPushLogEntry(
                remote: remote,
                flag: String(update.flag),
                reference: update.reference,
                oldObject: update.oldObject,
                newObject: update.newObject,
                source: update.source,
                summary: update.summary
            )
        }

        ffi.record(entries: entries)
    }
}
