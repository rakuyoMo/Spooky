import Foundation
import TestSupport

@testable import SpookyMacAdapters

/// 每个测试独占一个临时目录，并隔离系统与用户的 Git 配置。
struct TemporaryRepository: Sendable {
    /// 测试工作区根目录。
    let directory: URL

    /// 忽略用户配置的测试命令执行器。
    var runner: GitRunner { runner(at: directory.path) }

    /// 同一临时仓库的执行器共享调度与只读缓存。
    let transport: TransportRuntime

    /// 创建独占目录，路径覆盖特殊字符；派生执行器共享注入的运行环境。
    ///
    /// - Parameter transport: 仓库共用的调度、缓存与诊断端口。
    init(transport: TransportRuntime = TransportRuntime(localTrash: MacLocalTrashPort())) throws {
        self.transport = transport

        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("Spooky-\(UUID().uuidString)-仓 库'\"\\[*]?")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    /// 创建指定位置的隔离执行器，可用临时程序验证进程边界。
    func runner(at path: String, executable: String = "/usr/bin/git") -> GitRunner {
        GitRunner(
            location: .local(path: path),
            executablePath: executable,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
                "GIT_ATTR_NOSYSTEM": "1",
            ]),
            transport: transport
        )
    }

    /// 创建具有固定初始分支与仓库本地提交身份的工作区。
    func initialize(objectFormat: String = "sha1") async throws {
        try await RepositoryTemplate.create(at: directory, objectFormat: objectFormat)
    }

    /// 只删除本测试创建的临时目录。
    func remove() {
        try? FileManager.default.removeItem(at: directory)
    }
}
