import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessBranchesReviewIndexedItem

/// 分支整理列表紧凑下标查询的单条结果：仅含快照下标与按需远端短名。
public struct HeadlessBranchesReviewIndexedItem: Sendable, Equatable {
    /// 对应 `ReferenceSnapshot.references` 中的下标。
    public let refIndex: Int

    /// 远端短名；`nil` 表示等于 `reference.name`（或调用方不需要远端短名）。
    public let remoteBranchName: String?
}

// MARK: - Packed List Query

extension HeadlessBranchesReviewStateEngine {
    /// 紧凑二进制版列表筛选、搜索与排序：仅传最小筛选元数据并返回快照下标，零大对象跨 FFI 拷贝。
    public func listItemIndices(
        conditions: [String: BranchCondition],
        filter: HeadlessBranchesReviewFilter,
        sort: HeadlessBranchesReviewSort,
        ascending: Bool,
        staleMonths: Int,
        pullRequests: [String: PullRequest]? = nil,
        now: Date = Date()
    ) -> [HeadlessBranchesReviewIndexedItem] {
        let needsRemoteNames = pullRequests != nil
        let header = BranchesReviewPackedCodec.QueryHeader(
            filter: filter,
            sort: sort,
            ascending: ascending,
            staleMonths: staleMonths,
            now: now,
            knowsPullRequests: pullRequests != nil,
            needsRemoteNames: needsRemoteNames
        )
        let input = BranchesReviewPackedCodec.encodeListQuery(
            header: header,
            conditions: conditions,
            pullRequests: pullRequests
        )
        let output = ffi.listItemIndicesPacked(input: input)

        return BranchesReviewPackedCodec.decodeListItems(
            output,
            includesRemoteNames: needsRemoteNames
        )
    }
}

// MARK: - BranchesReviewPackedCodec

/// 分支整理列表热路径紧凑小端二进制编解码器。
private enum BranchesReviewPackedCodec {
    /// 列表查询定长头参数包。
    struct QueryHeader {
        /// 表头筛选项。
        let filter: HeadlessBranchesReviewFilter

        /// 排序字段。
        let sort: HeadlessBranchesReviewSort

        /// 是否升序。
        let ascending: Bool

        /// 陈旧阈值月数。
        let staleMonths: Int

        /// 当前基准时间。
        let now: Date

        /// 是否已知请求状态。
        let knowsPullRequests: Bool

        /// 是否需要回传远端短名用于关联请求。
        let needsRemoteNames: Bool
    }

    /// 打包列表查询的极轻元数据（仅在筛选条件实际依赖时才编码条件与开放 PR 分支名）。
    static func encodeListQuery(
        header: QueryHeader,
        conditions: [String: BranchCondition],
        pullRequests: [String: PullRequest]?
    ) -> Data {
        let needsConditions =
            header.filter == .active
                || header.filter == .stale
                || header.filter == .trackingError
        let needsOpenPRs =
            (header.filter == .withPullRequest || header.filter == .withoutPullRequest)
                && pullRequests != nil

        var openPRNames: [String] = []

        if needsOpenPRs, let pullRequests {
            openPRNames.reserveCapacity(pullRequests.count)

            for (name, request) in pullRequests where request.state == .open {
                openPRNames.append(name)
            }
        }

        let activeConditions = needsConditions ? conditions : nil
        let totalBytes = encodedQuerySize(conditions: activeConditions, openPRNames: openPRNames)

        var data = Data(count: totalBytes)

        data.withUnsafeMutableBytes { rawBuffer in
            guard let base = rawBuffer.baseAddress else {
                return
            }

            var writer = ConversationPackedWriter(base: base)
            writeQueryHeader(header, to: &writer)
            writeConditions(activeConditions, to: &writer)
            writeOpenPRNames(openPRNames, to: &writer)
        }

        return data
    }

