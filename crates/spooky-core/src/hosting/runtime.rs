//! 托管运行时环境：持有共享 HTTP 传输端口与跨请求复用的 GitLab 项目编号缓存。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::error::HostingError;
use super::http::{HttpTransport, ReqwestHttpTransport};
use super::types::HostingInstance;

/// 一组托管客户端共用的 HTTP 传输层与 GitLab 项目编号缓存。
pub struct HostingRuntime {
    /// 发送 HTTP 请求的传输端口。
    transport: Arc<dyn HttpTransport>,

    /// 反向代理解码 `%2F` 导致编码路径 404 时，按实例缓存查到的项目编号。
    gitlab_project_ids: Mutex<HashMap<(HostingInstance, String), i64>>,
}

impl HostingRuntime {
    /// 使用默认跨平台 `ReqwestHttpTransport` 创建托管运行时。
    pub fn new() -> Result<Self, HostingError> {
        let transport = Arc::new(ReqwestHttpTransport::new()?);
        Ok(Self::with_transport(transport))
    }

    /// 使用注入的自定义 `HttpTransport` 创建托管运行时（供宿主平台适配器或测试替换）。
    pub fn with_transport(transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            transport,
            gitlab_project_ids: Mutex::new(HashMap::new()),
        }
    }

    /// 获取当前运行时持有的 HTTP 传输实现。
    pub fn transport(&self) -> &Arc<dyn HttpTransport> {
        &self.transport
    }

    /// 查询指定实例与项目路径对应的已缓存 GitLab 项目编号。
    pub(crate) fn cached_gitlab_project_id(
        &self,
        instance: &HostingInstance,
        project: &str,
    ) -> Option<i64> {
        let guard = self
            .gitlab_project_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        guard.get(&(instance.clone(), project.to_owned())).copied()
    }

    /// 写入指定实例与项目路径的 GitLab 项目编号缓存。
    pub(crate) fn cache_gitlab_project_id(
        &self,
        instance: &HostingInstance,
        project: &str,
        id: i64,
    ) {
        let mut guard = self
            .gitlab_project_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        guard.insert((instance.clone(), project.to_owned()), id);
    }
}
