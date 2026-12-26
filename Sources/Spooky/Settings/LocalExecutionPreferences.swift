import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters

// MARK: - CustomEnvironmentVariable

/// Environment 页里用户保存的一个自定义变量。
struct CustomEnvironmentVariable: Identifiable, Equatable {
    /// 表格行的身份，只在内存里使用。
    let id = UUID()

    /// 变量名。
    var name: String

    /// 变量的值。
    var value: String
}

// MARK: - LocalExecutionPreferences

/// 本机执行 Git 与 SSH 的偏好：登录 shell 的环境、自定义变量、SSH agent 与 Git 程序。
///
/// 偏好变化后立即组装成 ``LocalExecutionSettings`` 交给核心库，下一条本机命令即使用新的设置；
/// 登录 shell 的变量只在内存里，每次启动 App 重新读取。
@MainActor
@Observable
final class LocalExecutionPreferences {
    /// 读取登录 shell 环境的进度。
    enum LoginShellState: Equatable {
        /// 没有开启，或还没有读过。
        case idle

        /// 正在等 shell 结束。
        case reading

        /// 已读到变量。
        case loaded

        /// shell 无法启动、超时或输出无法识别。
        case failed
    }

    /// 是否读取登录 shell 环境的偏好键。
    static let loginShellKey = "loginShellEnvironment"

    /// 自定义变量的偏好键：按表格顺序保存的 `[名称, 值]` 列表。
    static let customVariablesKey = "customEnvironmentVariables"

    /// 所选 SSH agent 的偏好键，保存 ``SSHAgent`` 的 `rawValue`。
    static let sshAgentKey = "sshAgent"

    /// 本机 Git 程序路径的偏好键。
    static let gitExecutableKey = "gitExecutable"

    /// 是否读取登录 shell 环境；没有改过这项设置时为真。
    private(set) var usesLoginShell: Bool

    /// 最近一次从登录 shell 读到的变量。
    private(set) var loginShellVariables: [String: String] = [:]

    /// 读取登录 shell 环境的进度。
    private(set) var loginShellState = LoginShellState.idle

    /// 已保存的自定义变量，按表格顺序；同名时后面的生效。
    private(set) var customVariables: [CustomEnvironmentVariable]

    /// 所选的 SSH agent。
    private(set) var sshAgent: SSHAgent

    /// 所选的 agent 是否在运行；nil 表示正在检查。
    private(set) var sshAgentRunning: Bool? = nil

    /// 本机仓库使用的 Git 程序。
    private(set) var gitExecutable: String

    /// 交给核心库的设置：登录 shell 的变量只在开启时带上；系统 agent 的 socket 先取自定义变量里的，再取开启时登录 shell 里的。
    var settings: LocalExecutionSettings {
        let loginShell = usesLoginShell ? loginShellVariables : [:]
        let custom = Dictionary(customVariables.map { ($0.name, $0.value) }) { $1 }

        return LocalExecutionSettings(
            gitExecutable: gitExecutable,
            loginShellVariables: loginShell,
            customVariables: custom,
            sshAuthSocket: sshAgent.socket(customVariables: custom, loginShellVariables: loginShell)
        )
    }

    /// 记录偏好的持久化端口，测试可注入内存实现或独立域。
    @ObservationIgnored
    private let persistence: any PersistencePort

    /// 读取登录 shell 环境的方式，测试换成固定的变量。
    @ObservationIgnored
    private let readLoginShell: @Sendable () async throws -> [String: String]

    /// 把设置交给核心库；测试只记录设置，不改动全局。
    @ObservationIgnored
    private let apply: @MainActor (LocalExecutionSettings) -> Void

    /// 正在进行的登录 shell 读取。
    @ObservationIgnored
    private var loginShellTask: Task<Void, Never>?

    /// 正在进行的 agent 检查。
    @ObservationIgnored
    private var agentTask: Task<Void, Never>?

    /// 从持久化端口读出保存的设置。
    ///
    /// - Parameters:
    ///   - persistence: 记录偏好的持久化端口。
    ///   - readLoginShell: 读取登录 shell 环境的方式。
    ///   - apply: 把设置交给核心库的方式。
    init(
        persistence: any PersistencePort,
        readLoginShell: @escaping @Sendable () async throws -> [String: String] = { try await LoginShellEnvironment.read() },
        apply: @escaping @MainActor (LocalExecutionSettings) -> Void = { _ in }
    ) {
        self.persistence = persistence
        self.readLoginShell = readLoginShell
        self.apply = apply

        // 没有改过这项设置时默认读取登录 shell 环境
        usesLoginShell = persistence.bool(forKey: Self.loginShellKey) ?? true
        sshAgent = persistence.string(forKey: Self.sshAgentKey).flatMap(SSHAgent.init(rawValue:)) ?? .system
        gitExecutable = persistence.string(forKey: Self.gitExecutableKey) ?? LocalExecutionSettings.defaultGitExecutable

        customVariables = (persistence.stringPairs(forKey: Self.customVariablesKey) ?? [])
            .filter { $0.count == 2 }
            .map { CustomEnvironmentVariable(name: $0[0], value: $0[1]) }
    }

