//! 本机 Git 异步并发配额队列：全局命令并发上限、单仓库串行写锁与可重入写事务。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use unicode_normalization::UnicodeNormalization;

use crate::engine::wire::{LocalPathEquivalence, windows_path_equivalence_key};
use crate::runtime::CancelToken;
use crate::ssh::quota::{PermitPool, PoolPermit, QuotaCancelled};

/// 本机默认允许同时执行的 Git 命令槽位数上限。
pub const DEFAULT_MAX_LOCAL_COMMANDS: usize = 8;

/// 按指定等价规则生成本机仓库串行写锁的规范键；
/// Windows 下采用大小写不敏感与斜杠归一，保证 `C:\Work\Repo` 与 `c:/work/repo/` 命中同一把锁。
pub fn local_repo_lock_key_with(repo_path: &str, equivalence: LocalPathEquivalence) -> String {
    match equivalence {
        LocalPathEquivalence::CaseInsensitive => windows_path_equivalence_key(repo_path),
        LocalPathEquivalence::CanonicalUnicode => repo_path.nfc().collect(),
        LocalPathEquivalence::Utf8 => repo_path.to_owned(),
    }
}

/// 按当前宿主平台默认等价规则生成本机仓库串行写锁的规范键。
pub fn local_repo_lock_key(repo_path: &str) -> String {
    local_repo_lock_key_with(repo_path, LocalPathEquivalence::host_default())
}

/// 活跃本机写事务持有的仓库串行写锁记录。
#[derive(Debug)]
struct ActiveLocalTransaction {
    /// 该事务锁定的规范本机仓库路径。
    repo_path: String,

    /// 事务生命周期内持有的仓库写锁名额。
    _repo_permit: PoolPermit,
}

/// 跨执行器共享的本机队列内部状态。
#[derive(Debug)]
struct LocalOperationQueueInner {
    /// 本机全局并发命令信号量（容量为 `max_local_commands`）。
    local_pool: Arc<PermitPool>,

    /// 仓库锁键规范化使用的本机路径等价规则。
    path_equivalence: LocalPathEquivalence,

    /// 按规范仓库锁键索引的串行写锁信号量表（容量恒为 1）。
    repos: Mutex<HashMap<String, Arc<PermitPool>>>,

    /// 单调递增的非零写事务编号生成器。
    next_tx_id: AtomicU64,

    /// 当前正在进行的本机写事务映射表（`tx_id -> ActiveLocalTransaction`）。
    transactions: Mutex<HashMap<u64, ActiveLocalTransaction>>,
}

/// 单条本机 Git 命令持有的并发配额凭据（包含本机并发槽位与可选的仓库写锁），离开作用域自动释放。
#[derive(Debug)]
pub struct LocalQuotaPermit {
    /// 占用的本机并发槽位。
    _local_permit: PoolPermit,

    /// 占用的仓库串行写锁（独立写命令持有，事务内嵌套写命令与只读命令为 `None`）。
    _repo_permit: Option<PoolPermit>,
}

/// 跨 `GitRunner` 实例共享的本机 Git 并发配额与仓库写锁调度器。
#[derive(Clone, Debug)]
pub struct LocalOperationQueue {
    /// 共享内部状态指针。
    inner: Arc<LocalOperationQueueInner>,
}

impl Default for LocalOperationQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalOperationQueue {
    /// 构造默认本机调度队列（最多同时执行 `DEFAULT_MAX_LOCAL_COMMANDS = 8` 条命令）。
    pub fn new() -> Self {
        Self::with_max_local_commands(DEFAULT_MAX_LOCAL_COMMANDS)
    }

    /// 使用自定义最大并发命令数构造本机调度队列（低于 1 时自动钳位为 1）。
    pub fn with_max_local_commands(max_local_commands: usize) -> Self {
        Self::with_path_equivalence(max_local_commands, LocalPathEquivalence::host_default())
    }

