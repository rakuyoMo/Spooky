import SpookyDomain
/// 交给 Spooky 回答凭据的 HTTPS 地址前缀，如已登录账号的实例与手动关联的远端。
///
/// 这些地址上 Git 的凭据助手只有包装器的 `credential` 入口，由 App 经回调中继用账号的令牌回答，回答不了时 Git 再问 askpass；
/// 用户自己的凭据助手（如 osxkeychain）不参与这些地址，令牌不会被它们存走。
enum GitCredentialScopes {
    /// 每个前缀的三项配置，顺序固定：先清空这个前缀上已有的助手，再加上包装器，最后让 Git 把地址的路径交给助手与 askpass。
    ///
    /// - Parameter callback: 按 shell 转义过的包装器路径；以 `!` 开头的助手由 Git 交给 shell 执行。
    static func options(for scopes: [String], callback: String) -> [String] {
        // `-c` 在第一个 “=” 处分开键与值，含 “=” 的前缀会让 Git 读到无效的键，所有命令都会失败
        let prefixes = scopes.filter { !$0.contains("=") && !$0.contains(where: \.isNewline) }

        return prefixes.flatMap { prefix in
            [
                "-c", "credential.\(prefix).helper=",
                "-c", "credential.\(prefix).helper=!\(callback) credential",
                "-c", "credential.\(prefix).useHttpPath=true",
            ]
        }
    }
}
