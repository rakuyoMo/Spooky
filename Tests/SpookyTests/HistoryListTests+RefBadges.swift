import AppKit
import Foundation
import SwiftUI
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - RefBadges

extension HistoryListTests {
    /// 引用标记从开头起放得下的照常显示，从第一个放不下的起折叠成一个 “…”，不是整组换成 “…”；
    /// 最宽 300 pt，只占排出来的宽度：小号行里标题紧跟在标记之后，行再宽也不在中间留空。
    /// 小号行里没有标记时短哈希到标题仍是 8 pt；中号行变窄时作者名保持完整，放不下的标记先折成 “…”；
    /// 小号行变窄到标记折叠时日期仍完整。
    @Test("引用标记的折叠与宽度")
    func refBadges() throws {
        let short = [
            Self.reference("refs/heads/main"),
            Self.reference("refs/remotes/origin/main"),
        ]

        let long = [
            Self.reference("refs/heads/feature/" + String(repeating: "long-branch-name-", count: 4)),
            Self.reference("refs/remotes/origin/main"),
        ]

        // 宽度足够时全部显示，不比标记宽；连 HEAD 也放不下时只剩 “…”
        let all = try Self.badgesWidth(short, proposal: 1000)
        let ellipsis = try Self.badgesWidth(short, proposal: 20)

        #expect(all < HistoryRefBadges.defaultMaxWidth)
        #expect(try Self.badgesWidth(short, proposal: HistoryRefBadges.defaultMaxWidth) == all)
        #expect(ellipsis < 20)

        // 差一点放不下时，保留前面放得下的，末尾是 “…”
        let folded = try Self.badgesWidth(short, proposal: all - 1)

        #expect(folded > ellipsis)
        #expect(folded < all)

        // 全部排开超过 300 pt 时，行再宽也只到 300 pt，开头的 HEAD 仍然显示
        let capped = try Self.badgesWidth(long, proposal: 1000)

        #expect(capped > ellipsis)
        #expect(capped <= HistoryRefBadges.defaultMaxWidth)

        // 小号行里短哈希、4 pt、标记、4 pt、标题；没有标记时两段 4 pt 都保留，标题右移的正好是标记的宽度
        let plain = try Self.subjectStart(references: [], isHead: false)
        let badged = try Self.subjectStart(references: short, isHead: true)

        #expect(abs(badged - plain - all) < 1)

        // 行宽足够时，作者、日期与全部标记一起放得下：最后一个标记的名字换了，画出来就不同
        let swapped = [short[0], Self.reference("refs/remotes/origin/niam")]

        let before = try Self.rowImage(references: short, subject: "a", small: false, width: 600)
        let after = try Self.rowImage(references: swapped, subject: "a", small: false, width: 600)

        #expect(before.tiffRepresentation != after.tiffRepresentation)

        // 行变窄到最后一个标记折进 “…”（换名字画出来相同）时，作者名仍完整：最后一个字母换了，画出来就不同
        let folding = try stride(from: CGFloat(600), through: 200, by: -10).first { width in
            let original = try Self.rowImage(references: short, subject: "a", small: false, width: width)
            let renamed = try Self.rowImage(references: swapped, subject: "a", small: false, width: width)

            return original.tiffRepresentation == renamed.tiffRepresentation
        }

        let width = try #require(folding)
        let narrow = try Self.rowImage(references: short, subject: "a", small: false, width: width)

        let renamed = try Self.rowImage(
            references: short,
            author: "Alice Examplf",
            subject: "a",
            small: false,
            width: width
        )

        #expect(narrow.tiffRepresentation != renamed.tiffRepresentation)

        // 小号行变窄到最后一个标记折进 “…” 时，日期仍完整：只换年份的末位，画出来就不同
        let subject = "Update the notes again"

        let smallFolding = try stride(from: CGFloat(600), through: 200, by: -10).first { width in
            let original = try Self.rowImage(references: short, subject: subject, small: true, width: width)
            let renamed = try Self.rowImage(references: swapped, subject: subject, small: true, width: width)

            return original.tiffRepresentation == renamed.tiffRepresentation
        }

        let smallWidth = try #require(smallFolding)
        let nextYear = try #require(Calendar(identifier: .gregorian).date(byAdding: .year, value: 1, to: Self.date))

        let thisYearRow = try Self.rowImage(references: short, subject: subject, small: true, width: smallWidth)
        let nextYearRow = try Self.rowImage(
            references: short,
            subject: subject,
            date: nextYear,
            small: true,
            width: smallWidth
        )

        #expect(thisYearRow.tiffRepresentation != nextYearRow.tiffRepresentation)
    }