    /// 使用自定义最大并发命令数与路径等价规则构造本机调度队列（供跨平台确定性单测复用）。
    pub fn with_path_equivalence(
        max_local_commands: usize,
        path_equivalence: LocalPathEquivalence,
    ) -> Self {
        Self {
            inner: Arc::new(LocalOperationQueueInner {
                local_pool: PermitPool::new(max_local_commands.max(1)),
                path_equivalence,
                repos: Mutex::new(HashMap::new()),
                next_tx_id: AtomicU64::new(1),
                transactions: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// 按本队列采用的路径等价规则将仓库路径规范化为唯一锁键。
    pub fn repo_lock_key(&self, repo_path: &str) -> String {
        local_repo_lock_key_with(repo_path, self.inner.path_equivalence)
    }

    /// 开启跨多条本机写命令的仓库写事务并持有串行写锁，返回唯一非零事务 ID。
    pub async fn begin_write_transaction(
        &self,
        repo_path: &str,
        cancel: Option<&CancelToken>,
    ) -> Result<u64, QuotaCancelled> {
        let repo_key = self.repo_lock_key(repo_path);
        let repo_pool = self.repo_pool_by_key(&repo_key);
        let repo_permit = repo_pool.acquire(cancel).await?;

        let mut txs = lock_mutex(&self.inner.transactions);
        let tx_id = self.allocate_tx_id(&txs);

        txs.insert(
            tx_id,
            ActiveLocalTransaction {
                repo_path: repo_key,
                _repo_permit: repo_permit,
            },
        );

        Ok(tx_id)
    }

    /// 结束指定本机写事务并释放其持有的仓库写锁，唤醒下一个 FIFO 等待者。
    pub fn end_write_transaction(&self, tx_id: u64) {
        let removed = {
            let mut txs = lock_mutex(&self.inner.transactions);
            txs.remove(&tx_id)
        };

        // 在释放映射表锁后再析构写锁凭据，避免与信号量内部锁产生嵌套顺序。
        drop(removed);
    }

    /// 申请执行单条本机命令所需的配额；写命令严格遵循 “先仓库写锁、再本机并发槽位” 的加锁顺序。
    pub async fn acquire(
        &self,
        repo_path: &str,
        writing: bool,
        transaction_id: Option<u64>,
        cancel: Option<&CancelToken>,
    ) -> Result<LocalQuotaPermit, QuotaCancelled> {
        let repo_permit = if writing {
            let repo_key = self.repo_lock_key(repo_path);
            let reentrant = transaction_id
                .is_some_and(|tx_id| self.is_transaction_active_for_key(tx_id, &repo_key));

            if reentrant {
                None
            } else {
                let pool = self.repo_pool_by_key(&repo_key);
                Some(pool.acquire(cancel).await?)
            }
        } else {
            None
        };

        // 等待本机并发槽位被取消时，`repo_permit` 会在离开作用域时自动归还仓库写锁。
        let local_permit = self.inner.local_pool.acquire(cancel).await?;

        Ok(LocalQuotaPermit {
            _local_permit: local_permit,
            _repo_permit: repo_permit,
        })
    }

    /// 分配唯一非零事务编号，绕开 `0` 与仍在活跃表中的冲突值。
    fn allocate_tx_id(&self, active: &HashMap<u64, ActiveLocalTransaction>) -> u64 {
        loop {
            let candidate = self.inner.next_tx_id.fetch_add(1, Ordering::Relaxed);

            if candidate != 0 && !active.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    /// 检查给定事务 ID 当前是否活跃且锁定在指定的规范仓库锁键上。
    fn is_transaction_active_for_key(&self, tx_id: u64, repo_key: &str) -> bool {
        let txs = lock_mutex(&self.inner.transactions);

        txs.get(&tx_id)
            .is_some_and(|entry| entry.repo_path == repo_key)
    }

    /// 按规范仓库锁键惰性获取或创建容量为 `1` 的串行写锁信号量。
    fn repo_pool_by_key(&self, repo_key: &str) -> Arc<PermitPool> {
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
