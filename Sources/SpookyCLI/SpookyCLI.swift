import Darwin
import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - SpookyCLI

/// 把终端参数转换为 `spooky://open` 链接并交给已安装的 App。
@main
struct SpookyCLI {
    /// 解析参数、验证仓库根目录并请求 App 打开对应视图。
    static func main() async {
        do {
            let request = try CLIRequest(arguments: Array(CommandLine.arguments.dropFirst()))

            if request.displaysHelp {
                FileHandle.standardOutput.write(Data((CLIRequest.usage + "\n").utf8))
                return
            }

            let url = try await request.resolvedURL()
            try Self.open(url)
        } catch {
            FileHandle.standardError.write(Data("spooky: \(Self.errorMessage(error))\n".utf8))
            Darwin.exit(1)
        }
    }

    /// 以独立参数调用系统 `open`，不经过 shell。
    private static func open(_ url: URL) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        process.arguments = ["-b", "com.rakuyo.spooky", url.absoluteString]

        try process.run()
        process.waitUntilExit()

        guard process.terminationStatus == 0 else {
            throw CLIError.appUnavailable
        }
    }

    /// 把仓库校验错误转成终端用户能采取行动的说明。
    private static func errorMessage(_ error: any Error) -> String {
        if let gitError = error as? GitError {
            let message = gitError.message.trimmingCharacters(in: .whitespacesAndNewlines)
            return message.isEmpty ? error.localizedDescription : message
        }

        guard let error = error as? RepositoryOpenError else {
            return error.localizedDescription
        }

        return switch error {
        case .requiresLocalAbsolutePath:
            "Repository path must be a local absolute path."

        case .gitUnavailable(let path):
            "Cannot run Git at \(path)."

        case .invalidGitVersion(let result):
            "Cannot identify the Git version.\n\(Self.commandOutput(result))"

        case .unsupportedGitVersion(let result):
            "Git 2.41.0 or later is required.\n\(Self.commandOutput(result))"

        case .invalidWorktreeResponse(let result):
            "Git did not return a valid working tree root.\n\(Self.commandOutput(result))"
        }
    }

    /// 组合 Git 标准输出与错误输出，保留原始诊断文字。
    private static func commandOutput(_ result: GitCommandResult) -> String {
        [result.standardOutput, result.standardError]
            .map { String(decoding: $0, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
            .joined(separator: "\n")
    }
}

// MARK: - CLIRequest

/// 验证命令行参数并生成可由 App 解析的打开链接。
struct CLIRequest {
    /// 视图选择的命令行形式。
    enum Destination: Equatable {
        /// 打开一个无需额外参数的主视图。
        case view(String)

        /// 打开指定本地分支的历史。
        case branch(String)

        /// 打开指定提交详情。
        case commit(String)
    }

    /// 命令行入口说明。
    static let usage = """
        Usage: spooky [<directory>] [--view <view> | --branch <branch> | --commit <commit>]
               spooky --help

        Views: workingCopy, history, stashes, reflog, pullRequests, branchesReview, settings
        """

    /// 支持不需要附加选择参数的主视图。
    private static let views: Set<String> = [
        "workingCopy",
        "history",
        "stashes",
        "reflog",
        "pullRequests",
        "branchesReview",
        "settings",
    ]

    /// 请求打开的目录；未指定时使用当前目录。
    let repositoryPath: String

    /// 可选的目标视图、分支或提交。
    let destination: Destination?

    /// 是否只显示帮助。
    let displaysHelp: Bool

    /// 解析位置参数与视图选择器；选择器互斥且只能各出现一次。
    init(arguments: [String]) throws {
        if arguments == ["--help"] || arguments == ["-h"] {
            repositoryPath = "."
            destination = nil
            displaysHelp = true
            return
        }

        var path: String? = nil
        var selection: Destination? = nil
        var optionsEnded = false
        var index = 0

        while index < arguments.count {
            let argument = arguments[index]

            // `--` 后的内容一律视为目录名，允许用户打开以短横线开头的目录。
            if !optionsEnded, argument == "--" {
                optionsEnded = true
                index += 1
                continue
            }

            if !optionsEnded, ["--view", "--branch", "--commit"].contains(argument) {
                // 链接只表达一个目标选择器，多个选择器无法合并成同一视图。
                guard selection == nil else {
                    throw CLIError.conflictingDestination
                }

                index += 1

                // 下一个选项表示当前选择器缺值；不把它误当成分支名或提交号。
                guard
                    arguments.indices.contains(index),
                    !arguments[index].isEmpty,
                    !arguments[index].hasPrefix("--")
                else {
                    throw CLIError.missingOptionValue(argument)
                }

                let value = arguments[index]

                switch argument {
                case "--view":
                    guard Self.views.contains(value) else {
                        throw CLIError.invalidView(value)
                    }

                    selection = .view(value)

                case "--branch":
                    selection = .branch(value)

                default:
                    selection = .commit(value)
                }

                index += 1
                continue
            }

            // 目录只允许出现一次，避免无声忽略后续位置参数。
            guard optionsEnded || !argument.hasPrefix("-") else {
                throw CLIError.unknownOption(argument)
            }

            guard path == nil else {
                throw CLIError.unexpectedArgument(argument)
            }

            path = argument
            index += 1
        }

        repositoryPath = path ?? "."
        destination = selection
        displaysHelp = false
    }

    /// 通过 Git 解析目录所在仓库，并生成 App 能解析的链接。
    func resolvedURL(
        relativeTo currentDirectory: URL = URL(
            fileURLWithPath: FileManager.default.currentDirectoryPath,
            isDirectory: true
        )
    ) async throws -> URL {
        // 标记 base 是目录，Foundation 才会相对它而非其父目录解析相对参数。
        let directory = URL(fileURLWithPath: currentDirectory.path, isDirectory: true)
        let path = URL(fileURLWithPath: repositoryPath, relativeTo: directory)
            .standardizedFileURL
            .path

        // Git 识别工作树子目录与链接工作树，并返回可供 App 复用的仓库根路径。
        let repository = try await GitRunner(location: .local(path: path)).openLocalRepository()

        // 复用 App 的解析器，确保命令行参数最终仍符合链接协议。
        return try url(repositoryRoot: repository.path)
    }

    /// 生成并用 App 的真实链接解析器验证最终链接。
    func url(repositoryRoot: String) throws -> URL {
        // 只接受本机绝对路径（含 POSIX、Windows 盘符与 UNC 路径），避免生成带相对路径的链接
        guard case .local(let path) = RepositoryLocation(displayPath: repositoryRoot) else {
            throw CLIError.invalidLink
        }

        let mappedDestination: RepositoryDestination?

        switch destination {
        case .view(let view):
            guard let parsed = RepositoryDestination(parameters: ["view": [view]]) else {
                throw CLIError.invalidLink
            }

            mappedDestination = parsed

        case .branch(let branch):
            mappedDestination = .history(references: ["refs/heads/" + branch])

        case .commit(let commit):
            mappedDestination = .commit(commit)

        case nil:
            mappedDestination = nil
        }

        let link = SpookyURL.open(.local(path: path), mappedDestination)

        do {
            return try link.validatedURL()
        } catch {
            throw CLIError.invalidLink
        }
    }
}

// MARK: - CLIError

/// 命令行输入、链接构造或 App 启动失败。
enum CLIError: LocalizedError, Equatable {
    /// 视图选择器不能同时指定多个。
    case conflictingDestination

    /// 选项缺少值。
    case missingOptionValue(String)

    /// 指定了 CLI 不支持的视图名。
    case invalidView(String)

    /// 参数以短横线开头但不是已知选项。
    case unknownOption(String)

    /// 多出第二个目录参数。
    case unexpectedArgument(String)

    /// 生成的链接未通过 App 链接解析器。
    case invalidLink

    /// 系统无法找到或打开 Spooky App。
    case appUnavailable

    /// 面向终端用户的错误说明。
    var errorDescription: String? {
        switch self {
        case .conflictingDestination:
            "Choose only one of --view, --branch, or --commit."

        case .missingOptionValue(let option):
            "Missing value for \(option)."

        case .invalidView(let view):
            "Unsupported view: \(view)."

        case .unknownOption(let option):
            "Unknown option: \(option)."

        case .unexpectedArgument(let argument):
            "Unexpected argument: \(argument)."

        case .invalidLink:
            "Could not create a valid spooky://open link."

        case .appUnavailable:
            "Could not open Spooky. Confirm the app is installed and registered for spooky:// links."
        }
    }
}
