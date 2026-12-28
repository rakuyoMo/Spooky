//! 托管服务 REST API 客户端核心、令牌提供方抽象与 GitLab 编码路径回退缓存。

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use url::Url;

use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic,
};
use crate::runtime::CancelToken;

use super::encoding::{
    build_api_url, encoded_segment, github_repository_path, gitlab_project_path,
    percent_decode_utf8,
};
use super::error::{HostingError, classify_status, message_in, next_page};
use super::http::{HttpRequest, HttpResponse};
use super::runtime::HostingRuntime;
use super::types::{
    HostingAuthentication, HostingInstance, HostingIssue, HostingOwner, HostingRepository,
    HostingService, HostingUser, HostingVisibility,
};

/// 每次请求前获取访问令牌的异步提供方抽象（由调用方负责缓存与到期续期）。
pub trait TokenProvider: Send + Sync {
    /// 获取本次请求应使用的访问令牌；支持响应取消令牌提前中止。
    fn token(
        &self,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<String, HostingError>> + Send + '_>>;
}

/// 持有固定令牌字符串的静态提供方；其 `Debug` 实现会对令牌脱敏。
#[derive(Clone)]
pub struct StaticTokenProvider {
    /// 原始访问令牌。
    token: String,
}

impl StaticTokenProvider {
    /// 使用固定令牌构造静态提供方。
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
        }
    }
}

impl fmt::Debug for StaticTokenProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StaticTokenProvider")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl TokenProvider for StaticTokenProvider {
    fn token(
        &self,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<String, HostingError>> + Send + '_>> {
        let token = self.token.clone();

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            Ok(token)
        })
    }
}

/// 单个账号针对特定托管实例的 REST API 客户端。
///
/// 令牌仅通过请求头传递，绝不写入 URL、诊断日志或错误消息。
pub struct HostingClient {
    /// 账号所属的托管实例。
    pub instance: HostingInstance,

    /// 账号认证方式，用于决定 GitLab 令牌放在 `PRIVATE-TOKEN` 还是 `Authorization: Bearer`。
    authentication: HostingAuthentication,

    /// 每次请求前动态提供令牌的回调端口。
    token_provider: Arc<dyn TokenProvider>,

    /// 共用的传输端口与 GitLab 项目编号缓存。
    runtime: Arc<HostingRuntime>,
}

impl HostingClient {
    /// 使用固定令牌创建客户端（GitLab 默认按个人访问令牌写入 `PRIVATE-TOKEN` 头）。
    pub fn with_static_token(
        instance: HostingInstance,
        token: impl Into<String>,
        runtime: Arc<HostingRuntime>,
    ) -> Self {
        Self::new(
            instance,
            HostingAuthentication::PersonalAccessToken,
            runtime,
            Arc::new(StaticTokenProvider::new(token)),
        )
    }

    /// 使用自定义认证方式与动态令牌提供方创建客户端。
    pub fn new(
        instance: HostingInstance,
        authentication: HostingAuthentication,
        runtime: Arc<HostingRuntime>,
        token_provider: Arc<dyn TokenProvider>,
    ) -> Self {
        Self {
            instance,
            authentication,
            token_provider,
            runtime,
        }
    }

    /// 读取当前令牌对应的托管用户信息；GitLab 收到 404 时按 API v4 不兼容处理。
    pub async fn current_user(&self, cancel: CancelToken) -> Result<HostingUser, HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                let (user, _) = self
                    .send_json::<GitHubUser>("GET", "user", &[], None, cancel)
                    .await?;

