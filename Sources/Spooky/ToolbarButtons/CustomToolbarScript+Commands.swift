import Darwin
import Foundation
import SpookyMacAdapters

// MARK: - Commands

extension CustomToolbarScript {
    /// 脚本经 `spooky` 命令发给 Spooky 的请求。
    enum Request: Equatable, Sendable {
        /// `spooky diff-view` 支持的动作。
        enum DiffViewAction: String, Equatable, Sendable {
            /// 切换到单栏 Diff。
            case unified

            /// 切换到两栏 Diff。
            case sideBySide = "side-by-side"

            /// 在单栏与两栏之间切换。
            case toggle
        }

        /// `spooky sidebar` 支持的动作。
        enum SidebarAction: String, Equatable, Sendable {
            /// 切换到固定分栏模式。
            case fixed

            /// 切换到悬浮模式。
            case floating

            /// 在固定与悬浮之间切换。
            case toggle

            /// 在当前仓库窗口显示侧边栏。
            case show

            /// 在当前仓库窗口隐藏侧边栏。
            case hide

            /// 在当前仓库窗口切换侧边栏显隐。
            case toggleVisibility = "toggle-visibility"
        }

        /// `spooky notify <标题> [<正文>]`：由 Spooky 发一条系统通知。
        case notify(title: String, body: String)

        /// `spooky dialog <标题> [<说明>] [<内容>]`：在点按按钮的仓库窗口上弹出对话框。
        case dialog(title: String, message: String, content: String)

        /// `spooky diff-view <unified|side-by-side|toggle>`：切换全局 Diff 视图。
        case diffView(DiffViewAction)

        /// `spooky sidebar <fixed|floating|toggle|show|hide|toggle-visibility>`：切换侧边栏模式或当前窗口显隐。
        case sidebar(SidebarAction)

        /// 按 `spooky` 的参数认出请求：第一个是子命令，其后依次是各项，没给的项为空。
        ///
        /// - Parameter arguments: `spooky` 收到的全部参数。
        /// - Returns: 子命令或参数不认识时为 nil。
        init?(arguments: [String]) {
            let value = { (index: Int) in
                arguments.indices.contains(index) ? arguments[index] : ""
            }

            switch arguments.first {
            case "notify":
                self = .notify(title: value(1), body: value(2))

            case "dialog":
                self = .dialog(title: value(1), message: value(2), content: value(3))

            case "diff-view":
                guard arguments.count == 2, let action = DiffViewAction(rawValue: arguments[1]) else {
                    return nil
                }

                self = .diffView(action)

            case "sidebar":
                guard arguments.count == 2, let action = SidebarAction(rawValue: arguments[1]) else {
                    return nil
                }

                self = .sidebar(action)

            default:
                return nil
            }
        }
    }

    /// 写在临时目录 `bin/spooky` 里的命令：先核对子命令、参数个数与取值，不对时写出用法、以 2 退出；
    /// 再把参数逐个以 NUL 结尾写进临时目录里的一个请求文件，最后把这个文件的路径写成一行，写进请求管道。
    ///
    /// 参数里不会有 NUL，以它分隔不必转义。
    ///
    /// - Parameter folder: 这次运行的临时目录。
    static func commandScript(in folder: URL) -> String {
        let quoted = "'" + folder.path.replacingOccurrences(of: "'", with: "'\\''") + "'"

        return """
            #!/bin/sh
            case "$1:$#" in
            notify:[23] | dialog:[234]) [ -n "$2" ] ;;
            diff-view:2)
                case "$2" in
                unified | side-by-side | toggle) true ;;
                *) false ;;
                esac
                ;;
            sidebar:2)
                case "$2" in
                fixed | floating | toggle | show | hide | toggle-visibility) true ;;
                *) false ;;
                esac
                ;;
            *) false ;;
            esac || {
                echo 'usage: spooky notify <title> [<body>]' >&2
                echo '       spooky dialog <title> [<message>] [<content>]' >&2
                echo '       spooky diff-view <unified|side-by-side|toggle>' >&2
                echo '       spooky sidebar <fixed|floating|toggle|show|hide|toggle-visibility>' >&2
                exit 2
            }
            request=$(mktemp \(quoted)/request.XXXXXX) || exit 1
            printf '%s\\0' "$@" > "$request" || exit 1
            printf '%s\\n' "$request" > \(quoted)/\(Channel.pipeName)

            """
    }
}

