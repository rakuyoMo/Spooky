//! 宿主机网络可达性监听端口，供本机仓库自动获取（`AutoFetchEngine`）判断网络就绪状态。

use std::sync::atomic::{AtomicBool, Ordering};

/// 宿主机网络连通性监视端口。
pub trait NetworkMonitorPort: Send + Sync + 'static {
    /// 启动底层系统网络状态监听（幂等）。
    fn start(&self);

    /// 停止底层系统网络状态监听并释放系统订阅资源（幂等）。
    fn stop(&self);

    /// 返回当前系统网络路径是否处于可用（已连接）状态。
    fn is_satisfied(&self) -> bool;
}

/// 始终报告网络可达的轻量默认实现，供无头测试或不支持系统网络通知的环境使用。
#[derive(Debug, Default)]
pub struct AlwaysSatisfiedNetworkMonitor {
    /// 记录是否已调用 `start`。
    started: AtomicBool,
}

impl AlwaysSatisfiedNetworkMonitor {
    /// 创建默认网络监视器实例。
    pub const fn new() -> Self {
        Self {
            started: AtomicBool::new(false),
        }
    }

    /// 返回监视器当前是否处于已启动状态。
    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }
}

impl NetworkMonitorPort for AlwaysSatisfiedNetworkMonitor {
    fn start(&self) {
        self.started.store(true, Ordering::Release);
    }

    fn stop(&self) {
        self.started.store(false, Ordering::Release);
    }

    fn is_satisfied(&self) -> bool {
        true
    }
}
