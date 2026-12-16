//! 跨连接共享的 SSH 异步并发配额管理器：主机并发槽位、仓库串行写锁与可重入写事务。

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::Notify;

use crate::runtime::CancelToken;

use super::DEFAULT_MAX_HOST_COMMANDS;

/// 排队等待并发配额或写锁期间被协作取消令牌中止的错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaCancelled;

impl fmt::Display for QuotaCancelled {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ssh quota acquisition cancelled")
    }
}

impl std::error::Error for QuotaCancelled {}

/// 单个等待者在信号量队列中的唤醒状态与已授出标记。
#[derive(Debug)]
struct Waiter {
    /// 是否已由归还路径正式移交一个名额给该等待者。
    granted: AtomicBool,

    /// 专用单播通知器，支持在任意时序下不丢失唤醒信号。
    notify: Notify,
}

/// 信号量内部的可用名额与严格 FIFO 等待队列。
#[derive(Debug)]
struct PermitPoolState {
    /// 当前剩余可直接取用的名额数。
    available: usize,

    /// 严格按先进先出顺序排队的等待者队列。
    waiters: VecDeque<Arc<Waiter>>,
}

/// 支持严格 FIFO 公平性与可取消等待（且保证不丢失唤醒）的异步信号量。
#[derive(Debug)]
struct PermitPool {
    /// 受互斥锁保护的剩余名额与 FIFO 队列。
    state: Mutex<PermitPoolState>,
}

impl PermitPool {
    /// 使用指定总容量创建信号量（至少为 1）。
    fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PermitPoolState {
                available: capacity.max(1),
                waiters: VecDeque::new(),
            }),
        })
    }

    /// 异步申请一个名额；支持在排队前与排队期间响应协作取消令牌。
    async fn acquire(
        self: &Arc<Self>,
        cancel: Option<&CancelToken>,
    ) -> Result<PoolPermit, QuotaCancelled> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(QuotaCancelled);
        }

        let waiter = {
            let mut guard = self.lock_state();

            // 仅当队列为空且有剩余名额时立即授予，避免后来者插队破坏 FIFO 顺序。
            if guard.available > 0 && guard.waiters.is_empty() {
                guard.available -= 1;

                return Ok(PoolPermit {
                    pool: Arc::clone(self),
                });
            }

            let waiter = Arc::new(Waiter {
                granted: AtomicBool::new(false),
                notify: Notify::new(),
            });
            guard.waiters.push_back(Arc::clone(&waiter));
            waiter
        };

        let mut waiter_guard = WaiterGuard {
            pool: Arc::clone(self),
            waiter,
            armed: true,
        };

        loop {
            if waiter_guard.waiter.granted.load(Ordering::Acquire) {
                if cancel.is_some_and(CancelToken::is_cancelled) {
                    return Err(QuotaCancelled);
                }

                waiter_guard.armed = false;

                return Ok(PoolPermit {
                    pool: Arc::clone(self),
                });
            }

            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(QuotaCancelled);
            }

            if let Some(token) = cancel {
                tokio::select! {
                    biased;

                    () = token.cancelled() => return Err(QuotaCancelled),

                    () = waiter_guard.waiter.notify.notified() => {}
                }
            } else {
                waiter_guard.waiter.notify.notified().await;
            }
        }
    }

    /// 归还一个名额：若队列非空则直接唤醒队首等待者，否则增加可用计数。
    fn release(&self) {
        let mut guard = self.lock_state();
        Self::release_locked(&mut guard);
    }

    /// 在已持有状态锁的前提下把名额移交下一个队首等待者或回填可用名额。
    fn release_locked(guard: &mut PermitPoolState) {
        if let Some(front) = guard.waiters.pop_front() {
            front.granted.store(true, Ordering::Release);
            front.notify.notify_one();
        } else {
            guard.available += 1;
        }
    }

    /// 加锁读取内部状态，忽略外部 panic 中毒以保障清理路径。
    fn lock_state(&self) -> MutexGuard<'_, PermitPoolState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 持有单个信号量名额的 RAII 守卫，离开作用域自动归还。
#[derive(Debug)]
struct PoolPermit {
    /// 所属信号量实例。
    pool: Arc<PermitPool>,
}

impl Drop for PoolPermit {
    fn drop(&mut self) {
        self.pool.release();
    }
}

