//! 有界条目数与总字节数的简易 LRU 缓存，供单文件与 Diff 着色协调器复用。

use std::collections::VecDeque;
use std::hash::Hash;

/// 缓存最多保留的指纹条目数。
const MAX_CACHE_ENTRIES: usize = 256;

/// 缓存允许占用的最大总字节数（32 MiB）。
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// 具备条目数与总字节数双重上限的 LRU 缓存。
pub(crate) struct BoundedLruCache<K, V> {
    /// 按访问顺序排列的条目队列（队尾为最近使用）。
    entries: VecDeque<(K, V, usize)>,

    /// 当前缓存载荷累计字节数。
    total_bytes: usize,
}

impl<K: Eq + Hash, V: Clone> BoundedLruCache<K, V> {
    /// 创建空的有界缓存。
    pub(crate) fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(MAX_CACHE_ENTRIES),
            total_bytes: 0,
        }
    }

    /// 查找并刷新条目至最近使用位置。
    pub(crate) fn get(&mut self, key: &K) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _, _)| k == key)?;
        let entry = self.entries.remove(pos)?;
        let value = entry.1.clone();
        self.entries.push_back(entry);
        Some(value)
    }

    /// 插入条目并按条目数与总字节上限淘汰最久未用项。
    pub(crate) fn insert(&mut self, key: K, value: V, byte_size: usize) {
        if byte_size > MAX_CACHE_BYTES {
            return;
        }

        if let Some(pos) = self.entries.iter().position(|(k, _, _)| k == &key)
            && let Some((_, _, old_size)) = self.entries.remove(pos)
        {
            self.total_bytes = self.total_bytes.saturating_sub(old_size);
        }

        while self.entries.len() >= MAX_CACHE_ENTRIES
            || self.total_bytes.saturating_add(byte_size) > MAX_CACHE_BYTES
        {
            let Some((_, _, evicted_size)) = self.entries.pop_front() else {
                break;
            };

            self.total_bytes = self.total_bytes.saturating_sub(evicted_size);
        }

        self.total_bytes = self.total_bytes.saturating_add(byte_size);
        self.entries.push_back((key, value, byte_size));
    }
}
