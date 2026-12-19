import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Snapshot

extension RepositoryReferences {
    /// 基准分支短名，按优先顺序排列。
    public static let standardBaseBranchNames = referenceStandardBaseNames()

    /// 清理通用引用输入里的非法字符。
    public static func normalizedName(_ value: String) -> String {
        referenceNormalizeName(value: value, branch: false)
    }

    /// 清理分支输入，保留开头的 “-” 供 Git 校验给出原因。
    public static func normalizedBranchName(_ value: String) -> String {
        referenceNormalizeName(value: value, branch: true)
    }

    /// 远端地址的基本语法校验。
    public static func validate(url: String) throws {
        do {
            // swiftformat:disable:next acronyms
            try referenceValidateUrl(url: url)
        } catch {
            throw RustErrorMapping.mapReferenceError(error)
        }
    }

    /// 快照里仍存在的标准名本地分支与父分支。
    public static func baseBranches(in snapshot: ReferenceSnapshot) -> [String] {
        if let branchOrganization = snapshot.branchOrganization {
            return branchOrganization.bases
        }

        return referenceBaseBranches(
            references: snapshot.references.map(\.ffi),
            metadata: snapshot.metadata.mapValues(\.ffi)
        )
    }

    /// 由同一份快照判定本地分支的跟踪错误与基准标记。
    public static func conditions(
        in snapshot: ReferenceSnapshot,
        bases: [String]? = nil
    ) -> [String: BranchCondition] {
        if bases == nil, let branchOrganization = snapshot.branchOrganization {
            return branchOrganization.conditions
        }

        // 手动构造的快照与显式基准由核心按需推导，覆盖快照中的默认基准。
        let conditions = referenceConditions(
            references: snapshot.references.map(\.ffi),
            metadata: snapshot.metadata.mapValues(\.ffi),
            bases: bases
        )

        var result: [String: BranchCondition] = [:]
        result.reserveCapacity(conditions.count)

        // 与快照解码使用相同的字典赋值规则，兼容 Git 字节不同但 Swift 判为等价的引用名。
        for condition in conditions {
            result[condition.reference] = BranchCondition(
                reference: condition.reference,
                lastUpdated: condition.lastUpdated.map(Date.init(timeIntervalSince1970:)),
                missingUpstream: condition.missingUpstream,
                isBase: condition.isBase
            )
        }

        return result
    }
}
