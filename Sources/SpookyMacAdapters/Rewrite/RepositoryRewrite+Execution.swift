import Foundation
import SpookyDomain

// MARK: - Execution

extension RepositoryRewrite {
    /// 交互式变基的完整参数：通过平台脚本构建器生成序列编辑器与信息编辑器，并固定会改变 todo 形态的配置。
    static func rebaseArguments(
        _ plan: RewritePlan,
        skipHooks: Bool,
        editorBuilder: any GitEditorScriptBuilder = POSIXGitEditorScriptBuilder()
    ) -> [String] {
        plan.rebaseArguments(skipHooks: skipHooks, editorBuilder: editorBuilder)
    }

    /// 解析 `for-each-ref` 的四个 NUL 分隔字段：引用名、上游、符号引用的目标与是否为当前分支。
    static func parseContainingReferences(_ output: Data) throws -> [ContainingReference] {
        try String(decoding: output, as: UTF8.self)
            .split(separator: "\n")
            .map { line in
                let fields = line.split(separator: "\0", omittingEmptySubsequences: false).map(String.init)

                guard fields.count == 4, fields[0].hasPrefix("refs/") else {
                    throw RepositoryReadError.malformedOutput("for-each-ref")
                }

                return ContainingReference(
                    name: fields[0],
                    upstream: fields[1],
                    isSymbolic: !fields[2].isEmpty,
                    isHead: fields[3] == "*"
                )
            }
    }

    /// 范围里已在上游与已并入其它分支的提交：先列出包含最旧提交的分支，再分别求出范围里它们够不到的提交。
    func impact(of range: [HistoryCommit], base: String?) async throws -> (pushed: Set<String>, merged: Set<String>) {
        guard let oldest = range.first else {
            return ([], [])
        }

        let output = try await runner.run([
            "for-each-ref", "--format=%(refname)%00%(upstream)%00%(symref)%00%(HEAD)",
            "--contains", oldest.id, "refs/heads", "refs/remotes",
        ])
        let references = try Self.parseContainingReferences(output)
        let current = references.first { $0.isHead }
        let upstream = current.flatMap { head in references.first { $0.name == head.upstream }?.name }

        // 远端的 HEAD 只是指向某个远端分支的符号引用，不单独计算
        let others = references
            .filter { !$0.isSymbolic && $0.name != current?.name && $0.name != upstream }
            .map(\.name)

        let ids = Set(range.map(\.id))
        var pushed: Set<String> = []
        var merged: Set<String> = []

        if let upstream {
            pushed = ids.subtracting(try await unreachable(from: [upstream], base: base))
        }

        if !others.isEmpty {
            merged = ids.subtracting(try await unreachable(from: others, base: base))
        }

        return (pushed, merged)
    }

    /// 停在 edit 上之后撤下这个提交，让它的改动回到工作区；没有停在 edit 上时不做任何事。
    func reopenEditedCommit() async throws {
        let state = try await WorkingCopyOperations(runner: runner).stateFiles(["rebase-merge/amend"])

        guard state["rebase-merge/amend"] != nil else {
            return
        }

        _ = try await runner.run(["reset", "-q", "HEAD^", "--"])
    }
}

// MARK: - Private

extension RepositoryRewrite {
    /// 范围里从这些引用够不到的提交；修订经标准输入传入，分支再多也不受参数长度限制。
    private func unreachable(from references: [String], base: String?) async throws -> Set<String> {
        let revisions = ["HEAD"] + (base.map { ["^" + $0] } ?? []) + references.map { "^" + $0 }
        let output = try await runner.run(["rev-list", "--stdin"], input: Data((revisions.joined(separator: "\n") + "\n").utf8))

        return Set(String(decoding: output, as: UTF8.self).split(separator: "\n").map(String.init))
    }
}