// MARK: - CustomToolbarScript.Channel

extension CustomToolbarScript {
    /// 脚本发来请求的通道：这次运行的临时目录里的命名管道，脚本运行期间在后台逐行读取。
    ///
    /// 每行是一个请求文件的路径，远短于管道一次原子写入的上限，同时运行的几个命令写的行不会交错；
    /// 请求按到达的先后交给主线程。
    struct Channel {
        /// 管道在临时目录里的名字。
        static let pipeName = "requests"

        /// 管道。
        private let pipe: URL

        /// 以读写方式打开的管道：自己占着写端，打开时不会阻塞，命令都退出后读取也不会读到末尾。
        private let descriptor: Int32

        /// 后台读完时发出信号。
        private let finished = DispatchSemaphore(value: 0)

        /// 在临时目录里建好管道，开始在后台读取。
        ///
        /// - Parameters:
        ///   - folder: 这次运行的临时目录。
        ///   - deliver: 在主线程上处理一个请求。
        /// - Throws: 建不了或打不开管道时抛出 `POSIXError`。
        init(
            in folder: URL,
            deliver: @escaping @MainActor @Sendable (Request) -> Void
        ) throws {
            pipe = folder.appending(path: Self.pipeName)

            guard mkfifo(pipe.path, 0o600) == 0 else {
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }

            descriptor = Darwin.open(pipe.path, O_RDWR | O_CLOEXEC)

            guard descriptor >= 0 else {
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }

            // 后台读取只带走管道与信号，不捕获 self
            let descriptor = descriptor
            let finished = finished

            // 只认这次运行的临时目录里的请求文件
            let prefix = folder.appending(path: "request.").path

            DispatchQueue.global().async {
                Self.read(descriptor, accepting: prefix, deliver: deliver)
                finished.signal()
            }
        }

        /// 停止读取并关闭管道。
        ///
        /// 先删掉管道，之后才运行的命令找不到它，不会停在打开管道上；再写一个空行作结束的标记，等后台读完排在它前面的请求。
        func finish() {
            unlink(pipe.path)

            var newline = UInt8(ascii: "\n")
            _ = Darwin.write(descriptor, &newline, 1)

            finished.wait()
            close(descriptor)
        }
    }
}

// MARK: - Private

extension CustomToolbarScript.Channel {
    /// 逐行读出请求文件的路径，认出请求后交给主线程；读到空行或读取出错时结束。
    ///
    /// - Parameters:
    ///   - descriptor: 管道。
    ///   - prefix: 请求文件路径的开头，不以它开头的行跳过。
    ///   - deliver: 在主线程上处理一个请求。
    private static func read(
        _ descriptor: Int32,
        accepting prefix: String,
        deliver: @escaping @MainActor @Sendable (CustomToolbarScript.Request) -> Void
    ) {
        var buffer: [UInt8] = []
        var chunk = [UInt8](repeating: 0, count: 4096)

        while true {
            let count = Darwin.read(descriptor, &chunk, chunk.count)

            // 被信号打断时重读
            if count < 0, errno == EINTR {
                continue
            }

            guard count > 0 else {
                return
            }

            buffer += chunk[..<count]

            while let newline = buffer.firstIndex(of: UInt8(ascii: "\n")) {
                let line = String(decoding: buffer[..<newline], as: UTF8.self)
                buffer.removeSubrange(...newline)

                // 空行是结束的标记
                guard !line.isEmpty else {
                    return
                }

                guard
                    line.hasPrefix(prefix),
                    let request = request(in: URL(fileURLWithPath: line))
                else { continue }

                DispatchQueue.main.async {
                    deliver(request)
                }
            }
        }
    }

    /// 读出请求文件里的参数并删掉文件：每个参数以 NUL 结尾，最后一个 NUL 之后是空的。
    ///
    /// - Parameter file: 请求文件。
    /// - Returns: 读不到或认不出时为 nil。
    private static func request(in file: URL) -> CustomToolbarScript.Request? {
        defer {
            try? FileManager.default.removeItem(at: file)
        }

        guard let data = try? Data(contentsOf: file) else {
            return nil
        }

        let arguments = data
            .split(separator: 0, omittingEmptySubsequences: false)
            .dropLast()
            .map { String(decoding: $0, as: UTF8.self) }

        return CustomToolbarScript.Request(arguments: arguments)
    }
}
