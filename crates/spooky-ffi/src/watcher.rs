//! 跨平台本机工作区文件监听器的 UniFFI 导出层。

use std::sync::Arc;

use spooky_core::watcher::{FileWatcher, FileWatcherSink};

/// 宿主侧实现的工作区文件变更回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiFileWatcherSink: Send + Sync {
    /// 当防抖窗口结束且存在待处理文件系统变更时触发。
    fn on_change(&self);
}

/// 跨平台本机工作区文件监听器的 UniFFI 导出对象。
#[derive(uniffi::Object)]
pub struct FfiFileWatcher {
    /// 底层跨平台本机文件监听器实例。
    inner: FileWatcher,
}

#[uniffi::export]
impl FfiFileWatcher {
    /// 使用默认防抖窗口启动指定工作区目录的文件监听。
    #[uniffi::constructor]
    pub fn start(path: String, sink: Box<dyn FfiFileWatcherSink>) -> Arc<Self> {
        let adapter = Arc::new(FfiFileWatcherSinkAdapter { inner: sink });
        let inner = FileWatcher::start(&path, adapter);

        Arc::new(Self { inner })
    }

    /// 同步停止底层文件监听并等待其他线程上的在途回调退出。
    pub fn stop(&self) {
        self.inner.stop();
    }
}

/// 将 `FfiFileWatcherSink` 回调接口适配为 `spooky_core::watcher::FileWatcherSink`。
struct FfiFileWatcherSinkAdapter {
    /// 宿主侧提供的文件变更回调实现。
    inner: Box<dyn FfiFileWatcherSink>,
}

impl FileWatcherSink for FfiFileWatcherSinkAdapter {
    fn on_change(&self) {
        self.inner.on_change();
    }
}
