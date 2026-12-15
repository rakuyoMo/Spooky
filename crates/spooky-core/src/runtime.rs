//! 共享 Tokio 多线程异步运行时与无锁协作取消令牌。

use std::future::Future;
use std::sync::{Arc, OnceLock};

use tokio::runtime::{Builder, Runtime};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// 全局共享多线程异步运行时实例。
static SHARED_RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// 获取全局共享的 Tokio 多线程运行时，首次调用时惰性初始化。
pub fn runtime() -> &'static Runtime {
    SHARED_RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .enable_all()
            .thread_name("spooky-rt")
            .build()
            .expect("failed to initialize shared tokio runtime")
    })
}

/// 在全局共享运行时上派生异步任务。
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    runtime().spawn(future)
}

/// 支持同步触发、多等待者唤醒且无订阅竞态的协作取消令牌。
#[derive(Clone, Debug)]
pub struct CancelToken {
    /// 广播取消状态的 watch 发送端（`false` 表示未取消，`true` 表示已取消）。
    sender: Arc<watch::Sender<bool>>,
}

impl CancelToken {
    /// 创建初始处于未取消状态的令牌。
    pub fn new() -> Self {
        let (sender, _) = watch::channel(false);

        Self {
            sender: Arc::new(sender),
        }
    }

    /// 同步幂等地触发取消，并唤醒所有正在等待该令牌的任务。
    pub fn cancel(&self) {
        self.sender.send_if_modified(|cancelled| {
            if *cancelled {
                return false;
            }

            *cancelled = true;
            true
        });
    }

    /// 检查令牌是否已被取消。
    pub fn is_cancelled(&self) -> bool {
        *self.sender.borrow()
    }

    /// 异步挂起直到令牌被取消；若在调用前已取消则立即返回。
    pub async fn cancelled(&self) {
        let mut receiver = self.sender.subscribe();

        if *receiver.borrow_and_update() {
            return;
        }

        let _ = receiver.wait_for(|&cancelled| cancelled).await;
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Barrier;

    use super::*;

    #[test]
    fn pre_cancelled_token_returns_immediately() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());

        token.cancel();
        assert!(token.is_cancelled());

        // 幂等重复触发不应改变状态或触发异常。
        token.cancel();
        assert!(token.is_cancelled());

        runtime().block_on(async {
            token.cancelled().await;
        });
    }

    #[test]
    fn concurrent_cancel_wakes_all_waiters_and_spawn_runs() {
        let token = CancelToken::new();
        let completed = Arc::new(AtomicUsize::new(0));
        let waiter_count = 4usize;

        runtime().block_on(async {
            let ready = Arc::new(Barrier::new(waiter_count + 1));
            let mut handles = Vec::with_capacity(waiter_count);

            for _ in 0..waiter_count {
                let waiter_token = token.clone();
                let waiter_ready = Arc::clone(&ready);
                let waiter_completed = Arc::clone(&completed);

                handles.push(spawn(async move {
                    waiter_ready.wait().await;
                    waiter_token.cancelled().await;
                    waiter_completed.fetch_add(1, Ordering::SeqCst);
                }));
            }

            // 等待全部协程就位后再触发一次取消，验证全部等待者均被唤醒。
            ready.wait().await;
            token.cancel();

            for handle in handles {
                handle.await.expect("spawned waiter should finish");
            }
        });

        assert!(token.is_cancelled());
        assert_eq!(completed.load(Ordering::SeqCst), waiter_count);
    }
}