                Ok(HostingUser {
                    username: user.login,
                    name: user.name,
                    avatar_url: None,
                })
            }

            HostingService::GitLab => {
                match self
                    .send_json::<GitLabUser>("GET", "user", &[], None, cancel)
                    .await
                {
                    Ok((user, _)) => Ok(HostingUser {
                        username: user.username,
                        name: user.name,
                        avatar_url: None,
                    }),

                    // GitLab 9.0 以前没有 API v4，或部署路径填写有误时均会返回 404。
                    Err(HostingError::NotFound(_)) => {
                        Err(HostingError::Incompatible(self.instance.display_name()))
                    }

                    Err(err) => Err(err),
                }
            }
        }
    }

    /// 列出可新建仓库的所有者：当前账号本人在前，随后为 GitHub 组织或 GitLab Group。
    pub async fn owners(&self, cancel: CancelToken) -> Result<Vec<HostingOwner>, HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                let user = self.current_user(cancel.clone()).await?;
                let query = vec![("per_page".to_owned(), "100".to_owned())];
                let (organizations, _) = self
                    .send_json::<Vec<GitHubOrganization>>("GET", "user/orgs", &query, None, cancel)
                    .await?;

                let mut owners = Vec::with_capacity(1 + organizations.len());

                owners.push(HostingOwner {
                    id: user.username.clone(),
                    path: user.username,
                    is_user: true,
                });

                for org in organizations {
                    owners.push(HostingOwner {
                        id: org.login.clone(),
                        path: org.login,
                        is_user: false,
                    });
                }

                Ok(owners)
            }

            HostingService::GitLab => {
                let query = vec![("per_page".to_owned(), "100".to_owned())];
                let (namespaces, _) = self
                    .send_json::<Vec<GitLabNamespace>>("GET", "namespaces", &query, None, cancel)
                    .await?;

                let mut owners: Vec<HostingOwner> = namespaces
                    .into_iter()
                    .map(|ns| HostingOwner {
                        id: ns.id.to_string(),
                        path: ns.full_path,
                        is_user: ns.kind == "user",
                    })
                    .collect();

                // 保持各组内部顺序的同时将个人命名空间排在最前。
                owners.sort_by_key(|owner| !owner.is_user);

                Ok(owners)
            }
        }
    }

    /// 判断远端项目是否已存在；不可见或返回 404 的项目视为不存在，其余错误原样上抛。
    pub async fn repository_exists(
        &self,
        project: &str,
        cancel: CancelToken,
    ) -> Result<bool, HostingError> {
        let path = match self.instance.service {
            HostingService::GitHub => github_repository_path(project),
            HostingService::GitLab => gitlab_project_path(project),
        };

        match self.perform_no_body("GET", &path, None, cancel).await {
            Ok(()) => Ok(true),
            Err(HostingError::NotFound(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// 在指定所有者下新建空的远端仓库。
    pub async fn create_repository(
        &self,
        name: &str,
        description: &str,
        visibility: HostingVisibility,
        owner: &HostingOwner,
        cancel: CancelToken,
    ) -> Result<HostingRepository, HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                let payload = serde_json::to_vec(&GitHubNewRepository {
                    name,
                    description,
                    is_private: visibility != HostingVisibility::Public,
                })
                .map_err(|err| HostingError::Incompatible(err.to_string()))?;

                let path = if owner.is_user {
                    "user/repos".to_owned()
                } else {
                    format!("orgs/{}/repos", encoded_segment(&owner.id))
                };

                let (created, _) = self
                    .send_json::<GitHubCreatedRepository>("POST", &path, &[], Some(payload), cancel)
                    .await?;

                Ok(HostingRepository {
                    project: created.full_name,
                    web_url: created.html_url,
                    https_url: created.clone_url,
                })
            }

            HostingService::GitLab => {
                let namespace_id = owner.id.parse::<i64>().unwrap_or(0);

                let payload = serde_json::to_vec(&GitLabNewProject {
                    name,
                    path: name,
                    namespace_id,
                    description,
                    visibility: visibility.as_str(),
                })
                .map_err(|err| HostingError::Incompatible(err.to_string()))?;

                let (created, _) = self
                    .send_json::<GitLabCreatedProject>(
                        "POST",
                        "projects",
                        &[],
                        Some(payload),
                        cancel,
                    )
                    .await?;

                Ok(HostingRepository {
                    project: created.path_with_namespace,
                    web_url: created.web_url,
                    https_url: created.http_url_to_repo,
                })
            }
        }
    }

    /// 逐页读取项目全部成员；GitHub 取可指派用户，GitLab 取成员并仅保留 `active` 状态。
    pub async fn members(
        &self,
        project: &str,
        cancel: CancelToken,
    ) -> Result<Vec<HostingUser>, HostingError> {
        let mut members = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            match self.instance.service {
                HostingService::GitHub => {
                    let path = format!("{}/assignees", github_repository_path(project));
                    let (items, next) = self
                        .send_json::<Vec<GitHubUserReference>>(
                            "GET",
                            &path,
                            &query,
                            None,
                            cancel.clone(),
                        )
                        .await?;

                    for item in items {
                        members.push(HostingUser {
                            username: item.login,
                            name: None,
                            avatar_url: item.avatar_url,
                        });
                    }

                    page = next;
                }

                HostingService::GitLab => {
                    let path = format!("{}/users", gitlab_project_path(project));
                    let (items, next) = self
                        .send_json::<Vec<GitLabMember>>("GET", &path, &query, None, cancel.clone())
                        .await?;

                    for item in items {
                        if item.state == "active" {
                            members.push(HostingUser {
                                username: item.username,
                                name: item.name,
                                avatar_url: item.avatar_url,
                            });
                        }
                    }

                    page = next;
                }
            }
        }

        Ok(members)
    }

    /// 读取最近更新的一百条打开状态 Issue；GitHub 会过滤掉自带 `pull_request` 字段的 PR 条目。
    pub async fn open_issues(
        &self,
        project: &str,
        cancel: CancelToken,
    ) -> Result<Vec<HostingIssue>, HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                let path = format!("{}/issues", github_repository_path(project));
                let query = vec![
                    ("state".to_owned(), "open".to_owned()),
                    ("sort".to_owned(), "updated".to_owned()),
                    ("per_page".to_owned(), "100".to_owned()),
                ];

                let (items, _) = self
                    .send_json::<Vec<GitHubIssue>>("GET", &path, &query, None, cancel)
                    .await?;

                Ok(items
                    .into_iter()
                    .filter(|issue| issue.pull_request.is_none())
                    .map(|issue| HostingIssue {
                        number: issue.number,
                        title: issue.title,
                    })
                    .collect())
            }

            HostingService::GitLab => {
                let path = format!("{}/issues", gitlab_project_path(project));
                let query = vec![
                    ("state".to_owned(), "opened".to_owned()),
                    ("order_by".to_owned(), "updated_at".to_owned()),
                    ("per_page".to_owned(), "100".to_owned()),
                ];

                let (items, _) = self
                    .send_json::<Vec<GitLabIssue>>("GET", &path, &query, None, cancel)
                    .await?;

                Ok(items
                    .into_iter()
                    .map(|issue| HostingIssue {
                        number: issue.iid,
                        title: issue.title,
                    })
                    .collect())
            }
        }
    }

    /// 读取纯文本响应体（如作业日志）；遇到 3xx 重定向时以不带任何令牌与自定义头的全新请求读取目标地址。
    pub(super) async fn text(
        &self,
        path: &str,
        cancel: CancelToken,
    ) -> Result<String, HostingError> {
        let known_path = self.known_gitlab_project_path(path);
        let token = self.token_provider.token(cancel.clone()).await?;
        let mut request = self.make_request("GET", &known_path, &[], None, &token)?;

        request.set_header("Accept", "*/*");
        request.follows_redirects = false;

        let request_url = request.url.clone();

        let mut http = self
            .runtime
            .transport()
            .send(request, cancel.clone())
            .await?;

        if (300..400).contains(&http.status_code)
            && let Some(location) = http.header("location")
            && let Ok(base_url) = Url::parse(&request_url)
            && let Ok(resolved) = base_url.join(location)
        {
            let redirect_request = HttpRequest {
                url: resolved.into(),
                method: "GET".to_owned(),
                headers: Vec::new(),
                body: None,
                reloads_cache: true,
                follows_redirects: true,
            };

            http = self
                .runtime
                .transport()
                .send(redirect_request, cancel)
                .await?;
        }

        if !(200..300).contains(&http.status_code) {
            emit_diagnostic(
                "HostingClient",
                DiagnosticLevel::Error,
                "托管服务的文本读取失败",
                &[DiagnosticEntry {
                    label: "status".to_owned(),
                    value: DiagnosticField::Public(http.status_code.to_string()),
                }],
            );

            return Err(classify_status(
                http.status_code,
                &http.body,
                &http,
                now_epoch_secs(),
            ));
        }

        Ok(String::from_utf8_lossy(&http.body).into_owned())
    }

    /// 仅在与托管实例同主机时附带认证头安全读取原始二进制资源；跨域、404/410 或超出 `max_bytes` 时返回 `Ok(None)`。
    pub async fn same_host_bytes(
        &self,
        url: &str,
        max_bytes: usize,
        cancel: CancelToken,
    ) -> Result<Option<Vec<u8>>, HostingError> {
        if cancel.is_cancelled() {
            return Err(HostingError::Cancelled);
        }

        let Some(target_url) = self.validated_same_host_url(url) else {
            return Ok(None);
        };

        let token = self.token_provider.token(cancel.clone()).await?;
        let mut request = HttpRequest::new(target_url.as_str(), true);
        request.follows_redirects = false;
        request.set_header("Accept", "*/*");
        request.set_header("User-Agent", "Spooky");
        self.apply_auth_header(&mut request, &token);

        let mut http = self
            .runtime
            .transport()
            .send(request, cancel.clone())
            .await?;

        // 遇到 3xx 重定向时剥离认证头并只跟随至合法 HTTP(S) 地址，防止令牌泄露给第三方主机。
        if (300..400).contains(&http.status_code) {
            let Some(location) = http.header("location") else {
                return Ok(None);
            };

            let Ok(resolved) = target_url.join(location) else {
                return Ok(None);
            };

            if !is_http_or_https(&resolved) {
                return Ok(None);
            }

            let mut redirect_request = HttpRequest::new(resolved, true);
            redirect_request.follows_redirects = true;
            redirect_request.set_header("Accept", "*/*");
            redirect_request.set_header("User-Agent", "Spooky");

            http = self
                .runtime
                .transport()
                .send(redirect_request, cancel)
                .await?;
        }

        if matches!(http.status_code, 404 | 410) {
            return Ok(None);
        }

        if !(200..300).contains(&http.status_code) {
            emit_diagnostic(
                "HostingClient",
                DiagnosticLevel::Error,
                "托管服务的同源资源读取失败",
                &[DiagnosticEntry {
                    label: "status".to_owned(),
                    value: DiagnosticField::Public(http.status_code.to_string()),
                }],
            );

            return Err(classify_status(
                http.status_code,
                &http.body,
                &http,
                now_epoch_secs(),
            ));
        }

        if http.body.len() > max_bytes {
            return Ok(None);
        }

        Ok(Some(http.body))
    }

    /// 无返回值请求通道：执行请求并校验 2xx 状态码。
    pub(super) async fn perform_no_body(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let _ = self.perform_raw(method, path, &[], body, cancel).await?;
        Ok(())
    }

    /// 发送请求并反序列化 JSON 响应体，同时返回分页下一页页码。
    pub(super) async fn send_json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        body: Option<Vec<u8>>,
        cancel: CancelToken,
    ) -> Result<(T, Option<i64>), HostingError> {
        let http = self.perform_raw(method, path, query, body, cancel).await?;
        let next = next_page(&http);

        match serde_json::from_slice::<T>(&http.body) {
            Ok(value) => Ok((value, next)),

            Err(err) => {
                emit_diagnostic(
                    "HostingClient",
                    DiagnosticLevel::Error,
                    "托管服务 API 的响应无法解析",
                    &[DiagnosticEntry {
                        label: "method".to_owned(),
                        value: DiagnosticField::Public(method.to_owned()),
                    }],
                );

                Err(HostingError::Incompatible(err.to_string()))
            }
        }
    }

    /// 发出请求并校验 2xx；遇到 GitLab 编码路径 404 时按搜索到的项目编号重试一次。
    async fn perform_raw(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        body: Option<Vec<u8>>,
        cancel: CancelToken,
    ) -> Result<HttpResponse, HostingError> {
        let resolved_path = self.known_gitlab_project_path(path);

        match self
            .transfer(method, &resolved_path, query, body.clone(), cancel.clone())
            .await
        {
            Ok(http) => Ok(http),

            Err(HostingError::NotFound(message)) => {
                let Some(retry_path) = self
                    .gitlab_project_id_path(&resolved_path, cancel.clone())
                    .await?
                else {
                    return Err(HostingError::NotFound(message));
                };

                self.transfer(method, &retry_path, query, body, cancel)
                    .await
            }

            Err(err) => Err(err),
        }
    }

    /// 构造带认证头的 HTTP 请求并交给传输层执行，非 2xx 状态记录脱敏诊断日志并分类抛出。
    async fn transfer(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        body: Option<Vec<u8>>,
        cancel: CancelToken,
    ) -> Result<HttpResponse, HostingError> {
        let token = self.token_provider.token(cancel.clone()).await?;
        let request = self.make_request(method, path, query, body, &token)?;
        let http = self.runtime.transport().send(request, cancel).await?;

        if !(200..300).contains(&http.status_code) {
            emit_diagnostic(
                "HostingClient",
                DiagnosticLevel::Error,
                "托管服务 API 请求失败",
                &[
                    DiagnosticEntry {
                        label: "method".to_owned(),
                        value: DiagnosticField::Public(method.to_owned()),
                    },
                    DiagnosticEntry {
                        label: "status".to_owned(),
                        value: DiagnosticField::Public(http.status_code.to_string()),
                    },
                ],
            );

            return Err(classify_status(
                http.status_code,
                &http.body,
                &http,
                now_epoch_secs(),
            ));
        }

        Ok(http)
    }

    /// 组装 API 请求：按服务类型与认证方式设置请求头与版本头。
    fn make_request(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        body: Option<Vec<u8>>,
        token: &str,
    ) -> Result<HttpRequest, HostingError> {
        let url = build_api_url(&self.instance, path, query)?;
        let has_body = body.is_some();

        let mut request = HttpRequest::new(url, true);
        request.method = method.to_owned();
        request.body = body;
        request.set_header("Accept", "application/json");
        request.set_header("User-Agent", "Spooky");

        if has_body {
            request.set_header("Content-Type", "application/json");
        }

        self.apply_auth_header(&mut request, token);

        if self.instance.service == HostingService::GitHub {
            request.set_header("Accept", "application/vnd.github+json");
            request.set_header("X-GitHub-Api-Version", "2022-11-28");
        }

        Ok(request)
    }

    /// 校验目标 URL 为 `http`/`https` 且主机（忽略大小写）与端口均与实例 `web_url` 一致。
    fn validated_same_host_url(&self, raw: &str) -> Option<Url> {
        let target = Url::parse(raw).ok()?;

        if !is_http_or_https(&target) {
            return None;
        }

        let instance_url = Url::parse(&self.instance.web_url).ok()?;
        let target_host = target.host_str()?;
        let instance_host = instance_url.host_str()?;

        if target_host.is_empty() || !target_host.eq_ignore_ascii_case(instance_host) {
            return None;
        }

        if target.port_or_known_default() != instance_url.port_or_known_default() {
            return None;
        }

        Some(target)
    }

    /// 按服务类型与认证方式为请求附加认证头。
    fn apply_auth_header(&self, request: &mut HttpRequest, token: &str) {
        match self.instance.service {
            HostingService::GitHub => {
                request.set_header("Authorization", format!("Bearer {token}"));
            }

            // 密码登录获取的是 OAuth 令牌，按 Bearer 方式提交给 GitLab。
            HostingService::GitLab if self.authentication == HostingAuthentication::Password => {
                request.set_header("Authorization", format!("Bearer {token}"));
            }

            HostingService::GitLab => {
                request.set_header("PRIVATE-TOKEN", token);
            }
        }
    }

    /// 若此前已记住该项目路径对应的 GitLab 数字编号，则替换为 `projects/<id>...` 形式。
    fn known_gitlab_project_path(&self, path: &str) -> String {
        // 加锁前先执行无锁快速路径检查，绝大多数非编码路径直接返回。
        if self.instance.service != HostingService::GitLab
            || !path.starts_with("projects/")
            || !path.contains("%2F")
        {
            return path.to_owned();
        }

        let Some((project, rest)) = encoded_gitlab_project(path) else {
            return path.to_owned();
        };

        if let Some(id) = self
            .runtime
            .cached_gitlab_project_id(&self.instance, &project)
        {
            return format!("projects/{id}{rest}");
        }

        path.to_owned()
    }

    /// 编码后的 GitLab 项目路径返回 404 时，按名称搜索项目编号并写入缓存，返回替换编号后的路径。
    async fn gitlab_project_id_path(
        &self,
        path: &str,
        cancel: CancelToken,
    ) -> Result<Option<String>, HostingError> {
        if self.instance.service != HostingService::GitLab {
            return Ok(None);
        }

        let Some((project, rest)) = encoded_gitlab_project(path) else {
            return Ok(None);
        };

        let name = project
            .rsplit('/')
            .find(|segment| !segment.is_empty())
            .unwrap_or(&project);

        let query = vec![
            ("search".to_owned(), name.to_owned()),
            ("per_page".to_owned(), "100".to_owned()),
        ];

        let http = self
            .transfer("GET", "projects", &query, None, cancel)
            .await?;

        let projects: Vec<GitLabSearchProject> = serde_json::from_slice(&http.body)
            .map_err(|err| HostingError::Incompatible(err.to_string()))?;

        let expected = project.to_lowercase();
        let matched = projects.into_iter().find(|candidate| {
            candidate
                .path_with_namespace
                .as_deref()
                .is_some_and(|full_path| full_path.to_lowercase() == expected)
        });

        let Some(found) = matched else {
            return Ok(None);
        };

        self.runtime
            .cache_gitlab_project_id(&self.instance, &project, found.id);

        Ok(Some(format!("projects/{}{rest}", found.id)))
    }
}