    /// 解码 Rust 返回的快照下标与按需远端短名。
    static func decodeListItems(
        _ data: Data,
        includesRemoteNames: Bool
    ) -> [HeadlessBranchesReviewIndexedItem] {
        data.withUnsafeBytes { rawBuffer in
            var reader = ConversationPackedReader(buffer: rawBuffer)
            return decodeItemsPayload(from: &reader, includesRemoteNames: includesRemoteNames)
        }
    }

    /// 计算查询请求编码后的精确字节数。
    private static func encodedQuerySize(
        conditions: [String: BranchCondition]?,
        openPRNames: [String]
    ) -> Int {
        var total = 28

        if let conditions {
            for (refID, _) in conditions {
                total += 14 + refID.utf8.count
            }
        }

        for name in openPRNames {
            total += 4 + name.utf8.count
        }

        return total
    }

    /// 写入定长查询头字段（20 字节）。
    private static func writeQueryHeader(
        _ header: QueryHeader,
        to writer: inout ConversationPackedWriter
    ) {
        writer.writeUInt8(filterTag(header.filter))
        writer.writeUInt8(header.sort == .date ? 1 : 0)
        writer.writeUInt8(header.ascending ? 1 : 0)
        writer.writeInt64(Int64(header.staleMonths))
        writer.writeDouble(header.now.timeIntervalSince1970)

        var flags: UInt8 = 0
        if header.knowsPullRequests { flags |= 1 << 0 }
        if header.needsRemoteNames { flags |= 1 << 1 }
        writer.writeUInt8(flags)
    }

    /// 写入分支整理条件轻量化元数据段。
    private static func writeConditions(
        _ conditions: [String: BranchCondition]?,
        to writer: inout ConversationPackedWriter
    ) {
        guard let conditions else {
            writer.writeUInt32(0)
            return
        }

        writer.writeUInt32(UInt32(conditions.count))

        for (refID, cond) in conditions {
            writer.writeUTF8(refID)

            if let updated = cond.lastUpdated {
                writer.writeUInt8(1)
                writer.writeDouble(updated.timeIntervalSince1970)
            } else {
                writer.writeUInt8(0)
                writer.writeDouble(0)
            }

            var condFlags: UInt8 = 0
            if cond.missingUpstream != nil { condFlags |= 1 << 0 }
            if cond.isBase { condFlags |= 1 << 1 }
            writer.writeUInt8(condFlags)
        }
    }

    /// 写入打开中请求的源分支名集合。
    private static func writeOpenPRNames(
        _ names: [String],
        to writer: inout ConversationPackedWriter
    ) {
        writer.writeUInt32(UInt32(names.count))

        for name in names {
            writer.writeUTF8(name)
        }
    }

    /// 将无头筛选枚举映射为紧凑协议字节标记。
    private static func filterTag(_ filter: HeadlessBranchesReviewFilter) -> UInt8 {
        switch filter {
        case .all: 0
        case .stale: 1
        case .active: 2
        case .trackingError: 3
        case .mergeable: 4
        case .mergeConflicts: 5
        case .withPullRequest: 6
        case .withoutPullRequest: 7
        }
    }

    /// 从读取器解码匹配项数组。
    private static func decodeItemsPayload(
        from reader: inout ConversationPackedReader,
        includesRemoteNames: Bool
    ) -> [HeadlessBranchesReviewIndexedItem] {
        guard let count = reader.readUInt32().map(Int.init) else {
            return []
        }

        var items: [HeadlessBranchesReviewIndexedItem] = []
        items.reserveCapacity(count)

        for _ in 0 ..< count {
            guard let refIndex = reader.readUInt32().map(Int.init) else {
                return []
            }

            let remoteName: String?

            if includesRemoteNames {
                guard let decoded = reader.readOptionalUTF8() else {
                    return []
                }

                remoteName = decoded
            } else {
                remoteName = nil
            }

            items.append(
                HeadlessBranchesReviewIndexedItem(
                    refIndex: refIndex,
                    remoteBranchName: remoteName
                )
            )
        }

        return items
    }
}
