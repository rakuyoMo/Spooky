//! 跨平台 HTTP 请求 / 响应值类型、传输抽象端口与基于 `reqwest` + `rustls` 的默认实现。

use std::error::Error as StdError;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use reqwest::header::HeaderMap;
use reqwest::redirect::Policy;
#[cfg(test)]
use rustls::pki_types::CertificateDer;
use rustls_platform_verifier::BuilderVerifierExt;

use crate::runtime::CancelToken;

use super::error::HostingError;

/// 纯值语义的 HTTP 请求描述，TLS、连接池与重定向策略由底层传输实现负责。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    /// 请求的完整目标 URL。
    pub url: String,

    /// HTTP 方法名称，例如 `GET` 或 `POST`。
    pub method: String,

    /// 随请求发出的请求头列表。
    pub headers: Vec<(String, String)>,

    /// 可选的原始请求体字节。
    pub body: Option<Vec<u8>>,

    /// 是否要求跳过本机缓存直接向服务端发起请求。
    pub reloads_cache: bool,

    /// 是否自动跟随 HTTP 重定向响应。
    pub follows_redirects: bool,
}

impl HttpRequest {
    /// 使用指定 URL 与缓存策略构造默认 `GET` 请求（默认跟随重定向）。
    pub fn new(url: impl Into<String>, reloads_cache: bool) -> Self {
        Self {
            url: url.into(),
            method: "GET".to_owned(),
            headers: Vec::new(),
            body: None,
            reloads_cache,
            follows_redirects: true,
        }
    }

    /// 按大小写不敏感匹配替换或追加单个请求头。
    pub fn set_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();

        if let Some(index) = self
            .headers
            .iter()
            .position(|(existing, _)| existing.eq_ignore_ascii_case(&name))
        {
            self.headers[index] = (name, value);

            let mut current = index + 1;

            // 若初始列表中存在重复的大小写变体，则移除后续冗余条目。
            while current < self.headers.len() {
                if self.headers[current]
                    .0
                    .eq_ignore_ascii_case(&self.headers[index].0)
                {
                    self.headers.remove(current);
                } else {
                    current += 1;
                }
            }
        } else {
            self.headers.push((name, value));
        }
    }

    /// 按大小写不敏感查找请求头的值。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// HTTP 传输层返回的原始状态码、小写响应头与响应体字节。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// 服务端返回的 HTTP 状态码。
    pub status_code: u16,

    /// 键已归一化为小写的响应头集合。
    pub headers: Vec<(String, String)>,

    /// 未经转码的原始响应体字节。
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// 构造响应并将全部响应头键名转为小写。
    pub fn new(status_code: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        let normalized_headers = headers
            .into_iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect();

        Self {
            status_code,
            headers: normalized_headers,
            body,
        }
    }

    /// 按大小写不敏感查找响应头的值。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// 跨平台异步 HTTP 传输端口，支持协作取消且可由宿主平台替换实现。
pub trait HttpTransport: Send + Sync {
    /// 发送单次 HTTP 请求并在取消令牌触发时中止等待，返回原始响应结果。
    fn send(
        &self,
        request: HttpRequest,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send + '_>>;
}

/// 基于 `reqwest` 与 `rustls`（使用 Graviola 密码学提供者与系统平台证书校验器）的跨平台传输实现。
pub struct ReqwestHttpTransport {
    /// 允许自动跟随最多 10 次重定向的内存连接池客户端。
    follow_client: reqwest::Client,

    /// 禁止自动重定向的内存连接池客户端。
    no_redirect_client: reqwest::Client,

    /// 启用系统代理时专用于回环地址的跟随重定向客户端（跳过系统代理查询）。
    loopback_follow_client: Option<reqwest::Client>,

    /// 启用系统代理时专用于回环地址的禁止重定向客户端（跳过系统代理查询）。
    loopback_no_redirect_client: Option<reqwest::Client>,
}

impl ReqwestHttpTransport {
    /// 使用平台原生证书校验器、Graviola 密码学后端与系统代理支持创建默认传输实例。
    pub fn new() -> Result<Self, HostingError> {
        Self::from_tls_config(Self::platform_tls_config()?, true)
    }

    /// 使用平台原生证书校验器创建不走系统代理的传输实例，供本地回环测试使用。
    #[cfg(test)]
    pub fn new_no_proxy() -> Result<Self, HostingError> {
        Self::from_tls_config(Self::platform_tls_config()?, false)
    }

    /// 使用指定的受信任根证书列表构造传输实例，供本地 HTTPS 测试验证受信任 CA 与未受信任证书。
    #[cfg(test)]
    pub fn with_extra_roots(roots: Vec<CertificateDer<'static>>) -> Result<Self, HostingError> {
        let provider = Arc::new(rustls_graviola::default_provider());
        let mut store = rustls::RootCertStore::empty();

        for cert in roots {
            store
                .add(cert)
                .map_err(|err| HostingError::Incompatible(err.to_string()))?;
        }

        let mut tls_config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| HostingError::Incompatible(err.to_string()))?
            .with_root_certificates(store)
            .with_no_client_auth();

        tls_config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

        Self::from_tls_config(tls_config, false)
    }

    /// 构造默认基于系统平台校验器与 Graviola 的 `rustls::ClientConfig`。
    fn platform_tls_config() -> Result<rustls::ClientConfig, HostingError> {
        let provider = Arc::new(rustls_graviola::default_provider());

        let mut tls_config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| HostingError::Incompatible(err.to_string()))?
            .with_platform_verifier()
            .map_err(|err| HostingError::Incompatible(err.to_string()))?
            .with_no_client_auth();

