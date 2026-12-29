//! 服务器仓库本机位置查找、SMB / SSHFS 挂载与系统网络卷变更观察端口。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use crate::engine::mount_state::{
    FolderProbeKind, LocalLocationFailureReason, RemoteMount, RemoteMountMethod,
};
use crate::git::GitRunner;
use crate::runtime::CancelToken;

use super::PlatformFuture;

/// 服务器仓库目录本机挂载探测与执行端口，对接 `MountStateEngine` 与 `ShowInFinderFlowEngine`。
pub trait MountPort: Send + Sync + 'static {
    /// 检测指定 SSH 主机别名当前可用的挂载方式集合（如 2 秒内可达 TCP 445 则含 `Smb`，检测到 sshfs 工具则含 `Sshfs`）。
    fn available_methods<'a>(
        &'a self,
        host: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, HashSet<RemoteMountMethod>>;

    /// 在本机当前已挂载或已映射的网络卷中定位远端目录，并经远端 `.git` 临时标记文件核对确实是同一目录。
    fn locate_mounted<'a>(
        &'a self,
        host: &'a str,
        remote_path: &'a str,
        runner: &'a GitRunner,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Option<RemoteMount>>;

    /// 挂载远端主机的 SMB 共享：成功后返回不含口令的重新挂载标识（如 UNC `\\server\share` 或 `smb://...`）供下次静默重挂。
    fn mount_smb<'a>(
        &'a self,
        host: &'a str,
        share: Option<&'a str>,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<Option<String>, LocalLocationFailureReason>>;

    /// 使用本机 sshfs（Windows 下如 WinFsp / SSHFS-Win）将远端目录挂载到指定本机目录。
    ///
    /// `allows_interaction` 为 `false` 时强制以非交互批处理模式执行，禁止任何密码或口令弹窗。
    fn mount_sshfs<'a>(
        &'a self,
        host: &'a str,
        remote_path: &'a str,
        local_folder: &'a Path,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), LocalLocationFailureReason>>;

    /// 按指定探测种类同步检查本机文件夹当前是否可用（目录存在或为挂载卷根目录）。
    fn probe_folder(&self, folder: &Path, kind: FolderProbeKind) -> bool;
}

/// 一次系统卷挂载 / 卸载变更观察的取消令牌。
pub trait VolumeObserverToken: Send + Sync {
    /// 停止观察并释放底层系统通知或消息窗口句柄（幂等）。
    fn stop(&self);
}

/// 系统网络卷或映射驱动器挂载与卸载事件观察端口。
pub trait VolumeObserverPort: Send + Sync + 'static {
    /// 开始观察系统卷挂载与卸载变化；变化发生时调用 `on_change` 通知会话触发 `MountStateEngine::volumes_changed`。
    fn observe_volume_changes(
        &self,
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn VolumeObserverToken>;
}

/// 不注册任何系统通知的空卷观察器实现，供无头引擎与单元测试使用。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopVolumeObserver;

/// 空观察令牌。
struct NoopVolumeToken;

impl VolumeObserverToken for NoopVolumeToken {
    fn stop(&self) {}
}

impl NoopVolumeObserver {
    /// 创建空卷观察器实例。
    pub const fn new() -> Self {
        Self
    }
}

impl VolumeObserverPort for NoopVolumeObserver {
    fn observe_volume_changes(
        &self,
        _on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn VolumeObserverToken> {
        Box::new(NoopVolumeToken)
    }
}
