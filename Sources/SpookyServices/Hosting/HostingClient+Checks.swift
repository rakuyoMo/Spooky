import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Checks

extension HostingClient {
    /// 请求的 CI/CD 状态：GitHub 读源分支最新提交上的检查运行与提交状态，GitLab 读请求最新的流水线与其中的作业。
    public func checks(for request: PullRequest) async throws -> PullRequestChecks {
        let ffiRequest = request.ffi

        let result = try await invoke { client, cancel in
            try await client.checks(request: ffiRequest, cancelToken: cancel)
        }

        return PullRequestChecks(ffi: result)
    }

    /// 请求 CI/CD 的整体状态；没有检查或流水线时为 nil。GitLab 只读流水线的状态，不读其中的作业。
    public func checkState(for request: PullRequest) async throws -> PullRequestCheckState? {
        let ffiRequest = request.ffi

        let state = try await invoke { client, cancel in
            try await client.checkState(request: ffiRequest, cancelToken: cancel)
        }

        return state.map(PullRequestCheckState.init(ffi:))
    }

    /// 一项的日志；没有日志可读的项为 nil。
    public func log(of check: PullRequestCheck) async throws -> PullRequestCheckLog? {
        let ffiCheck = check.ffi

        let result = try await invoke { client, cancel in
            try await client.log(check: ffiCheck, cancelToken: cancel)
        }

        return result.map(PullRequestCheckLog.init(ffi:))
    }

    /// 读取 GitHub Actions 作业的步骤，按编号排列；没有步骤接口的检查项返回 nil。
    public func steps(of check: PullRequestCheck) async throws -> [PullRequestCheckStep]? {
        let ffiCheck = check.ffi

        let items = try await invoke { client, cancel in
            try await client.steps(check: ffiCheck, cancelToken: cancel)
        }

        return items?.map(PullRequestCheckStep.init(ffi:))
    }
}
