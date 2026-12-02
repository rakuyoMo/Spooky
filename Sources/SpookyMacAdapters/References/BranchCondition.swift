import Foundation
import SpookyDomain

// MARK: - RepositoryReferences

extension RepositoryReferences {
    /// 按名称认作基准分支的本地分支名，按优先顺序排列。
    public static let standardBaseBranchNames = ["main", "master", "trunk", "dev", "develop", "next"]

    /// 快照里的基准分支：存在的标准名本地分支在前，再加上各分支设置的、仍然存在的父分支，按引用名排序。
    public static func baseBranches(in snapshot: ReferenceSnapshot) -> [String] {
        let existing = Set(snapshot.references.map(\.id))
        let standard = standardBaseBranchNames.map { "refs/heads/" + $0 }.filter(existing.contains)
        let parents = Set(snapshot.metadata.values.compactMap(\.parent))
            .filter { existing.contains($0) && !standard.contains($0) }
            .sorted()

        return standard + parents
    }

    /// 由快照得出每个本地分支的整理状态。
    ///
    /// - Parameter bases: 基准分支的完整引用名；省略时取 `baseBranches(in:)`。
    /// - Returns: 以本地分支的完整引用名为键。
    public static func conditions(
        in snapshot: ReferenceSnapshot,
        bases: [String]? = nil
    ) -> [String: BranchCondition] {
        let baseSet = Set(bases ?? baseBranches(in: snapshot))
        let existing = Set(snapshot.references.map(\.id))
        var result: [String: BranchCondition] = [:]

        // 只看本地分支；配置了上游、但上游引用已不在快照里即为跟踪错误
        for reference in snapshot.references where reference.isLocal {
            result[reference.id] = BranchCondition(
                reference: reference.id,
                lastUpdated: reference.date,
                missingUpstream: reference.upstream.flatMap { existing.contains($0) ? nil : $0 },
                isBase: baseSet.contains(reference.id)
            )
        }

        return result
    }
}
