import Foundation
import Testing

@testable import SpookyMacAdapters

/// 主连接上的常驻通道：命令、文件读写与取消都经单条复用通道执行，通道断开后经重连恢复。
extension RemoteConnectionTests {
    /// 连上后命令经通道执行；通道进程被强杀后在途命令报不可用且状态切为 `.unavailable`，重连后新通道恢复执行。
    @Test("命令经通道执行，强杀通道后转入不可用并经重连恢复")
    func residentChannel() async throws {
        let fixture = try await RemoteFixture.create()
        let connection = fixture.connection()
        let status = ["status", "--porcelain=v2", "-z", "--branch"]

        do {
            _ = try await connection.open()

            // 连上之后的命令走常驻通道，主连接检查不另开会话
            let before = await connection.channelCommands
            _ = try await connection.execute(status)
            try await connection.check()

            #expect(await connection.channelCommands > before)

            // 通道里留一条一直执行的请求，强杀 B 上 serve 进程后请求以不可用失败、连接转为不可用
            let session = try #require(await connection.remoteDirectory)
            let pending = connection.operation(["-c", "alias.wait=!printf started; exec sleep 600", "wait"])
            var output = Data()

            for await event in pending.events {
                if case .output(.standardOutput(let data)) = event {
                    output.append(data)

                    if output.contains(Data("started".utf8)) {
                        break
                    }
                }
            }

            _ = try await RemoteFixture.raw(["/usr/bin/pkill", "-KILL", "-f", "serv[e] " + session])

            let lossError = await #expect(throws: RemoteConnectionError.self) {
                try await pending.value
            }

            #expect(lossError?.kind == .unavailable)
            #expect(await connection.state == .unavailable)

            // 显式重连建立新通道，后续命令照常经新通道执行
            _ = try await connection.reconnect()
            #expect(await connection.state == .connected)

            let beforeReconnect = await connection.channelCommands
            _ = try await connection.execute(status)

            #expect(await connection.channelCommands > beforeReconnect)

            await connection.close()
            try await fixture.remove()
        } catch {
            await connection.close()
            try await fixture.remove()
            throw error
        }
    }

    /// 建目录、写入、移动、读取、下载与删除都经常驻通道执行；超出内联预算的大文件经流式通道取回与下载，内容与写入的一致。
    @Test("文件读写经常驻通道执行，大文件经流式通道取回")
    func filesThroughChannel() async throws {
        let fixture = try await RemoteFixture.create()
        let connection = fixture.connection()
        let local = FileManager.default.temporaryDirectory.appending(path: "spooky-download-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: local, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: local) }

        do {
            let location = try await connection.open().location
            let files = RepositoryFiles(runner: GitRunner(location: location, remote: connection))
            let note = fixture.repository + "/nested/deeper/note.txt"
            var counts = [await connection.channelCommands]

            try await files.createDirectory(fixture.repository + "/nested/deeper")
            counts.append(await connection.channelCommands)

            try await files.write(Data("note\n".utf8), to: fixture.repository + "/note.txt")
            counts.append(await connection.channelCommands)

            try await files.move(fixture.repository + "/note.txt", to: note)
            counts.append(await connection.channelCommands)

            let read = try await files.read([note, fixture.repository + "/missing"])
            counts.append(await connection.channelCommands)

            try await files.download(note, to: local.appending(path: "note"))
            counts.append(await connection.channelCommands)

            try await files.remove([note])
            counts.append(await connection.channelCommands)

            // 每一步都经通道执行了命令
            #expect(zip(counts, counts.dropFirst()).allSatisfy { $0 < $1 })
            #expect(read == [note: Data("note\n".utf8)])
            #expect(try Data(contentsOf: local.appending(path: "note")) == Data("note\n".utf8))
            #expect(try await files.read([note]).isEmpty)

            // 不存在的文件下载失败
            await #expect(throws: CocoaError.self) {
                try await files.download(note, to: local.appending(path: "missing"))
            }

            // 比内联预算大一个字节的文件：写入、读取与下载都经流式通道完成
            let size = RepositoryFiles.inlineReadBudget + 1
            var content = Data(count: size)
            content.withUnsafeMutableBytes { arc4random_buf($0.baseAddress, size) }
            let large = fixture.repository + "/large.bin"

            try await files.write(content, to: large)
            try await files.download(large, to: local.appending(path: "large"))

            #expect(try await files.read([large])[large] == content)
            #expect(try Data(contentsOf: local.appending(path: "large")) == content)

            await connection.close()
            try await fixture.remove()
        } catch {
            await connection.close()
            try await fixture.remove()
            throw error
        }
    }

    /// 经常驻通道发出的取消经控制帧迅速终止 B 上进程并抛出取消错误，同一连接上的后续命令照常执行。
    @Test("经常驻通道的取消终止远端进程且连接保持可用")
    func channelCancellation() async throws {
        let fixture = try await RemoteFixture.create()
        let connection = fixture.connection()

        do {
            _ = try await connection.open()

            let operation = connection.operation([
                "-c", "alias.wait=!echo $$ > own-process; printf ready; sleep 60", "wait",
            ])
            var output = Data()

            for await event in operation.events {
                if case .output(.standardOutput(let data)) = event {
                    output.append(data)

                    if output.contains(Data("ready".utf8)) {
                        break
                    }
                }
            }

            operation.cancel()
            await #expect(throws: CancellationError.self) { try await operation.value }

            let pid = try await RemoteFixture.raw(["/bin/cat", fixture.repository + "/own-process"])
            let process = String(decoding: pid.standardOutput, as: UTF8.self).trimmingCharacters(in: .newlines)
            _ = try await RemoteFixture.raw([
                "/bin/sh", "-c", "if kill -0 \"$1\" 2>/dev/null; then exit 7; fi", "fixture", process,
            ])

            _ = try await connection.execute(["status", "--porcelain=v2", "-z", "--branch"])

            await connection.close()
            try await fixture.remove()
        } catch {
            await connection.close()
            try await fixture.remove()
            throw error
        }
    }
}