/// 等待期间的取消与并发退避守卫：若归还路径在取消前一瞬已移交名额，则在析构时立即把名额转交给下一个等待者。
struct WaiterGuard {
    /// 所属信号量实例。
    pool: Arc<PermitPool>,

    /// 当前等待者节点。
    waiter: Arc<Waiter>,

    /// 是否尚未将等待者成功转化为正式持有的 `PoolPermit`。
    armed: bool,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        let mut guard = self.pool.lock_state();

        if let Some(position) = guard
            .waiters
            .iter()
            .position(|entry| Arc::ptr_eq(entry, &self.waiter))
        {
            guard.waiters.remove(position);
        }

        // 若移交发生在取消之前，必须顺延归还名额，彻底消除丢失唤醒竞态。
        if self.waiter.granted.load(Ordering::Acquire) {
            PermitPool::release_locked(&mut guard);
        }
    }
}

/// 活跃写事务持有的仓库串行写锁记录。
#[derive(Debug)]
struct ActiveTransaction {
    /// 该事务锁定的规范仓库标识（`<host>\0<path>`）。
    repo_key: String,

    /// 事务生命周期内持有的仓库写锁名额。
    _repo_permit: PoolPermit,
}

/// 跨连接共享配额池的内部状态。
#[derive(Debug)]
struct QuotaPoolInner {
    /// 单台主机默认并发命令槽位上限。
    max_host_commands: usize,

    /// 按主机别名索引的并发命令信号量池。
    hosts: Mutex<HashMap<String, Arc<PermitPool>>>,

    /// 按规范仓库标识索引的串行写锁信号量池（容量恒为 1）。
    repos: Mutex<HashMap<String, Arc<PermitPool>>>,

    /// 单调递增的非零写事务编号生成器。
    next_tx_id: AtomicU64,

    /// 当前正在进行的写事务映射表（`tx_id -> ActiveTransaction`）。
    transactions: Mutex<HashMap<u64, ActiveTransaction>>,
}

/// 一次远端操作持有的并发配额凭据（包含主机槽位与可选的仓库写锁），离开作用域自动释放。
#[derive(Debug)]
pub struct QuotaPermit {
    /// 占用的主机并发槽位。
    _host_permit: PoolPermit,

    /// 占用的仓库串行写锁（仅独立写命令持有，事务内嵌套写命令与只读命令为 `None`）。
    _repo_permit: Option<PoolPermit>,
}

/// 写事务的 RAII 守卫，持有期间允许同一仓库内的嵌套写命令跳过写锁重入，析构时自动释放写锁。
#[derive(Debug)]
pub struct WriteTransaction {
    /// 所属并发配额管理器。
    pool: SshQuotaPool,

    /// 分配的非零唯一事务标识。
    id: u64,

    /// 标识该守卫是否尚未显式结束。
    active: bool,
}

impl WriteTransaction {
    /// 返回写事务分配的唯一非零标识，供嵌套写命令重入时传入。
    pub fn id(&self) -> u64 {
        self.id
    }

    /// 显式结束写事务并立即释放仓库写锁。
    pub fn finish(mut self) {
        if self.active {
            self.active = false;
            self.pool.end_write_transaction(self.id);
        }
    }
}

impl Drop for WriteTransaction {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            self.pool.end_write_transaction(self.id);
        }
    }
}

/// 跨 SSH 连接共享的异步并发配额管理器，控制每主机并发上限与每仓库串行写入。
#[derive(Clone, Debug)]
pub struct SshQuotaPool {
    /// 共享内部状态指针。
    inner: Arc<QuotaPoolInner>,
}

impl Default for SshQuotaPool {
    fn default() -> Self {
        Self::new()
    }
}

impl SshQuotaPool {
    /// 构造默认配额管理器（每台主机最多并发 `DEFAULT_MAX_HOST_COMMANDS = 16` 条命令）。
    pub fn new() -> Self {
        Self::with_max_host_commands(DEFAULT_MAX_HOST_COMMANDS)
    }

