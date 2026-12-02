import Foundation

@testable import SpookyMacAdapters

/// 测试脚本和两条同步管道都在服务器上，控制端经独立的测试 SSH 会话等待报到或放行。
struct RemoteProcessGate {
    /// 每个命令在进入闸门后写入一个字节。
    private let arrivals: String

    /// 每个命令读走一个放行字节后继续。
    private let releases: String

    /// 每次体检只拦第一条状态命令，用目录的原子删除认领。
    private let armed: String

    /// 报到前先打开两端，控制端在报到后写入的放行字节会一直保留到脚本读走。
    var command: String {
        "(exec 8<> " + GitRunner.shellQuoted(releases) + " 9<> " + GitRunner.shellQuoted(arrivals)
            + " && printf x >&9 && dd bs=1 count=1 <&8 >/dev/null 2>/dev/null)"
    }

    /// 只有一个脚本能认领当前轮次。
    var claim: String {
        "rmdir " + GitRunner.shellQuoted(armed) + " 2>/dev/null"
    }

    /// 在本次服务器夹具的私有目录中创建同步管道，随夹具一起清理。
    init(in fixture: RemoteFixture) async throws {
        arrivals = fixture.root + "/arrivals"
        releases = fixture.root + "/releases"
        armed = fixture.root + "/armed"

        _ = try await RemoteFixture.raw(["mkfifo", arrivals, releases])
    }

    /// 允许下一条经过的状态命令认领并报到。
    func arm() async throws {
        _ = try await RemoteFixture.raw(["mkdir", armed])
    }

    /// 收齐本轮的报到字节，同一描述符跨多次读取，保留并发报到的顺序。
    func wait(for count: Int = 1) async throws {
        _ = try await RemoteFixture.raw([
            "/bin/sh", "-c", "exec 8<> \"$1\" && dd bs=1 count=\"$2\" <&8 >/dev/null 2>/dev/null",
            "gate", arrivals, String(count),
        ])
    }

    /// 一次写入本轮所需的放行字节，每个脚本只读一个。
    func release(_ count: Int = 1) async throws {
        _ = try await RemoteFixture.raw([
            "/bin/sh", "-c", "printf %s \"$2\" > \"$1\"", "gate", releases, String(repeating: "x", count: count),
        ])
    }
}
