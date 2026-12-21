import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Labels

extension HostingClient {
    /// 项目里能用的全部标签，逐页读完；GitLab 连上级群组的标签一起列出。
    ///
    /// - Parameter project: 项目路径。
    public func labels(in project: String) async throws -> [PullRequestLabel] {
        let items = try await invoke { client, cancel in
            try await client.labels(project: project, cancelToken: cancel)
        }

        return items.map(PullRequestLabel.init(ffi:))
    }

    /// 在项目里新建一个标签。
    ///
    /// - Parameters:
    ///   - name: 标签的名称。
    ///   - color: 底色，6 位十六进制，不带 “#”。
    ///   - project: 项目路径。
    public func createLabel(_ name: String, color: String, in project: String) async throws {
        try await invoke { client, cancel in
            try await client.createLabel(
                name: name,
                color: color,
                project: project,
                cancelToken: cancel
            )
        }
    }

    /// 给请求加上项目里已有的一个标签；GitHub 经同号 Issue 的接口。
    ///
    /// - Parameters:
    ///   - name: 标签的名称。
    ///   - id: 请求。
    public func addLabel(_ name: String, to id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.addLabel(name: name, id: ffiID, cancelToken: cancel)
        }
    }

    /// 从请求上去掉一个标签；GitHub 经同号 Issue 的接口。
    ///
    /// - Parameters:
    ///   - name: 标签的名称。
    ///   - id: 请求。
    public func removeLabel(_ name: String, from id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.removeLabel(name: name, id: ffiID, cancelToken: cancel)
        }
    }
}
