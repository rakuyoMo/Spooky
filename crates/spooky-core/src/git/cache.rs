//! 仅由对象哈希决定的只读 Git 输出 LRU 缓存，带字节总量与条目数双重上限。

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use super::GitLocation;

/// 默认不可变读取缓存字节容量上限（64 MiB）。
pub const DEFAULT_IMMUTABLE_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// 默认不可变读取缓存条目数量上限。
pub const DEFAULT_IMMUTABLE_CACHE_COUNT: usize = 4096;

/// 一次不可变只读查询的身份键：仓库位置、参数原始 UTF-8 字节与可选标准输入共同决定输出。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImmutableReadKey {
    /// 目标仓库位置，本机与远端同名路径互不混用。
    pub location: GitLocation,

    /// 完整参数的原始 UTF-8 字节序列。
    pub arguments: Vec<Vec<u8>>,

    /// 写入标准输入的内容，如 `cat-file --batch` 的对象哈希列表。
    pub input: Option<Vec<u8>>,
}

impl ImmutableReadKey {
    /// 使用仓库位置、命令参数切片与可选标准输入构造缓存键。
    pub fn new(location: GitLocation, arguments: &[String], input: Option<&[u8]>) -> Self {
        Self {
            location,
            arguments: arguments
                .iter()
                .map(|arg| arg.as_bytes().to_vec())
                .collect(),
            input: input.map(|bytes| bytes.to_vec()),
        }
    }
}

/// 缓存内部存储与 LRU 淘汰顺序状态。
#[derive(Debug)]
struct ImmutableCacheInner {
    /// 允许缓存的输出字节总上限。
    byte_capacity: usize,

    /// 允许缓存的最大条目数上限。
    count_capacity: usize,

    /// 按查询键索引的原始标准输出字节。
    entries: HashMap<ImmutableReadKey, Vec<u8>>,

    /// 访问顺序队列，队首为最久未使用，队尾为最近使用。
    order: VecDeque<ImmutableReadKey>,

    /// 当前已缓存输出占用的总字节数。
    byte_count: usize,
}

/// 线程安全的不可变 Git 输出 LRU 缓存；同一仓库重复读取同一对象时直接复用。
#[derive(Debug)]
pub struct ImmutableReadCache {
    /// 受互斥锁保护的缓存映射表与访问顺序队列。
    inner: Mutex<ImmutableCacheInner>,
}

impl Default for ImmutableReadCache {
    fn default() -> Self {
        Self::new(DEFAULT_IMMUTABLE_CACHE_BYTES, DEFAULT_IMMUTABLE_CACHE_COUNT)
    }
}

impl ImmutableReadCache {
    /// 以指定字节上限与条目上限创建缓存。
    pub fn new(byte_capacity: usize, count_capacity: usize) -> Self {
        Self {
            inner: Mutex::new(ImmutableCacheInner {
                byte_capacity,
                count_capacity,
                entries: HashMap::new(),
                order: VecDeque::new(),
                byte_count: 0,
            }),
        }
    }

    /// 读取缓存条目；命中时将该键移到最近使用端并返回输出副本。
    pub fn get(&self, key: &ImmutableReadKey) -> Option<Vec<u8>> {
        let mut inner = lock_mutex(&self.inner);
        let value = inner.entries.get(key)?.clone();

        if let Some(pos) = inner.order.iter().position(|entry| entry == key)
            && let Some(moved) = inner.order.remove(pos)
        {
            inner.order.push_back(moved);
        }

        Some(value)
    }

    /// 保存成功的命令输出；单条超过四分之一字节上限时直接跳过，超限后按 LRU 从队首淘汰。
    pub fn store(&self, key: ImmutableReadKey, value: Vec<u8>) {
        let mut inner = lock_mutex(&self.inner);

        // 单条超过总容量四分之一的超大结果不入缓存，避免一次大 Diff 清空其它常用条目。
        if value.len() > inner.byte_capacity / 4 || inner.count_capacity == 0 {
            return;
        }

        if let Some(previous) = inner.entries.remove(&key) {
            inner.byte_count = inner.byte_count.saturating_sub(previous.len());

            if let Some(pos) = inner.order.iter().position(|entry| entry == &key) {
                inner.order.remove(pos);
            }
        }

        inner.byte_count += value.len();
        inner.order.push_back(key.clone());
        inner.entries.insert(key, value);

        while inner.byte_count > inner.byte_capacity || inner.order.len() > inner.count_capacity {
            let Some(oldest) = inner.order.pop_front() else {
                break;
            };

            if let Some(removed) = inner.entries.remove(&oldest) {
                inner.byte_count = inner.byte_count.saturating_sub(removed.len());
            }
        }
    }

    /// 返回当前已缓存的条目数量。
    pub fn len(&self) -> usize {
        lock_mutex(&self.inner).entries.len()
    }

    /// 返回缓存是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 返回当前已缓存输出占用的总字节数。
    pub fn byte_count(&self) -> usize {
        lock_mutex(&self.inner).byte_count
    }
}

/// 统一恢复中毒互斥锁，保证缓存读写在异常后仍安全可用。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