/// 判断 URL 协议是否为 `http` 或 `https` 且含有非空主机名。
fn is_http_or_https(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|host| !host.is_empty())
}

/// 从 `projects/<encoded_path>/...` 中拆出解码后的完整项目路径与剩余后缀。
fn encoded_gitlab_project(path: &str) -> Option<(String, String)> {
    let tail = path.strip_prefix("projects/")?;

    let (segment, rest) = match tail.find('/') {
        Some(index) => (&tail[..index], &tail[index..]),
        None => (tail, ""),
    };

    if !segment.contains("%2F") {
        return None;
    }

    let project = percent_decode_utf8(segment)?;
    Some((project, rest.to_owned()))
}

/// 读取当前本机 Unix 时间戳（秒），用于推算令牌到期与 `Retry-After` 相对秒数。
pub(crate) fn now_epoch_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// 辅助函数：将解码失败的响应体原文提取后包装为 `Incompatible` 错误。
pub(crate) fn incompatible_body_error(data: &[u8]) -> HostingError {
    HostingError::Incompatible(message_in(data))
}

/// 序列化 JSON 请求体，失败时归类为协议不兼容错误。
pub(super) fn serialize_json<T: Serialize>(value: &T) -> Result<Vec<u8>, HostingError> {
    serde_json::to_vec(value).map_err(|err| HostingError::Incompatible(err.to_string()))
}

