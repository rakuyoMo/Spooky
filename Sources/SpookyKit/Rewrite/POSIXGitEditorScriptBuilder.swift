import SpookyDomain

// MARK: - POSIXGitEditorScriptBuilder

/// 使用 POSIX `awk` 与 `printf` 为交互式变基生成内联编辑脚本。
struct POSIXGitEditorScriptBuilder: GitEditorScriptBuilder {
    /// 核对 Git 生成的 todo 提交序列并覆写为计划指令；不一致时写标记到标准错误并以 1 退出。
    func sequenceEditor(
        expected: [String],
        instructions: [RebaseInstruction],
        ordered: Bool,
        marker: String
    ) -> String {
        let program = [
            #"BEGIN { n = split(e, x, " ") }"#,
            #"/^[[:space:]]*(#|$)/ { next }"#,
            #"{ h = ($2 ~ /^-/) ? $3 : $2; c++; m = 0"#,
            #"for (k = 1; k <= n; k++) if (!u[k] && (!o || k == c) && length(h) >= 4 && index(x[k], h) == 1) { u[k] = 1; m = 1; break }"#,
            #"if (!m) f = 1 }"#,
            #"END { exit (f || c != n) }"#,
        ]
        .joined(separator: "\n")

        let check = "awk -v o=\(ordered ? 1 : 0) -v e='\(expected.joined(separator: " "))' '\(program)' \"$1\""
        let failure = "{ echo '\(marker)' >&2; return 1; }"
        let lines = instructions.map { GitRunner.shellQuoted($0.line) }.joined(separator: " ")
        let write = instructions.isEmpty ? "" : "; printf '%s\\n' \(lines) > \"$1\""

        return "spooky_todo() { \(check) || \(failure)\(write); }; spooky_todo"
    }

    /// 改信息时把文件整份换成新信息；其余步骤沿用 Git 准备好的信息，不打开编辑器。
    func messageEditor(for message: String?) -> String {
        if let message {
            return "printf '%s' " + GitRunner.shellQuoted(message) + " >"
        }

        return ":"
    }
}
