import Foundation
import Subprocess
import Testing

@testable import SpookyMacAdapters

/// 真实 Git 验证文件历史、Blame 与原文的命令、解析和 Unicode 路径。
struct RepositoryFileViewsTests {
    /// 文件名同时含有中文、空格、制表符、换行、引号、反斜杠与通配符。
    private static let path = "目录 [*]/你好 \t\n'\\.txt"

    /// macOS 上的 Git 默认把命令行路径转成 NFC，树中以 NFD 存储的文件也必须能查到历史、Blame、原文与补丁；
    /// 规范等价的目录可定位，但文件选择器仍然只返回文件。
    @Test("NFD 文件名与目录的历史、Blame、原文与补丁")
    func decomposedPaths() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let runner = fixture.runner
        let decomposed = "caf\u{65}\u{301}/n\u{303}o.txt"
        let composed = decomposed.precomposedStringWithCanonicalMapping
        #expect(Array(decomposed.utf8) != Array(composed.utf8))

        // 直接把 NFD 路径写进索引，模拟在 Linux 上提交、或关闭 precomposeunicode 时加入的文件
        for (index, content) in ["one\n", "one\ntwo\n"].enumerated() {
            let blob = try await runner.run(["hash-object", "-w", "--stdin"], input: Data(content.utf8))
            let id = String(decoding: blob, as: UTF8.self).trimmingCharacters(in: .newlines)
            _ = try await runner.run(
                ["update-index", "--add", "-z", "--index-info"],
                input: Data("100644 blob \(id)\t\(decomposed)\0".utf8)
            )

            // 工作区里没有这个文件，直接提交索引，不能先把工作区的状态加入索引
            _ = try await runner.run(["commit", "-q", "-m", "版本 \(index)"])
        }

        let views = RepositoryFileViews(runner: runner)
        let head = try await RepositoryReferences(runner: runner).resolve("HEAD")

        // 按 NFC 请求时找到树中存储的 NFD 形式，后续查询都使用它
        let entry = try #require(try await views.storedEntry(for: composed, in: head))
        #expect(Array(entry.path.utf8) == Array(decomposed.utf8))
        #expect(try await views.contents(of: entry) == Data("one\ntwo\n".utf8))
        #expect(try await views.page(of: entry.path, from: head).commits.count == 2)
        #expect(try await views.blame(entry.path, at: head).lines == ["one", "two"])

        let diff = try await views.diff(of: entry.path, in: head)
        #expect(!(diff.diff?.files.first?.hunks.isEmpty ?? true))

        // 按 NFC 请求的目录同样找到 NFD 形式，文件列表里没有目录
        let directory = try #require(try await views.storedEntry(for: "café", in: head))
        #expect(directory.isDirectory)
        #expect(Array(directory.path.utf8) == Array("cafe\u{301}".utf8))
        #expect(try await views.files(in: head).allSatisfy { !$0.isDirectory })

        // 提交详情的补丁使用变更集给出的原样路径，同样不被转成 NFC
        let change = try #require(try await RepositoryHistory(runner: runner).changes(in: head).first)
        let commitDiff = try await RepositoryHistory(runner: runner).diff(in: head, file: change)
        #expect(!(commitDiff.diff?.files.first?.hunks.isEmpty ?? true))
    }

    /// 输出错位时拒绝显示不完整的结果，不能把残缺的追溯当成文件原文；
    /// 文件视图的查询都不写入仓库，可以与写操作并行，不占用仓库写队列。
    @Test("Blame、ls-tree 与 shortlog 的格式错误，查询登记为只读")
    func malformedOutput() throws {
        let hash = String(repeating: "a", count: 40)
        let metadata = [
            "author A", "author-mail <a@e>", "author-time 1", "author-tz +0000",
            "committer C", "committer-mail <c@e>", "committer-time 2", "committer-tz +0000", "summary s",
        ]
        .joined(separator: "\n")

        // 完整的一段可以解析，元信息里的邮箱去掉尖括号
        let valid = try FileBlame.parse(Data("\(hash) 1 1 1\n\(metadata)\n\tline\n".utf8))
        #expect(valid.commits[hash]?.authorEmail == "a@e")
        #expect(valid.lines == ["line"])
        #expect(try FileBlame.parse(Data()).lines.isEmpty)

        let broken = [
            "zz 1 1 1\n\(metadata)\n\tline\n",
            "\(hash) 1 1 1\n\(metadata)\n",
            "\(hash) 1 1 1\nauthor A\n\tline\n",
            "\(hash) 1 1 2\n\(metadata)\n\tline\n",
            "\(hash) 1 2 1\n\(metadata)\n\tline\n",
            "\(hash) 1 1 1\n\(metadata)\n\tline",
            "\tline\n",
        ]

        for output in broken {
            #expect(throws: RepositoryReadError.malformedOutput("blame")) {
                try FileBlame.parse(Data(output.utf8))
            }
        }

        // 树条目要有六位八进制模式、已知类型、合法哈希与制表符后的路径
        let entry = "100644 blob \(hash)\tdir/a\tb.txt\0"
        #expect(try TreeEntry.parse(Data(entry.utf8)).first?.path == "dir/a\tb.txt")

        for output in [
            "100644 blob \(hash)\tpath",
            "10064 blob \(hash)\tpath\0",
            "100644 tree \(hash)\tpath\0",
            "100644 blob \(hash) path\0",
        ] {
            #expect(throws: RepositoryReadError.malformedOutput("ls-tree")) {
                try TreeEntry.parse(Data(output.utf8))
            }
        }

        // 姓名可以含有尖括号，邮箱取行尾的最后一对
        let contributors = try FileContributor.parse(Data("     2\tLi <x> Lei <l@e>\n     1\tBob <>\n".utf8))
        #expect(contributors == [
            FileContributor(name: "Li <x> Lei", email: "l@e", commitCount: 2),
            FileContributor(name: "Bob", email: "", commitCount: 1),
        ])

        for output in ["two\tName <e>\n", "     2 Name <e>\n", "     2\tName\n"] {
            #expect(throws: RepositoryReadError.malformedOutput("shortlog")) {
                try FileContributor.parse(Data(output.utf8))
            }
        }

        // 整个仓库的贡献者：同名不同邮箱各算一人，Unicode 姓名原样保留，按第一次出现的顺序累计提交数
        let people = "李 雷\0li@e\0Zoë\0z@e\0李 雷\0lei@e\0Zoë\0z@e\0李 雷\0li@e\0李 雷\0li@e\0"
        let everyone = try RepositoryContributors.parse(Data(people.utf8))

        #expect(everyone.authors == [
            FileContributor(name: "李 雷", email: "li@e", commitCount: 2),
            FileContributor(name: "李 雷", email: "lei@e", commitCount: 1),
        ])
        #expect(everyone.committers.map(\.name) == ["Zoë", "李 雷"])
        #expect(try RepositoryContributors.parse(Data()) == RepositoryContributors())

        #expect(throws: RepositoryReadError.malformedOutput("log")) {
            try RepositoryContributors.parse(Data("a\0b\0c\0".utf8))
        }

        // 三种查询都登记为只读
        #expect(GitCommand.isReadOnly(RepositoryFileViews.storedPathOptions + ["blame", "--porcelain"]))
        #expect(GitCommand.isReadOnly(["ls-tree", "-r", "-z"]))
        #expect(GitCommand.isReadOnly(RepositoryHistory.logOptions + ["shortlog", "-n", "-s"]))
    }

}
