//! 协作取消令牌的 UniFFI 导出层。

use std::sync::Arc;

use spooky_core::runtime::CancelToken;

/// 暴露给宿主层的协作取消令牌 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiCancelToken {
    /// 底层跨平台无锁取消令牌。
    inner: CancelToken,
}

#[uniffi::export]
impl FfiCancelToken {
    /// 创建初始处于未取消状态的取消令牌。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: CancelToken::new(),
        })
    }

    /// 同步幂等地触发取消，并唤醒全部异步等待者。
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    /// 检查令牌是否已被取消。
    pub fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
}

impl FfiCancelToken {
    /// 取出底层 `CancelToken` 句柄，供同 crate 内异步执行器直接等待取消信号。
    pub(crate) fn inner(&self) -> CancelToken {
        self.inner.clone()
    }
}

impl Default for FfiCancelToken {
    fn default() -> Self {
        Self {
            inner: CancelToken::new(),
        }
    }
}