    /// 使用自定义单主机最大并发数构造配额管理器（低于 1 时自动钳位为 1）。
    pub fn with_max_host_commands(max_host_commands: usize) -> Self {
        Self {
            inner: Arc::new(QuotaPoolInner {
                max_host_commands: max_host_commands.max(1),
                hosts: Mutex::new(HashMap::new()),
                repos: Mutex::new(HashMap::new()),
                next_tx_id: AtomicU64::new(1),
                transactions: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// 构造规范仓库标识（`<host>\0<path>`），用于在不同子目录别名之间共享同一写锁。
    pub fn repo_key(host: &str, path: &str) -> String {
        format!("{host}\0{path}")
    }

    /// 开启跨多条远端命令的写事务并持有对应仓库写锁，返回唯一非零事务 ID。
    pub async fn begin_write_transaction(
        &self,
        host: &str,
        path: &str,
        cancel_token: Option<&CancelToken>,
    ) -> Result<u64, QuotaCancelled> {
        let key = Self::repo_key(host, path);
        let repo_pool = self.repo_pool(&key);
        let repo_permit = repo_pool.acquire(cancel_token).await?;

        let mut txs = lock_mutex(&self.inner.transactions);
        let tx_id = self.allocate_tx_id(&txs);

        txs.insert(
            tx_id,
            ActiveTransaction {
                repo_key: key,
                _repo_permit: repo_permit,
            },
        );

        Ok(tx_id)
    }

    /// 结束指定写事务并释放其持有的仓库写锁，唤醒下一个 FIFO 等待者。
    pub fn end_write_transaction(&self, tx_id: u64) {
        let removed = {
            let mut txs = lock_mutex(&self.inner.transactions);
            txs.remove(&tx_id)
        };

        // 在释放表锁后再析构写锁凭据，避免与池内部锁产生嵌套顺序。
        drop(removed);
    }

    /// 开启受 RAII 守卫管理的写事务，守卫离开作用域时自动调用 `end_write_transaction`。
    pub async fn write_transaction(
        &self,
        host: &str,
        path: &str,
        cancel_token: Option<&CancelToken>,
    ) -> Result<WriteTransaction, QuotaCancelled> {
        let id = self
            .begin_write_transaction(host, path, cancel_token)
            .await?;

        Ok(WriteTransaction {
            pool: self.clone(),
            id,
            active: true,
        })
    }

    /// 申请执行单条命令所需的并发配额；写操作严格遵循 “先仓库写锁、再主机槽位” 的加锁顺序。
    pub async fn acquire(
        &self,
        host: &str,
        repo_key: Option<&str>,
        writing: bool,
        transaction_id: Option<u64>,
        cancel_token: Option<&CancelToken>,
    ) -> Result<QuotaPermit, QuotaCancelled> {
        let repo_permit = match (writing, repo_key) {
            (true, Some(key)) => {
                let reentrant =
                    transaction_id.is_some_and(|tx_id| self.is_transaction_active_for(tx_id, key));

                if reentrant {
                    None
                } else {
                    let pool = self.repo_pool(key);
                    Some(pool.acquire(cancel_token).await?)
                }
            }

            _ => None,
        };

        // 获取主机槽位失败或被取消时，`repo_permit` 会在离开作用域时自动归还并唤醒下一个等待者。
        let host_pool = self.host_pool(host);
        let host_permit = host_pool.acquire(cancel_token).await?;

        Ok(QuotaPermit {
            _host_permit: host_permit,
            _repo_permit: repo_permit,
        })
    }

    /// 分配唯一非零事务编号，绕开 `0` 与仍在活跃表中的冲突值。
    fn allocate_tx_id(&self, active: &HashMap<u64, ActiveTransaction>) -> u64 {
        loop {
            let candidate = self.inner.next_tx_id.fetch_add(1, Ordering::Relaxed);

            if candidate != 0 && !active.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    /// 检查给定事务 ID 当前是否活跃且锁定在指定的规范仓库位置上。
    fn is_transaction_active_for(&self, tx_id: u64, repo_key: &str) -> bool {
        let txs = lock_mutex(&self.inner.transactions);

        txs.get(&tx_id)
            .is_some_and(|entry| entry.repo_key == repo_key)
    }

    /// 按主机名惰性获取或创建容量为 `max_host_commands` 的并发信号量。
    fn host_pool(&self, host: &str) -> Arc<PermitPool> {
        let mut hosts = lock_mutex(&self.inner.hosts);

        if let Some(pool) = hosts.get(host) {
            return Arc::clone(pool);
        }

        let pool = PermitPool::new(self.inner.max_host_commands);
        hosts.insert(host.to_owned(), Arc::clone(&pool));
        pool
    }

    /// 按规范仓库标识惰性获取或创建容量为 `1` 的串行写锁信号量。
    fn repo_pool(&self, repo_key: &str) -> Arc<PermitPool> {
        let mut repos = lock_mutex(&self.inner.repos);

        if let Some(pool) = repos.get(repo_key) {
            return Arc::clone(pool);
        }

        let pool = PermitPool::new(1);
        repos.insert(repo_key.to_owned(), Arc::clone(&pool));
        pool
    }
}

/// 统一恢复中毒互斥锁，保证异步清理与归还逻辑不会二次崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::sync::{Barrier, oneshot};

    use crate::runtime::runtime;

    use super::*;

    #[test]
    fn host_pool_enforces_concurrency_limit_and_fifo_order() {
        let pool = SshQuotaPool::with_max_host_commands(2);
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));

        runtime().block_on(async {
            let p1 = pool
                .acquire("host-a", None, false, None, None)
                .await
                .unwrap();
            let p2 = pool
                .acquire("host-a", None, false, None, None)
                .await
                .unwrap();

            let order = Arc::new(Mutex::new(Vec::new()));
            let mut handles = Vec::new();

            for index in 0..4usize {
                let pool_clone = pool.clone();
                let order_clone = Arc::clone(&order);
                let active_clone = Arc::clone(&active);
                let max_clone = Arc::clone(&max_seen);
                let (entered_tx, entered_rx) = oneshot::channel();

                let handle = tokio::spawn(async move {
                    let _ = entered_tx.send(());
                    let _permit = pool_clone
                        .acquire("host-a", None, false, None, None)
                        .await
                        .unwrap();
                    let cur = active_clone.fetch_add(1, Ordering::SeqCst) + 1;
                    max_clone.fetch_max(cur, Ordering::SeqCst);
                    order_clone.lock().unwrap().push(index);
                    tokio::task::yield_now().await;
                    active_clone.fetch_sub(1, Ordering::SeqCst);
                });

                entered_rx.await.unwrap();

                // 等待任务进入 FIFO 队列，确保按序排队。
                tokio::time::sleep(Duration::from_millis(10)).await;
                handles.push(handle);
            }

            drop(p1);
            drop(p2);

            for handle in handles {
                handle.await.unwrap();
            }

            assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3]);
            assert!(max_seen.load(Ordering::SeqCst) <= 2);
        });
    }

    #[test]
    fn repo_writes_serialize_while_reads_run_concurrently() {
        let pool = SshQuotaPool::with_max_host_commands(4);
        let key = SshQuotaPool::repo_key("host-a", "/srv/repo");

        runtime().block_on(async {
            let write_permit = pool
                .acquire("host-a", Some(&key), true, None, None)
                .await
                .unwrap();

            // 持有写锁时，同一仓库只读命令仍可并发获取主机槽位。
            let read_permit = pool
                .acquire("host-a", Some(&key), false, None, None)
                .await
                .unwrap();

            // 另一个写命令必须等待写锁释放。
            let second_entered = Arc::new(AtomicBool::new(false));
            let second_entered_clone = Arc::clone(&second_entered);
            let pool_clone = pool.clone();
            let key_clone = key.clone();

            let writer = tokio::spawn(async move {
                let _p = pool_clone
                    .acquire("host-a", Some(&key_clone), true, None, None)
                    .await
                    .unwrap();
                second_entered_clone.store(true, Ordering::SeqCst);
            });

            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!second_entered.load(Ordering::SeqCst));

            drop(read_permit);
            drop(write_permit);
            writer.await.unwrap();
            assert!(second_entered.load(Ordering::SeqCst));
        });
    }