    /// App 启动时交出保存的设置，按需读取登录 shell 环境，并检查所选的 agent。
    func start() {
        apply(settings)

        if usesLoginShell {
            reloadLoginShell()
        }

        checkSSHAgent()
    }

    /// 偏好重置或清空后从持久化端口重新读取本机执行环境设置并立即同步到核心库。
    func reload() {
        usesLoginShell = persistence.bool(forKey: Self.loginShellKey) ?? true
        sshAgent = persistence.string(forKey: Self.sshAgentKey).flatMap(SSHAgent.init(rawValue:)) ?? .system
        gitExecutable = persistence.string(forKey: Self.gitExecutableKey) ?? LocalExecutionSettings.defaultGitExecutable

        customVariables = (persistence.stringPairs(forKey: Self.customVariablesKey) ?? [])
            .filter { $0.count == 2 }
            .map { CustomEnvironmentVariable(name: $0[0], value: $0[1]) }

        if usesLoginShell {
            reloadLoginShell()
        } else {
            loginShellTask?.cancel()
            loginShellState = .idle
        }

        apply(settings)
        checkSSHAgent()
    }

    /// 开启或关闭读取登录 shell 环境；开启时立即读取，关闭后本机 Git 不再带上这些变量，系统 agent 也不再取其中的 socket。
    func setUsesLoginShell(_ enabled: Bool) {
        usesLoginShell = enabled
        persistence.set(enabled, forKey: Self.loginShellKey)

        if enabled {
            reloadLoginShell()
        } else {
            loginShellTask?.cancel()
            loginShellState = .idle
        }

        apply(settings)

        // 系统 agent 的 socket 随登录 shell 的变量变化
        checkSSHAgent()
    }

    /// 保存自定义变量，下一条本机 Git 命令即使用它们；名称不合法的条目保留在表格里，但不交给 Git。
    func saveCustomVariables(_ variables: [CustomEnvironmentVariable]) {
        guard variables != customVariables else { return }

        customVariables = variables
        persistence.set(variables.map { [$0.name, $0.value] }, forKey: Self.customVariablesKey)
        apply(settings)

        // 自定义的 SSH_AUTH_SOCK 会改变系统 agent 的 socket
        checkSSHAgent()
    }

    /// 选择 SSH agent 并检查它是否在运行。
    func selectSSHAgent(_ agent: SSHAgent) {
        sshAgent = agent
        persistence.set(agent.rawValue, forKey: Self.sshAgentKey)
        apply(settings)
        checkSSHAgent()
    }

    /// 选择本机仓库使用的 Git 程序；调用方先确认它的版本满足要求。
    func selectGitExecutable(_ path: String) {
        gitExecutable = path
        persistence.set(path, forKey: Self.gitExecutableKey)
        apply(settings)
    }

    // MARK: 读取与检查

    /// 重新读取登录 shell 环境，读完后交给核心库，并按新的 socket 检查 agent；仍在读的上一次读取作废。
    private func reloadLoginShell() {
        loginShellTask?.cancel()
        loginShellState = .reading

        loginShellTask = Task { [readLoginShell] in
            do {
                let variables = try await readLoginShell()

                guard !Task.isCancelled else { return }

                loginShellVariables = variables
                loginShellState = .loaded
                apply(settings)
                checkSSHAgent()
            } catch {
                guard !Task.isCancelled else { return }

                // 失败时保留上一次读到的变量，表格下方说明这次没有读到；原因已由核心库记入日志。
                loginShellState = .failed
            }
        }
    }

    /// 检查所选的 agent 是否在运行，供 SSH Agent 一行显示警告；检查的是交给核心库的那个 socket。
    private func checkSSHAgent() {
        agentTask?.cancel()
        sshAgentRunning = nil

        let socket = settings.sshAuthSocket

        agentTask = Task {
            let running = await SSHAgent.isRunning(socket: socket)

            guard !Task.isCancelled else { return }

            sshAgentRunning = running
        }
    }
}
