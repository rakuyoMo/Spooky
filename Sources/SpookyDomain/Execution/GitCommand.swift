/// 从 Git 参数中识别命令，并按实际子命令判断读写属性。
package enum GitCommand {
    /// 只读查询可越过写队列；merge-tree 会创建对象，仍按写操作调度。
    package static func isReadOnly(_ arguments: [String]) -> Bool {
        guard let index = commandIndex(in: arguments) else { return false }

        let command = arguments[index]
        var options = arguments.dropFirst(index + 1)

        if command == "config" {
            // 读全局配置时先写作用域与 --includes，其后的查询与读仓库配置相同。
            if options.starts(with: ["--global", "--includes"]) {
                options = options.dropFirst(2)
            }

            // 读取 .gitmodules 里登记的子模块同样只是查询
            let submodules = options.count == 5
                && options.prefix(4).elementsEqual(["-z", "--file", ".gitmodules", "--get-regexp"])

            // 把布尔值或路径值规范化后的按正则读取
            let normalizedTyped = options.count == 4
                && (
                    options.prefix(3).elementsEqual(["-z", "--type=bool-or-str", "--get-regexp"])
                        || options.prefix(3).elementsEqual(["-z", "--type=path", "--get-regexp"])
                )

            // 合并后的配置与只看仓库本地配置的两种按正则读取
            return submodules
                || normalizedTyped
                || (options.prefix(2).elementsEqual(["-z", "--get-regexp"]) && options.count == 3)
                || (options.prefix(3).elementsEqual(["-z", "--local", "--get-regexp"]) && options.count == 4)
        }

        // 只读出当前分支名；其余 branch 用法会新建、改名或删除分支。
        if command == "branch" {
            return options.elementsEqual(["--show-current"])
        }

        // 只读出远端地址；其余 remote 子命令会改动远端配置
        if command == "remote" {
            return options.first == "get-url"
        }

        // 只有列出工作树是读取，其余 worktree 子命令都会改动仓库
        if command == "worktree" {
            return options.first == "list"
        }

        // 子模块状态经 submodule--helper 读取，是查询；submodule 的子命令会克隆、检出或改配置，按写操作调度
        if command == "submodule--helper" {
            return options.first == "status"
        }

        // 只有读出 Git LFS 的版本是查询，其余 lfs 子命令会改配置、钩子、.gitattributes 或对象
        if command == "lfs" {
            return options.elementsEqual(["version"])
        }

        // git-svn 的 dry-run 也会刷新索引，只有版本探测不触碰仓库。
        if command == "svn" {
            return options.elementsEqual(["--version"])
        }

        // 只计算对象哈希不写入对象库；带 -w 的写入仍走写队列。
        if command == "hash-object" {
            return !options.contains("-w")
        }

        // 只有列出与查看储藏是读取；不带子命令的 stash 等同 push，与其余子命令一样会写入。
        if command == "stash" {
            return options.first.map { ["list", "show"].contains($0) } ?? false
        }

        // 补丁只输出到标准输出时是读取；不带 --stdout 时 Git 会把补丁文件写进工作区等目录
        if command == "format-patch" {
            return options.contains("--stdout")
        }

        return [
            "status", "rev-parse", "rev-list", "merge-base", "check-ref-format",
            "show", "log", "ls-files", "for-each-ref", "diff", "var", "cat-file", "--version",
            "ls-tree", "blame", "shortlog", "archive", "verify-tag", "diff-tree", "ls-remote",
        ]
        .contains(command)
    }

    /// 跳过受支持的全局参数，供调度和认证判断真正的子命令。
    package static func command(in arguments: [String]) -> String? {
        commandIndex(in: arguments).map { arguments[$0] }
    }

    /// 真正的子命令所在的位置；跳过路径规格开关、`-c <键=值>` 与在子模块里执行的 `-C <路径>`。
    private static func commandIndex(in arguments: [String]) -> Int? {
        var index = 0

        // 全局配置与工作目录只改变查询方式，读写属性由真正的子命令决定。
        while index < arguments.count {
            if ["--literal-pathspecs", "--no-literal-pathspecs"].contains(arguments[index]) {
                index += 1
            } else if ["-c", "-C"].contains(arguments[index]), index + 1 < arguments.count {
                index += 2
            } else {
                break
            }
        }

        return index < arguments.count ? index : nil
    }
}
