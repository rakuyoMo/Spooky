import Foundation
import SpookyDomain
import Synchronization

/// 一组托管客户端共用的 HTTP 会话与 GitLab 项目编号，随所属引擎释放。
public final class HostingRuntime: Sendable {
    /// 账号授权、续期与 API 请求使用同一份传输配置。
    public let session: URLSession

    /// 托管协议通过此端口读取 HTTP 值。
    let http: any HTTPTransportPort

    /// 反向代理无法转发编码的项目路径时，按托管实例记住查到的编号。
    let gitlabProjectIDs = Mutex<[HostingInstance: [String: Int]]>([:])

    /// 默认仅在内存中缓存响应与 Cookie；测试可注入返回固定响应的会话。
    public init(session: URLSession = URLSession(configuration: .ephemeral)) {
        self.session = session
        http = URLSessionHTTPTransport(session: session)
    }
}