/// 校验托管服务外链（PR / MR 与检查项）：须是不含未编码空白、控制字符或非法 URI 字符的带主机名 HTTP(S) 绝对地址。
pub(super) fn check_web_url(raw: Option<&str>) -> Option<String> {
    let text = raw?;

    let has_invalid_char = text.bytes().any(|b| {
        b <= 0x20
            || b >= 0x7F
            || matches!(
                b,
                b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}'
            )
    });

    if has_invalid_char {
        return None;
    }

    let parsed = Url::parse(text).ok()?;
    let scheme = parsed.scheme();

    if scheme != "http" && scheme != "https" {
        return None;
    }

    if parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }

    Some(parsed.into())
}

/// GitHub `GET /user` 响应字段。
#[derive(Deserialize)]
struct GitHubUser {
    /// 登录名。
    login: String,

    /// 显示名。
    name: Option<String>,
}

/// GitLab `GET /user` 响应字段。
#[derive(Deserialize)]
struct GitLabUser {
    /// 登录名。
    username: String,

    /// 显示名。
    name: Option<String>,
}

/// GitHub 组织项。
#[derive(Deserialize)]
struct GitHubOrganization {
    /// 组织登录名。
    login: String,
}

/// GitLab 命名空间项。
#[derive(Deserialize)]
struct GitLabNamespace {
    /// 命名空间数字编号。
    id: i64,

