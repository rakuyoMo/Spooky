import Foundation
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - SidebarTreeTests

/// 侧边栏按 “/” 折叠、过滤、数量限制与排序都只依赖引用名与时间，与界面无关。
struct SidebarTreeTests {
    /// 多级前缀逐级成为文件夹，只有一个子项的前缀也是文件夹；文件夹出现在第一个子项的位置。
    /// 远端名带斜杠时，分支按最长前缀归属，显示名去掉远端名后再折叠；不同分组里的同名文件夹各有身份。
    @Test("按斜杠折叠成文件夹，远端名含斜杠的远端分支")
    func grouping() {
        let entries = ["a", "feature/x", "feature/sub/y", "main", "solo/only"].map(entry)
        let nodes = SidebarRefTree.nodes(for: entries, grouped: true, foldersFirst: false, scope: "branches")

        #expect(nodes.map(\.name) == ["a", "feature", "main", "solo"])
        #expect(nodes.map(\.isFolder) == [false, true, false, true])

        let feature = nodes[1]
        #expect(feature.id.value == "branches|folder|feature")
        #expect(feature.children.map(\.name) == ["x", "sub"])
        #expect(feature.children[1].id.value == "branches|folder|feature/sub")
        #expect(feature.children[1].children.first?.reference?.id == "refs/heads/feature/sub/y")
        #expect(nodes[3].children.map(\.name) == ["only"])

        // 文件夹置前时每一级都把文件夹排在引用前面
        let foldersFirst = SidebarRefTree.nodes(for: entries, grouped: true, foldersFirst: true, scope: "branches")
        #expect(foldersFirst.map(\.name) == ["feature", "solo", "a", "main"])
        #expect(foldersFirst[0].children.map(\.name) == ["sub", "x"])

        // 不折叠时每条引用显示完整名，没有文件夹
        let flat = SidebarRefTree.nodes(for: entries, grouped: false, foldersFirst: true, scope: "branches")
        #expect(flat.map(\.name) == ["a", "feature/x", "feature/sub/y", "main", "solo/only"])
        #expect(SidebarRefTree.folderIDs(in: flat).isEmpty)

        #expect(
            SidebarRefTree.folderIDs(in: nodes).map(\.value).sorted()
                == ["branches|folder|feature", "branches|folder|feature/sub", "branches|folder|solo"]
        )

        // 远端名含斜杠：按最长前缀归属
        let snapshot = ReferenceSnapshot(
            references: [
                reference("refs/remotes/team/HEAD", symbolicTarget: "refs/remotes/team/main"),
                reference("refs/remotes/team/main"),
                reference("refs/remotes/team/origin/feature/x"),
                reference("refs/remotes/team/origin/main"),
            ],
            remotes: [RepositoryRemote(name: "team"), RepositoryRemote(name: "team/origin")]
        )

        let team = SidebarRefTree.remoteEntries(
            of: RepositoryRemote(name: "team"),
            in: snapshot,
            filter: "",
            limit: 0,
            including: []
        )
        #expect(team.map(\.name) == ["main"])

        let nested = SidebarRefTree.remoteEntries(
            of: RepositoryRemote(name: "team/origin"),
            in: snapshot,
            filter: "",
            limit: 0,
            including: []
        )
        #expect(nested.map(\.name) == ["main", "feature/x"])

