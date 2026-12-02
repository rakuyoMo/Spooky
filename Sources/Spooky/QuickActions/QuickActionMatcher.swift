import Foundation
import SpookyDomain

// MARK: - QuickActionMatcher + QuickActionObject

extension QuickActionMatcher {
    /// 按种类的固定顺序排列对象；同一种类里按得分从高到低，同分保持传入的顺序，不匹配的去掉。
    static func rank(_ objects: [QuickActionObject], query: String) -> [QuickActionObject] {
        objects.enumerated()
            .compactMap { index, object in score(object.title, query: query).map { (object, $0, index) } }
            .sorted { lhs, rhs in
                guard lhs.0.kind == rhs.0.kind else {
                    return lhs.0.kind < rhs.0.kind
                }

                return lhs.1 != rhs.1 ? lhs.1 > rhs.1 : lhs.2 < rhs.2
            }
            .map(\.0)
    }
}