    #[test]
    fn write_transaction_allows_reentrant_writes_and_blocks_external_writers() {
        let pool = SshQuotaPool::with_max_host_commands(4);
        let key = SshQuotaPool::repo_key("host-a", "/srv/repo");
        let other_key = SshQuotaPool::repo_key("host-a", "/srv/other");

        runtime().block_on(async {
            let tx = pool
                .write_transaction("host-a", "/srv/repo", None)
                .await
                .unwrap();
            assert_ne!(tx.id(), 0);

            // 同事务同仓库嵌套写命令可重入跳过写锁，仍申请主机槽位。
            let nested = pool
                .acquire("host-a", Some(&key), true, Some(tx.id()), None)
                .await
                .unwrap();

            // 同一仓库无事务写命令必须排队阻塞。
            let blocked_acquired = Arc::new(AtomicBool::new(false));
            let blocked_clone = Arc::clone(&blocked_acquired);
            let pool_clone = pool.clone();
            let key_clone = key.clone();

            let external_writer = tokio::spawn(async move {
                let _p = pool_clone
                    .acquire("host-a", Some(&key_clone), true, None, None)
                    .await
                    .unwrap();
                blocked_clone.store(true, Ordering::SeqCst);
            });

            // 不同仓库写命令不与该事务互斥。
            let other_repo_write = pool
                .acquire("host-a", Some(&other_key), true, Some(tx.id()), None)
                .await
                .unwrap();
            drop(other_repo_write);

            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!blocked_acquired.load(Ordering::SeqCst));

            drop(nested);
            tx.finish();

            external_writer.await.unwrap();
            assert!(blocked_acquired.load(Ordering::SeqCst));
        });
    }

    #[test]
    fn cancelling_queued_waiter_never_loses_wakeup_and_rolls_back_repo_lock() {
        // 验证竞态取消：容量为 1 的仓库写锁上，等待者 1 在取消的同时持有者释放锁，等待者 2 必须被正常唤醒。
        let pool = SshQuotaPool::with_max_host_commands(4);
        let key = SshQuotaPool::repo_key("host-a", "/srv/repo");

        runtime().block_on(async {
            for _ in 0..50 {
                let holder = pool
                    .acquire("host-a", Some(&key), true, None, None)
                    .await
                    .unwrap();

                let cancel_1 = CancelToken::new();
                let barrier = Arc::new(Barrier::new(3));

                let p1 = pool.clone();
                let k1 = key.clone();
                let c1 = cancel_1.clone();
                let b1 = Arc::clone(&barrier);
                let t1 = tokio::spawn(async move {
                    b1.wait().await;
                    p1.acquire("host-a", Some(&k1), true, None, Some(&c1)).await
                });

                let p2 = pool.clone();
                let k2 = key.clone();
                let b2 = Arc::clone(&barrier);
                let t2 = tokio::spawn(async move {
                    b2.wait().await;
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    p2.acquire("host-a", Some(&k2), true, None, None).await
                });

                barrier.wait().await;
                tokio::time::sleep(Duration::from_millis(1)).await;

                // 同时触发 waiter 1 取消与持有者释放，测试无丢失唤醒。
                cancel_1.cancel();
                drop(holder);

                let _ = t1.await.unwrap();
                let res2 = tokio::time::timeout(Duration::from_secs(2), t2)
                    .await
                    .expect("waiter 2 must never hang from lost wakeup")
                    .unwrap();
                assert!(res2.is_ok());
            }

            // 再测先拿到仓库写锁、再在等待主机槽位时被取消，必须自动回滚释放仓库写锁。
            let tight_pool = SshQuotaPool::with_max_host_commands(1);
            let host_holder = tight_pool
                .acquire("host-b", None, false, None, None)
                .await
                .unwrap();

            let cancel = CancelToken::new();
            let tp = tight_pool.clone();
            let k_b = SshQuotaPool::repo_key("host-b", "/srv/repo");
            let c_b = cancel.clone();

            let waiter = tokio::spawn(async move {
                tp.acquire("host-b", Some(&k_b), true, None, Some(&c_b))
                    .await
            });

            tokio::time::sleep(Duration::from_millis(15)).await;
            cancel.cancel();

            let err = waiter.await.unwrap().unwrap_err();
            assert_eq!(err, QuotaCancelled);

            drop(host_holder);

            // 确认仓库写锁已完全回滚释放，新写命令可立即获得。
            let next = tokio::time::timeout(
                Duration::from_secs(1),
                tight_pool.acquire(
                    "host-b",
                    Some(&SshQuotaPool::repo_key("host-b", "/srv/repo")),
                    true,
                    None,
                    None,
                ),
            )
            .await
            .expect("repo lock should be rolled back on host cancellation")
            .unwrap();
            drop(next);
        });
    }
}