        // `reqwest::ClientBuilder::tls_backend_preconfigured` 不会自动补全 ALPN，必须显式配置以启用 HTTP/2 与 HTTP/1.1 协商。
        tls_config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

        Ok(tls_config)
    }

    /// 使用预配置好的 `rustls::ClientConfig` 构建跟随重定向与禁止重定向双客户端。
    fn from_tls_config(
        tls_config: rustls::ClientConfig,
        use_system_proxy: bool,
    ) -> Result<Self, HostingError> {
        let build_pair =
            |with_system_proxy: bool| -> Result<(reqwest::Client, reqwest::Client), HostingError> {
                let mut follow_builder = reqwest::Client::builder()
                    .redirect(Policy::limited(10))
                    .tcp_nodelay(true)
                    .tls_backend_preconfigured(tls_config.clone());

                let mut no_redirect_builder = reqwest::Client::builder()
                    .redirect(Policy::none())
                    .tcp_nodelay(true)
                    .tls_backend_preconfigured(tls_config.clone());

                if !with_system_proxy {
                    follow_builder = follow_builder.no_proxy();
                    no_redirect_builder = no_redirect_builder.no_proxy();
                }

                let follow_client = follow_builder
                    .build()
                    .map_err(|err| HostingError::Incompatible(err.without_url().to_string()))?;

                let no_redirect_client = no_redirect_builder
                    .build()
                    .map_err(|err| HostingError::Incompatible(err.without_url().to_string()))?;

                Ok((follow_client, no_redirect_client))
            };

        let (follow_client, no_redirect_client) = build_pair(use_system_proxy)?;

        let (loopback_follow_client, loopback_no_redirect_client) = if use_system_proxy {
            let (follow, no_redirect) = build_pair(false)?;
            (Some(follow), Some(no_redirect))
        } else {
            (None, None)
        };

        Ok(Self {
            follow_client,
            no_redirect_client,
            loopback_follow_client,
            loopback_no_redirect_client,
        })
    }
}

impl HttpTransport for ReqwestHttpTransport {
    fn send(
        &self,
        request: HttpRequest,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send + '_>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            let use_loopback = is_loopback_url(&request.url);

            let client = match (request.follows_redirects, use_loopback) {
                (true, true) => self
                    .loopback_follow_client
                    .as_ref()
                    .unwrap_or(&self.follow_client),
                (false, true) => self
                    .loopback_no_redirect_client
                    .as_ref()
                    .unwrap_or(&self.no_redirect_client),
                (true, false) => &self.follow_client,
                (false, false) => &self.no_redirect_client,
            };

            let method = reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|_| {
                HostingError::Incompatible(format!("invalid HTTP method: {}", request.method))
            })?;

            let mut builder = client.request(method, &request.url);

            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }

            if let Some(body) = request.body {
                builder = builder.body(body);
            }

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(HostingError::Cancelled),

                result = async {
                    let response = builder.send().await.map_err(classify_reqwest_error)?;
                    let status_code = response.status().as_u16();
                    let headers = collect_headers(response.headers());
                    let body: Vec<u8> = response
                        .bytes()
                        .await
                        .map_err(classify_reqwest_error)?
                        .into();

                    Ok(HttpResponse {
                        status_code,
                        headers,
                        body,
                    })
                } => result,
            }
        })
    }
}

/// 判断目标 URL 是否指向本机回环地址，以便绕过系统代理查询与代理转发。
pub(crate) fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };

    match parsed.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// 将 `reqwest` 响应头转换为小写键名集合，同名多值响应头按 HTTP 规范以 `", "` 合并。
fn collect_headers(header_map: &HeaderMap) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::with_capacity(header_map.len());

    for (name, value) in header_map {
        let Ok(value_str) = value.to_str() else {
            continue;
        };

        let lower = name.as_str().to_ascii_lowercase();

        if let Some((_, existing)) = headers.iter_mut().find(|(key, _)| *key == lower) {
            existing.push_str(", ");
            existing.push_str(value_str);
        } else {
            headers.push((lower, value_str.to_owned()));
        }
    }

    headers
}

/// 将 `reqwest::Error` 分类为证书不可信或网络不可达，并在格式化文本前剥离 URL 以防敏感路径或参数泄露。
fn classify_reqwest_error(error: reqwest::Error) -> HostingError {
    let is_untrusted_cert = is_untrusted_certificate_error(&error);
    let message = error.without_url().to_string();

    if is_untrusted_cert {
        HostingError::UntrustedCertificate(message)
    } else {
        HostingError::Unreachable(message)
    }
}

/// 沿 `std::error::Error::source()` 链与 `std::io::Error::get_ref()` 递归检查是否存在 `rustls::Error::InvalidCertificate`。
fn is_untrusted_certificate_error(error: &(dyn StdError + 'static)) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);

    while let Some(err) = current {
        if matches!(
            err.downcast_ref::<rustls::Error>(),
            Some(rustls::Error::InvalidCertificate(_))
        ) {
            return true;
        }

        // `std::io::Error::source()` 会跳过自身包裹的 Custom 错误并直接调用其 `.source()`，
        // 必须显式递归 `get_ref()` 才能识别多层 `io::Error` 嵌套下的 `rustls::Error`。
        if let Some(io_err) = err.downcast_ref::<std::io::Error>()
            && let Some(inner) = io_err.get_ref()
            && is_untrusted_certificate_error(inner)
        {
            return true;
        }

        current = err.source();
    }

    false
}