        let remoteNodes = SidebarRefTree.nodes(
            for: nested,
            grouped: true,
            foldersFirst: true,
            scope: "remote|team/origin"
        )
        #expect(remoteNodes.first?.id.value == "remote|team/origin|folder|feature")
        #expect(remoteNodes.first?.children.first?.reference?.id == "refs/remotes/team/origin/feature/x")
    }

    /// 分支的公共顺序：main、master、trunk、dev、develop、next 依次在前，当前分支不提前；
    /// 其余比较整个名字：不分大小写，数字按数值，标点按码位（`-` `.` `/` `_` 依次），带变音符号的字母排在原字母旁边。
    /// 不置前时文件夹出现在它第一个子项的位置，所以 `sub-x` 在文件夹 `sub` 之前；置前时文件夹排在最前。
    /// 远端分支去掉远端名后同样排序，标签只按名字。
    /// 一组混合的引用里，本地分支、各远端的远端分支与标签各自成组，组的先后保持输入里第一次出现的位置。
    @Test("引用的公共顺序")
    func referenceOrder() {
        let names = [
            "zeta", "next", "feature/b", "develop", "Alpha", "main",
            "dev", "feature/a", "trunk", "master", "beta",
            "item10", "item2", "release/1.10", "release/1.9", "fix_a", "fix.a",
            "fix-a", "sub/y", "sub-x", "élan", "Gamma", "delta",
        ]

        let branches = names.map { reference("refs/heads/" + $0) }
        let entries = SidebarRefTree.branchEntries(branches, filter: "")

        #expect(
            entries.map(\.name) == [
                "main", "master", "trunk", "dev", "develop", "next",
                "Alpha", "beta", "delta", "élan", "feature/a", "feature/b",
                "fix-a", "fix.a", "fix_a", "Gamma", "item2", "item10",
                "release/1.9", "release/1.10", "sub-x", "sub/y", "zeta",
            ]
        )

        // 文件夹不置前时出现在第一个子项的位置，置前时排在最前
        let interleaved = SidebarRefTree.nodes(for: entries, grouped: true, foldersFirst: false, scope: "branches")
        let foldersFirst = SidebarRefTree.nodes(for: entries, grouped: true, foldersFirst: true, scope: "branches")

        #expect(
            interleaved.map(\.name) == [
                "main", "master", "trunk", "dev", "develop", "next",
                "Alpha", "beta", "delta", "élan", "feature",
                "fix-a", "fix.a", "fix_a", "Gamma", "item2", "item10",
                "release", "sub-x", "sub", "zeta",
            ]
        )
        #expect(foldersFirst.map(\.name).first == "feature")

        // 远端分支去掉远端名后比较，优先名同样在前
        let snapshot = ReferenceSnapshot(
            references: [
                reference("refs/remotes/origin/feature"),
                reference("refs/remotes/origin/HEAD", symbolicTarget: "refs/remotes/origin/main"),
                reference("refs/remotes/origin/master"),
                reference("refs/remotes/origin/main"),
            ],
            remotes: [RepositoryRemote(name: "origin")]
        )

        let remote = SidebarRefTree.remoteEntries(
            of: RepositoryRemote(name: "origin"),
            in: snapshot,
            filter: "",
            limit: 0,
            including: []
        )
        #expect(remote.map(\.name) == ["main", "master", "feature"])

        // 混合的引用按组排列，标签里的 main 不按优先名提前
        let mixed = [
            "refs/heads/feature",
            "refs/remotes/origin/feature",
            "refs/heads/main",
            "refs/tags/v1",
            "refs/remotes/origin/main",
            "refs/tags/alpha",
            "refs/tags/main",
        ]

        let sorted = ReferenceOrder.sorted(mixed.map { reference($0) }, in: snapshot)

        #expect(
            sorted.map(\.id) == [
                "refs/heads/main",
                "refs/heads/feature",
                "refs/remotes/origin/main",
                "refs/remotes/origin/feature",
                "refs/tags/alpha",
                "refs/tags/main",
                "refs/tags/v1",
            ]
        )
    }

    /// 过滤按字符顺序匹配，不区分大小写与变音符号；空文字匹配一切。
    @Test("模糊过滤")
    func filtering() {
        #expect(SidebarRefTree.matches("feature/login", filter: "ftlg"))
        #expect(SidebarRefTree.matches("feature/login", filter: "LOGIN"))
        #expect(SidebarRefTree.matches("release/café", filter: "cafe"))
        #expect(SidebarRefTree.matches("功能/登录", filter: "登录"))
        #expect(SidebarRefTree.matches("main", filter: ""))
        #expect(!SidebarRefTree.matches("feature/login", filter: "gol"))
        #expect(!SidebarRefTree.matches("main", filter: "mainline"))

        let branches = ["refs/heads/feature/login", "refs/heads/main"].map { reference($0) }
        #expect(SidebarRefTree.branchEntries(branches, filter: "flog").map(\.name) == ["feature/login"])
        #expect(SidebarRefTree.branchEntries(branches, filter: "").count == 2)
    }

    /// 数量限制按时间取最新的若干个，选中的引用总会留下，结果保持原有顺序；时间相同时按引用名决定。
    /// 普通标签按名称排序时数字按数值，标点按码位；数量限制先取最新的，再排序。
    @Test("只显示最新的若干个，标签的排序")
    func newest() {
        let references = [
            reference("refs/remotes/origin/a", date: Date(timeIntervalSince1970: 100)),
            reference("refs/remotes/origin/b", date: Date(timeIntervalSince1970: 400)),
            reference("refs/remotes/origin/c", date: nil),
            reference("refs/remotes/origin/d", date: Date(timeIntervalSince1970: 400)),
        ]

        let ids = { (refs: [RepositoryReference]) in refs.map(\.id) }
        #expect(ids(SidebarRefTree.newest(references, limit: 2, including: [])) == [
            "refs/remotes/origin/b",
            "refs/remotes/origin/d",
        ])
        #expect(ids(SidebarRefTree.newest(references, limit: 1, including: [])) == ["refs/remotes/origin/b"])
        #expect(ids(SidebarRefTree.newest(references, limit: 0, including: [])) == ids(references))
        #expect(ids(SidebarRefTree.newest(references, limit: 10, including: [])) == ids(references))

        // 选中的旧引用补进结果
        #expect(
            ids(SidebarRefTree.newest(references, limit: 1, including: ["refs/remotes/origin/c"]))
                == ["refs/remotes/origin/b", "refs/remotes/origin/c"]
        )

        // 过滤时不受数量限制
        let snapshot = ReferenceSnapshot(references: references, remotes: [RepositoryRemote(name: "origin")])
        let filtered = SidebarRefTree.remoteEntries(
            of: RepositoryRemote(name: "origin"),
            in: snapshot,
            filter: "a",
            limit: 1,
            including: []
        )
        #expect(filtered.map(\.name) == ["a"])

        // 标签按名称排序时数字按数值，标点按码位
        let tags = ReferenceSnapshot(
            references: [
                reference("refs/heads/main"),
                reference("refs/tags/v1.10", date: Date(timeIntervalSince1970: 300)),
                reference("refs/tags/v1.9", date: Date(timeIntervalSince1970: 200)),
                reference("refs/tags/v1.2", date: Date(timeIntervalSince1970: 100)),
                reference("refs/tags/release/v2", date: Date(timeIntervalSince1970: 400)),
                reference("refs/tags/t_a", date: Date(timeIntervalSince1970: 30)),
                reference("refs/tags/t.a", date: Date(timeIntervalSince1970: 20)),
                reference("refs/tags/t-a", date: Date(timeIntervalSince1970: 10)),
            ],
            remotes: []
        )

        let ascending = SidebarRefTree.tagEntries(
            in: tags,
            filter: "",
            limit: 0,
            including: [],
            order: .nameAscending
        )
        #expect(ascending.map(\.name) == ["release/v2", "t-a", "t.a", "t_a", "v1.2", "v1.9", "v1.10"])

        // 数量限制先取最新的，再排序
        let newestTags = SidebarRefTree.tagEntries(
            in: tags,
            filter: "",
            limit: 2,
            including: [],
            order: .nameDescending
        )
        #expect(newestTags.map(\.name) == ["v1.10", "release/v2"])

        // 过滤标签时同样不受数量限制
        let filteredTags = SidebarRefTree.tagEntries(
            in: tags,
            filter: "v19",
            limit: 1,
            including: [],
            order: .nameAscending
        )
        #expect(filteredTags.map(\.name) == ["v1.9"])
    }

    /// 相同版本的预发布标签在升序时排在正式版前面，使用文件夹时顺序也一致。
    @Test("侧边栏的预发布与正式版标签排序")
    func tagVersionOrder() {
        let names = [
            "v1.2.0", "v1.2.0-beta.10", "v1.1.9", "v1.2.0-alpha.1", "v1.2.0-beta.2", "v1.10.0",
            "release/2.0.0", "release/2.0.0-rc.1", "nightly2", "nightly10",
        ]

        let snapshot = ReferenceSnapshot(references: names.map { reference("refs/tags/" + $0) }, remotes: [])

        let ascending = SidebarRefTree.tagEntries(
            in: snapshot,
            filter: "",
            limit: 0,
            including: [],
            order: .nameAscending
        )

        #expect(ascending.map(\.name) == [
            "nightly2", "nightly10", "release/2.0.0-rc.1", "release/2.0.0", "v1.1.9", "v1.2.0-alpha.1",
            "v1.2.0-beta.2", "v1.2.0-beta.10", "v1.2.0", "v1.10.0",
        ])

        let descending = SidebarRefTree.tagEntries(
            in: snapshot,
            filter: "",
            limit: 0,
            including: [],
            order: .nameDescending
        )

        #expect(descending.map(\.name) == ascending.reversed().map(\.name))

        // 折叠时使用最后一段名称显示，文件夹内仍按版本顺序排
        let grouped = SidebarRefTree.nodes(for: ascending, grouped: true, foldersFirst: false, scope: "tags")
        #expect(grouped.first { $0.name == "release" }?.children.map(\.name) == ["2.0.0-rc.1", "2.0.0"])
    }
}

// MARK: - Helpers

extension SidebarTreeTests {
    /// 显示名即分支名的本地分支条目。
    private func entry(_ name: String) -> SidebarRefTree.Entry {
        SidebarRefTree.Entry(reference: reference("refs/heads/" + name), name: name)
    }

    /// 指向同一个提交的引用。
    private func reference(_ id: String, symbolicTarget: String? = nil, date: Date? = nil) -> RepositoryReference {
        RepositoryReference(
            id: id,
            objectID: String(repeating: "b", count: 64),
            objectType: "commit",
            upstream: nil,
            upstreamRemote: nil,
            upstreamBranch: nil,
            symbolicTarget: symbolicTarget,
            date: date
        )
    }
}