    /// 提交行合成一个读屏元素：签名标签读出标签名，同一行有几个标签也只带一遍 Show Signature 的提示。
    @Test("签名标签的读屏提示", .enabled(if: AXIsProcessTrusted(), "需要辅助功能权限"))
    func tagBadgeHint() async {
        let subject = "Tagged twice"

        let elements = await AccessibilityProbe.elements(
            until: { elements in
                elements.contains { $0.name.contains(subject) || $0.value.contains(subject) }
            }
        ) {
            HistoryCommitRow(
                commit: Self.commit(author: "Alice Example", subject: subject),
                graph: nil,
                references: [Self.reference("refs/tags/v1.1"), Self.reference("refs/tags/v1.2")],
                isHead: false,
                small: true,
                dateFormat: .absolute,
                unpushed: false,
                unpulled: false,
                isParent: false,
                selected: false,
                signatures: CommitSignatureStore()
            )
            .frame(height: 24)
        }

        let row = elements.first { $0.name.contains(subject) || $0.value.contains(subject) }
        let text = (row?.name ?? "") + (row?.value ?? "")

        #expect(text.contains("v1.1"))
        #expect(row?.help == AppLocalization.text("signature.show"))
    }
}

// MARK: - Steps

extension HistoryListTests {
    /// 测试提交默认的作者与提交人日期。
    private static let date = Date(timeIntervalSince1970: 1_700_000_000)

    /// 指向测试提交的引用。
    ///
    /// - Parameter id: 完整引用名。
    private static func reference(_ id: String) -> RepositoryReference {
        RepositoryReference(
            id: id,
            objectID: String(repeating: "d", count: 40),
            objectType: "commit",
            upstream: nil,
            upstreamRemote: nil,
            upstreamBranch: nil,
            symbolicTarget: nil
        )
    }

    /// HEAD 指向这个提交时，引用标记在提议宽度下排出来的宽度。
    ///
    /// - Parameters:
    ///   - references: HEAD 之后的引用。
    ///   - proposal: 行里提议的宽度。
    private static func badgesWidth(_ references: [RepositoryReference], proposal: CGFloat) throws -> CGFloat {
        let renderer = ImageRenderer(
            content: HistoryRefBadges(
                references: references,
                isHead: true,
                selected: false,
                signatures: CommitSignatureStore()
            )
        )

        renderer.proposedSize = ProposedViewSize(width: proposal, height: nil)
        renderer.scale = 2

        return CGFloat(try #require(renderer.cgImage).width) / 2
    }

    /// 900 pt 宽的小号行里标题左缘的位置（pt）：同一行换一个标题再画一次，取左起第一列不同的像素。
    ///
    /// - Parameters:
    ///   - references: 指向这个提交的引用。
    ///   - isHead: HEAD 是否指向这个提交。
    private static func subjectStart(references: [RepositoryReference], isHead: Bool) throws -> CGFloat {
        let images = try ["a", "b"].map {
            try rowImage(references: references, isHead: isHead, subject: $0, small: true, width: 900)
        }

        let column = (0 ..< images[0].pixelsWide).first { x in
            (0 ..< images[0].pixelsHigh).contains { y in
                images[0].colorAt(x: x, y: y) != images[1].colorAt(x: x, y: y)
            }
        }

        return CGFloat(try #require(column)) / 2
    }

    /// 按 2 倍像素画出的提交行，不显示提交图。
    ///
    /// - Parameters:
    ///   - references: 指向这个提交的引用。
    ///   - isHead: HEAD 是否指向这个提交。
    ///   - author: 作者名。
    ///   - subject: 提交说明。
    ///   - date: 作者与提交人日期。
    ///   - small: 是否是小号行。
    ///   - width: 行宽。
    private static func rowImage(
        references: [RepositoryReference],
        isHead: Bool = true,
        author: String = "Alice Example",
        subject: String,
        date: Date = Self.date,
        small: Bool,
        width: CGFloat
    ) throws -> NSBitmapImageRep {
        let row = HistoryCommitRow(
            commit: commit(author: author, subject: subject, date: date),
            graph: nil,
            references: references,
            isHead: isHead,
            small: small,
            dateFormat: .absolute,
            unpushed: false,
            unpulled: false,
            isParent: false,
            selected: false,
            signatures: CommitSignatureStore()
        )

        let renderer = ImageRenderer(content: row.frame(width: width, height: small ? 24 : 46))
        renderer.scale = 2

        return NSBitmapImageRep(cgImage: try #require(renderer.cgImage))
    }

    /// 只有作者、标题与日期不同的测试提交。
    ///
    /// - Parameters:
    ///   - author: 作者名。
    ///   - subject: 提交说明。
    ///   - date: 作者与提交人日期。
    private static func commit(author: String, subject: String, date: Date = Self.date) -> HistoryCommit {
        HistoryCommit(
            id: String(repeating: "d", count: 40),
            tree: String(repeating: "e", count: 40),
            parents: [],
            author: author,
            authorEmail: "alice@example.invalid",
            authorDate: date,
            committer: "Alice Example",
            committerEmail: "alice@example.invalid",
            commitDate: date,
            message: subject
        )
    }
}
