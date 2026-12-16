import Foundation
import Testing

@testable import SpookyMacAdapters

/// 连接时按 B 上是否装好了这一版包装器，在体检里直接新建会话，或者部署包装器。
extension RemoteConnectionTests {
    /// 主目录里没有这一版包装器时连接会安装它并运行 1 个 serve 会话；
    /// 重新连接时复用同一 inode 包装器，不重新安装；从子目录打开同一个工作区时共享规范会话且只留 1 个活跃看守。
    @Test("连接时安装包装器，已安装时复用并共享规范会话")
    func wrapperInstallation() async throws {
        let fixture = try await RemoteFixture.create()
        let bundled = try #require(WrapperResourceProvider.load())
        let wrapper = fixture.root + "/home/.spooky/bin/" + bundled.filename
        let status = ["status", "--porcelain=v2", "-z", "--branch"]

        // 主目录换成测试目录里的空目录，不碰 B 上真正的主目录
        var configuration = RemoteFixture.configuration
        configuration.remoteEnvironment["HOME"] = fixture.root + "/home"
        let connection = fixture.connection(configuration: configuration)

        do {
            // 没有安装：连接时部署并启动 1 个 serve
            _ = try await connection.open()
            _ = try await connection.execute(status)

            #expect(await connection.wrapper == wrapper)
            #expect(try await servers(of: connection) == 1)

            let installed = try await RemoteFixture.raw(["/bin/ls", "-i", wrapper]).standardOutput

            // 已安装：重新连接时复用同 inode 包装器，不再重新安装
            _ = try await connection.reconnect()
            _ = try await connection.execute(status)

            #expect(await connection.wrapper == wrapper)
            #expect(try await RemoteFixture.raw(["/bin/ls", "-i", wrapper]).standardOutput == installed)
            #expect(try await servers(of: connection) == 1)

            // 从子目录打开：复用规范连接，只留 1 个活跃看守会话
            _ = try await RemoteFixture.raw(["/bin/mkdir", fixture.repository + "/nested"])
            let child = RemoteConnection(
                host: "spooky-test",
                path: fixture.repository + "/nested",
                configuration: configuration,
                runtime: fixture.transport
            )

            _ = try await child.open()
            let session = try #require(await connection.remoteDirectory)

            #expect(await child.remoteDirectory == session)
            #expect(try await watchedSessions(of: wrapper) == [session])

            await connection.close()
            try await fixture.remove()
        } catch {
            await connection.close()
            try await fixture.remove()
            throw error
        }
    }

    /// 首次部署后关闭连接，再次打开在状态检查闸门暂停时看守为 0；
    /// 放行后连接成功且会话目录含合法 64 字符十六进制令牌、`relay.sock` 与 1 个看守；
    /// 状态格式异常时连接以 `.statusFormat` 失败且无残留会话看守或目录。
    @Test("体检停在闸门时无看守，放行后写入令牌并启动看守，失败时清理会话")
    func sessionDuringHealthCheck() async throws {
        let fixture = try await RemoteFixture.create()
        let bundled = try #require(WrapperResourceProvider.load())
        let wrapper = fixture.root + "/home/.spooky/bin/" + bundled.filename
        let gate = try await RemoteProcessGate(in: fixture)
        let configuration = try await gatedConfiguration(fixture, gate: gate)
        let connection = fixture.connection(configuration: configuration)

        do {
            // 第一次连接安装包装器，之后的连接都在体检里新建会话
            _ = try await connection.open()
            await connection.close()

            // 状态检查停在闸门上时还没有分出看守
            try await gate.arm()
            let opening = Task { try await connection.open() }
            try await gate.wait()

            #expect(try await watchedSessions(of: wrapper).isEmpty)

            // 放行之后：连接成功，session.json 含 64 字符十六进制令牌，relay.sock 与 1 个看守就位
            try await gate.release()
            _ = try await opening.value
            let session = try #require(await connection.remoteDirectory)
            let written = try await RemoteFixture.raw(["/bin/cat", session + "/session.json"]).standardOutput
            let payload = try #require(try JSONSerialization.jsonObject(with: written) as? [String: Any])
            let token = try #require(payload["token"] as? String)

            #expect(token.count == 64)
            #expect(token.unicodeScalars.allSatisfy { scalar in
                ("0" ... "9").contains(scalar) || ("a" ... "f").contains(scalar)
            })
            #expect(try await sessionFiles(session).contains("relay.sock"))
            #expect(try await watchers(of: session) == 1)

            await connection.close()

            // 状态检查失败：连接以 .statusFormat 失败且无残留看守或会话目录
            let existingSessions = try await activeSessionDirectories()
            _ = try await RemoteFixture.raw(["/usr/bin/touch", fixture.root + "/malformed"])
            try await gate.arm()
            let failing = Task { try await connection.open() }
            try await gate.wait()

            let createdSessions = Set(try await activeSessionDirectories()).subtracting(existingSessions)
            #expect(try await watchedSessions(of: wrapper).isEmpty)
            try await gate.release()

            let error = await #expect(throws: RemoteConnectionError.self) { try await failing.value }
            #expect(error?.kind == .statusFormat)
            #expect(try await watchedSessions(of: wrapper).isEmpty)

            for created in createdSessions {
                #expect(try await sessionFiles(created).isEmpty)
            }