    /// 完整路径。
    full_path: String,

    /// 命名空间种类（`user` 或 `group`）。
    kind: String,
}

/// GitHub 新建仓库请求体。
#[derive(Serialize)]
struct GitHubNewRepository<'a> {
    /// 仓库名。
    name: &'a str,

    /// 仓库描述。
    description: &'a str,

    /// 是否私有。
    #[serde(rename = "private")]
    is_private: bool,
}

/// GitHub 新建仓库响应体。
#[derive(Deserialize)]
struct GitHubCreatedRepository {
    /// `owner/repo`。
    full_name: String,

    /// 网页地址。
    html_url: Option<String>,

    /// HTTPS 克隆地址。
    clone_url: String,
}

/// GitLab 新建项目请求体。
#[derive(Serialize)]
struct GitLabNewProject<'a> {
    /// 项目名称。
    name: &'a str,

    /// 项目路径段。
    path: &'a str,

    /// 所属命名空间编号。
    namespace_id: i64,

    /// 项目描述。
    description: &'a str,

    /// 可见性字符串。
    visibility: &'a str,
}

/// GitLab 新建项目响应体。
#[derive(Deserialize)]
struct GitLabCreatedProject {
    /// 含命名空间的完整路径。
    path_with_namespace: String,

    /// 网页地址。
    web_url: Option<String>,