            await connection.close()
            try await fixture.remove()
        } catch {
            await connection.close()
            try await fixture.remove()
            throw error
        }
    }

    /// 主机级连接在体检里新建会话并转成常驻通道，会话目录包含 `relay.sock` 与 `session.json` 且只有 1 个 `serve`，关闭后清理目录。
    @Test("主机级连接体检新建会话与关闭清理")
    func sessionWithoutWorkTree() async throws {
        let fixture = try await RemoteFixture.create()

        // 主目录换成测试目录里的空目录，不碰 B 上真正的主目录
        var configuration = RemoteFixture.configuration
        configuration.remoteEnvironment["HOME"] = fixture.root + "/home"
        let host = RemoteConnection(host: "spooky-test", path: "", hostScoped: true, configuration: configuration)

        do {
            _ = try await host.connectHost()
            let hostSession = try #require(await host.remoteDirectory)

            #expect(try await Set(sessionFiles(hostSession)).isSuperset(of: ["relay.sock", "session.json"]))
            #expect(try await servers(of: host) == 1)

            await host.close()
            #expect(try await sessionFiles(hostSession).isEmpty)
            try await fixture.remove()
        } catch {
            await host.close()
            try await fixture.remove()
            throw error
        }
    }

    /// B 上为连接当前的会话运行的 serve 进程数。
    func servers(of connection: RemoteConnection) async throws -> Int {
        let session = try #require(await connection.remoteDirectory)

        // 方括号让匹配式不匹配 pgrep 所在命令行本身；没有匹配时 pgrep 以 1 退出
        let found = try await RemoteFixture.raw([
            "/bin/sh", "-c", #"pgrep -f "serv[e] $1" || :"#, "spooky-servers", session,
        ])

        return String(decoding: found.standardOutput, as: UTF8.self).split(separator: "\n").count
    }

    /// 主目录换成测试目录里的空目录，PATH 最前面放一个代理 Git：状态命令在闸门武装时停住，
    /// 测试目录里有 `malformed` 文件时输出格式不对的状态，其余命令交给真正的 Git。
    private func gatedConfiguration(_ fixture: RemoteFixture, gate: RemoteProcessGate) async throws -> SSHConfiguration {
        let malformed = GitRunner.shellQuoted(fixture.root + "/malformed")
        let script = """
            #!/bin/sh
            for spooky_argument in "$@"; do
                if test "$spooky_argument" = status; then
                    if \(gate.claim); then \(gate.command); fi
                    if test -e \(malformed); then printf '? missing NUL'; exit 0; fi
                    break
                fi
            done
            exec /usr/bin/git "$@"
            """

        _ = try await RemoteFixture.raw([
            "/bin/sh", "-c",
            "mkdir \"$1/bin\" && cat > \"$1/bin/git\" && chmod 700 \"$1/bin/git\"",
            "fixture", fixture.root,
        ], input: Data(script.utf8))

        var configuration = RemoteFixture.configuration
        configuration.remoteEnvironment["HOME"] = fixture.root + "/home"
        configuration.remoteEnvironment["PATH"] = fixture.root + "/bin:/usr/bin:/bin"
        return configuration
    }

    /// B 上 `/tmp/spooky-*` 会话目录列表。
    private func activeSessionDirectories() async throws -> [String] {
        let listed = try await RemoteFixture.raw([
            "/bin/sh", "-c", #"for dir in /tmp/spooky-*; do test -d "$dir" && printf '%s\n' "$dir"; done || :"#,
        ])

        return String(decoding: listed.standardOutput, as: UTF8.self).split(separator: "\n").map(String.init)
    }

    /// B 上会话目录里的文件名，按名字排序；会话目录不在时为空。
    private func sessionFiles(_ session: String) async throws -> [String] {
        let listed = try await RemoteFixture.raw([
            "/bin/sh", "-c", #"test ! -d "$1" || ls "$1""#, "spooky-session-files", session,
        ])

        return String(decoding: listed.standardOutput, as: UTF8.self).split(separator: "\n").map(String.init).sorted()
    }

    /// B 上看着 `session` 的看守进程数，按看守的进程标题找。
    private func watchers(of session: String) async throws -> Int {
        // 方括号让匹配式不匹配 pgrep 所在的命令行本身；一个也没有时 pgrep 以 1 退出
        let found = try await RemoteFixture.raw([
            "/bin/sh", "-c", #"pgrep -f "watc[h] $1" || :"#, "spooky-watchers", session,
        ])

        return String(decoding: found.standardOutput, as: UTF8.self).split(separator: "\n").count
    }

    /// B 上由 `wrapper` 分出的看守里，会话目录还在的那些看守所看的会话。
    ///
    /// 看守在会话目录被删掉后才退出，刚关掉的会话可能还有看守，但它的目录已经不在。
    /// 改写的进程标题后面可能跟着原来命令行区域里残留的字节，会话目录按它的格式取出。
    private func watchedSessions(of wrapper: String) async throws -> [String] {
        let found = try await RemoteFixture.raw([
            "/bin/sh", "-c",
            #"""
            pgrep -lf "$1 watc[h] " | sed -n 's|.* watch \(/tmp/spooky-[A-Za-z0-9_]*\).*|\1|p' |
            while read -r session; do
                if test -d "$session"; then printf '%s\n' "$session"; fi
            done
            """#,
            "spooky-watchers", wrapper,
        ])

        return String(decoding: found.standardOutput, as: UTF8.self).split(separator: "\n").map(String.init)
    }
}