    /// HTTPS 克隆地址。
    http_url_to_repo: String,
}

/// GitHub 用户引用对象。
#[derive(Deserialize)]
struct GitHubUserReference {
    /// 登录名。
    login: String,

    /// 头像地址。
    avatar_url: Option<String>,
}

/// GitLab 项目成员响应条目。
#[derive(Deserialize)]
struct GitLabMember {
    /// 登录名。
    username: String,

    /// 显示名。
    name: Option<String>,

    /// 账号状态（有效为 `active`）。
    state: String,

    /// 头像地址。
    avatar_url: Option<String>,
}

/// GitHub Issue 响应条目（包含可能混入的 PR）。
#[derive(Deserialize)]
struct GitHubIssue {
    /// Issue 编号。
    number: i64,

    /// Issue 标题。
    title: String,

    /// 若存在且非 null，说明该条目实际上是 Pull Request。
    pull_request: Option<serde_json::Value>,
}

/// GitLab Issue 响应条目。
#[derive(Deserialize)]
struct GitLabIssue {
    /// 项目内编号。
    iid: i64,

    /// Issue 标题。
    title: String,
}

/// GitLab 项目搜索条目（仅提取编号与完整路径）。
#[derive(Deserialize)]
struct GitLabSearchProject {
    /// 项目数字编号。
    id: i64,

    /// 含命名空间的完整路径。
    path_with_namespace: Option<String>,
}
