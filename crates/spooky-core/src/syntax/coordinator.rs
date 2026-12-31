//! 语法着色协调器：统一处理开关与阈值短路、指纹 LRU 去重、非阻塞作用域抢占与 Diff 双侧并行着色。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::foundation::sha256_chunks;
use crate::runtime::{CancelToken, runtime};

use super::buffer::encode_syntax_lines;
use super::cache::BoundedLruCache;
use super::engine;
use super::languages;

/// 单文件语法着色请求。
#[derive(Debug, Clone)]
pub struct SyntaxHighlightRequest {
    /// 可选视图作用域标识；同作用域新请求会非阻塞取消旧任务。
    pub scope: Option<String>,

    /// 调用方提供的快照指纹；为空时由协调器按规范语言与正文计算 SHA-256。
    pub fingerprint: Vec<u8>,

    /// 待着色的源码全文。
    pub text: String,

    /// 语言名、别名或扩展名。
    pub language: String,

    /// 语法着色总开关。
    pub syntax_enabled: bool,

    /// 可选字节上限；正文长度超过该值时短路返回空缓冲。
    pub max_bytes: Option<u64>,
}

/// Diff 双侧全文语法着色请求。
#[derive(Debug, Clone)]
pub struct DiffSyntaxHighlightRequest {
    /// 可选视图作用域标识；同作用域新请求会非阻塞取消旧任务。
    pub scope: Option<String>,

    /// 调用方提供的快照指纹；为空时由协调器按双侧语言与正文计算 SHA-256。
    pub fingerprint: Vec<u8>,

    /// 旧版文件路径。
    pub old_path: String,

    /// 旧版文件全文。
    pub old_text: String,

    /// 新版文件路径。
    pub new_path: String,

    /// 新版文件全文。
    pub new_text: String,

    /// 语法着色总开关。
    pub syntax_enabled: bool,

    /// Diff 语法着色子开关。
    pub diff_syntax_enabled: bool,

    /// 可选单侧字节上限；任一侧超过该值时短路返回 `None`。
    pub max_bytes: Option<u64>,
}

/// Diff 双侧编码后的紧凑语法缓冲区对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedDiffHighlight {
    /// 旧版全文的紧凑平面缓冲区（无颜色或空正文时为 0 字节）。
    pub old_blob: Arc<Vec<u8>>,

    /// 新版全文的紧凑平面缓冲区（无颜色或空正文时为 0 字节）。
    pub new_blob: Arc<Vec<u8>>,
}

/// 活跃作用域在表中的抢占槽位。
struct ActiveScopeSlot {
    /// 单调递增的代数编号，用于发布前防过期覆盖校验。
    generation: u64,

    /// 供新请求或取消路径立即触发的内部协作令牌。
    cancel: CancelToken,
}

/// 单文件指纹缓存键：（指纹摘要，规范语言名）。
type FileCacheKey = (Vec<u8>, String);

/// Diff 双侧指纹缓存键：（指纹摘要，旧版语言名，新版语言名）。
pub(super) type DiffCacheKey = (Vec<u8>, Option<String>, Option<String>);

/// 共享只读的单文件紧凑语法缓冲区。
type SyntaxBlob = Arc<Vec<u8>>;

/// 共享只读的 Diff 双侧紧凑语法缓冲区对。
pub(super) type DiffBlobs = (SyntaxBlob, SyntaxBlob);

/// 跨平台语法着色协调器，提供去重缓存、作用域抢占与非阻塞取消调度。
pub struct SyntaxHighlightCoordinator {
    /// 每个视图作用域当前的活跃槽位。
    scopes: Mutex<HashMap<String, ActiveScopeSlot>>,

    /// 作用域全局单调代际计数器。
    next_generation: AtomicU64,

    /// 单文件平面缓冲区 LRU 缓存。
    file_cache: Mutex<BoundedLruCache<FileCacheKey, SyntaxBlob>>,

    /// Diff 双侧平面缓冲区 LRU 缓存。
    diff_cache: Mutex<BoundedLruCache<DiffCacheKey, DiffBlobs>>,

    /// 仅用于单元测试的阻塞门禁钩子。
    #[cfg(test)]
    test_gate: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Default for SyntaxHighlightCoordinator {
    /// 构建默认配置的语法着色协调器实例。
    fn default() -> Self {
        Self::new()
    }
}

impl SyntaxHighlightCoordinator {
    /// 创建初始化完成的语法着色协调器实例。
    pub fn new() -> Self {
        Self {
            scopes: Mutex::new(HashMap::new()),
            next_generation: AtomicU64::new(0),
            file_cache: Mutex::new(BoundedLruCache::new()),
            diff_cache: Mutex::new(BoundedLruCache::new()),
            #[cfg(test)]
            test_gate: Mutex::new(None),
        }
    }

    /// 注入测试门禁回调，供确定性并发抢占测试在后台工作线程内暂停执行。
    #[cfg(test)]
    pub(crate) fn set_test_gate(&self, gate: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Ok(mut guard) = self.test_gate.lock() {
            *guard = gate;
        }
    }

    /// 判断在总开关与 Diff 子开关组合下当前是否启用语法着色。
    #[inline]
    pub const fn effective_enabled(
        syntax_enabled: bool,
        is_diff: bool,
        diff_syntax_enabled: bool,
    ) -> bool {
        syntax_enabled && (!is_diff || diff_syntax_enabled)
    }

    /// 对单文件执行异步语法着色并返回紧凑平面缓冲区；取消、禁用或不可着色时返回空 `Vec`。
    pub async fn highlight_encoded(
        &self,
        request: SyntaxHighlightRequest,
        cancel: CancelToken,
    ) -> Arc<Vec<u8>> {
        if !Self::effective_enabled(request.syntax_enabled, false, false)
            || request.text.is_empty()
            || request
                .max_bytes
                .is_some_and(|limit| request.text.len() as u64 > limit)
        {
            self.cancel_scope(request.scope.as_deref());
            return Arc::new(Vec::new());
        }

        let Some(canonical_lang) = languages::language_named(&request.language) else {
            self.cancel_scope(request.scope.as_deref());
            return Arc::new(Vec::new());
        };

        if canonical_lang == languages::PLAINTEXT_LANGUAGE || cancel.is_cancelled() {
            if canonical_lang == languages::PLAINTEXT_LANGUAGE {
                self.cancel_scope(request.scope.as_deref());
            }

            return Arc::new(Vec::new());
        }

        let fingerprint = if request.fingerprint.is_empty() {
            sha256_chunks(&[canonical_lang.as_bytes(), b"\0", request.text.as_bytes()]).to_vec()
        } else {
            request.fingerprint
        };

        let cache_key = (fingerprint, canonical_lang.clone());

        if let Some(cached) = self.lookup_file_cache(&cache_key) {
            self.cancel_scope(request.scope.as_deref());
            return cached;
        }

        let lease = self.acquire_scope_lease(request.scope.as_deref());
        let worker_cancel = lease.combined_cancel.clone();
        let text = request.text;

        #[cfg(test)]
        let gate = self.current_test_gate();

        let join_handle = runtime().spawn_blocking(move || {
            #[cfg(test)]
            if let Some(ref gate_fn) = gate {
                gate_fn();
            }

            if worker_cancel.is_cancelled() {
                return None;
            }

            let lines = engine::highlight_lines(&text, &canonical_lang, &worker_cancel)?;
            Some(Arc::new(encode_syntax_lines(&lines)))
        });

        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                lease.combined_cancel.cancel();
                None
            }
            () = lease.combined_cancel.cancelled() => None,
            joined = join_handle => joined.ok().flatten(),
        };

        let valid = !cancel.is_cancelled()
            && !lease.combined_cancel.is_cancelled()
            && self.is_generation_current(request.scope.as_deref(), lease.generation);

        self.release_scope_lease(request.scope.as_deref(), lease.generation);

        let Some(blob) = result.filter(|_| valid) else {
            return Arc::new(Vec::new());
        };

        self.insert_file_cache(cache_key, Arc::clone(&blob));
        blob
    }

    /// 对 Diff 双侧全文并行协调着色并返回编码缓冲区；禁用、取消或两侧均不可着色时返回 `None`。
    pub async fn highlight_diff_encoded(
        &self,
        request: DiffSyntaxHighlightRequest,
        cancel: CancelToken,
    ) -> Option<EncodedDiffHighlight> {
        if !Self::effective_enabled(request.syntax_enabled, true, request.diff_syntax_enabled)
            || request.max_bytes.is_some_and(|limit| {
                request.old_text.len().max(request.new_text.len()) as u64 > limit
            })
        {
            self.cancel_scope(request.scope.as_deref());
            return None;
        }

        let old_lang = languages::language_for_path(&request.old_path, Some(&request.old_text));
        let new_lang = languages::language_for_path(&request.new_path, Some(&request.new_text));

        if old_lang.is_none() && new_lang.is_none() {
            self.cancel_scope(request.scope.as_deref());
            return None;
        }

        if cancel.is_cancelled() {
            return None;
        }

        let fingerprint = if request.fingerprint.is_empty() {
            sha256_chunks(&[
                old_lang.as_deref().unwrap_or("").as_bytes(),
                b"\0",
                request.old_text.as_bytes(),
                b"\0",
                new_lang.as_deref().unwrap_or("").as_bytes(),
                b"\0",
                request.new_text.as_bytes(),
            ])
            .to_vec()
        } else {
            request.fingerprint
        };

        let cache_key = (fingerprint, old_lang.clone(), new_lang.clone());

        if let Some((old_blob, new_blob)) = self.lookup_diff_cache(&cache_key) {
            self.cancel_scope(request.scope.as_deref());
            return Some(EncodedDiffHighlight { old_blob, new_blob });
        }

        let lease = self.acquire_scope_lease(request.scope.as_deref());

        self.run_diff_highlight_with_lease(
            request.scope.as_deref(),
            lease,
            cache_key,
            request.old_text,
            request.new_text,
            cancel,
        )
        .await
    }

    /// 在既定作用域租约下执行 Diff 双侧并行着色、代际校验与缓存写回，供全文与 Blob 路径复用。
    pub(super) async fn run_diff_highlight_with_lease(
        &self,
        scope: Option<&str>,
        lease: ScopeLease,
        cache_key: DiffCacheKey,
        old_text: String,
        new_text: String,
        cancel: CancelToken,
    ) -> Option<EncodedDiffHighlight> {
        let worker_cancel = lease.combined_cancel.clone();
        let old_lang = cache_key.1.clone();
        let new_lang = cache_key.2.clone();

        #[cfg(test)]
        let gate = self.current_test_gate();

        let join_handle = runtime().spawn_blocking(move || {
            #[cfg(test)]
            if let Some(ref gate_fn) = gate {
                gate_fn();
            }

            if worker_cancel.is_cancelled() {
                return None;
            }

            highlight_diff_sides(
                old_lang.as_deref(),
                &old_text,
                new_lang.as_deref(),
                &new_text,
                &worker_cancel,
            )
        });

        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                lease.combined_cancel.cancel();
                None
            }
            () = lease.combined_cancel.cancelled() => None,
            joined = join_handle => joined.ok().flatten(),
        };

        let valid = !cancel.is_cancelled()
            && !lease.combined_cancel.is_cancelled()
            && self.is_generation_current(scope, lease.generation);

        self.release_scope_lease(scope, lease.generation);

        let (old_blob, new_blob) = result.filter(|_| valid)?;
        self.insert_diff_cache(cache_key, (Arc::clone(&old_blob), Arc::clone(&new_blob)));

        Some(EncodedDiffHighlight { old_blob, new_blob })
    }

    /// 取消指定作用域当前正在运行的旧任务。
    pub(super) fn cancel_scope(&self, scope: Option<&str>) {
        let Some(scope_key) = scope else {
            return;
        };

        if let Ok(mut guard) = self.scopes.lock()
            && let Some(old) = guard.remove(scope_key)
        {
            old.cancel.cancel();
        }
    }

    /// 为指定作用域分配新代际并抢占取消旧槽位。
    pub(super) fn acquire_scope_lease(&self, scope: Option<&str>) -> ScopeLease {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let combined_cancel = CancelToken::new();

        if let Some(scope_key) = scope
            && let Ok(mut guard) = self.scopes.lock()
            && let Some(old) = guard.insert(
                scope_key.to_owned(),
                ActiveScopeSlot {
                    generation,
                    cancel: combined_cancel.clone(),
                },
            )
        {
            old.cancel.cancel();
        }

        ScopeLease {
            generation,
            combined_cancel,
        }
    }

    /// 核对当前代际是否仍未被同作用域新请求取代。
    pub(super) fn is_generation_current(&self, scope: Option<&str>, generation: u64) -> bool {
        let Some(scope_key) = scope else {
            return true;
        };

        self.scopes.lock().ok().is_some_and(|guard| {
            guard
                .get(scope_key)
                .is_some_and(|s| s.generation == generation)
        })
    }

    /// 任务结束时仅清理与当前代际一致的作用域槽位。
    pub(super) fn release_scope_lease(&self, scope: Option<&str>, generation: u64) {
        let Some(scope_key) = scope else {
            return;
        };

        if let Ok(mut guard) = self.scopes.lock()
            && guard
                .get(scope_key)
                .is_some_and(|s| s.generation == generation)
        {
            guard.remove(scope_key);
        }
    }

    /// 查询单文件指纹缓存。
    fn lookup_file_cache(&self, key: &FileCacheKey) -> Option<SyntaxBlob> {
        self.file_cache.lock().ok()?.get(key)
    }

    /// 写入单文件指纹缓存。
    fn insert_file_cache(&self, key: FileCacheKey, blob: SyntaxBlob) {
        let size = blob.len();

        if let Ok(mut guard) = self.file_cache.lock() {
            guard.insert(key, blob, size);
        }
    }

    /// 查询 Diff 指纹缓存。
    pub(super) fn lookup_diff_cache(&self, key: &DiffCacheKey) -> Option<DiffBlobs> {
        self.diff_cache.lock().ok()?.get(key)
    }

    /// 写入 Diff 指纹缓存。
    fn insert_diff_cache(&self, key: DiffCacheKey, blobs: DiffBlobs) {
        let size = blobs.0.len().saturating_add(blobs.1.len());

        if let Ok(mut guard) = self.diff_cache.lock() {
            guard.insert(key, blobs, size);
        }
    }

    /// 读取当前测试门禁回调。
    #[cfg(test)]
    fn current_test_gate(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.test_gate.lock().ok().and_then(|guard| guard.clone())
    }
}

/// 单次调度的作用域租约，确保 Drop 时自动触发内部取消避免空跑。
pub(super) struct ScopeLease {
    /// 分配给本次请求的代数编号。
    pub(super) generation: u64,

    /// 与该请求绑定的内部取消令牌。
    pub(super) combined_cancel: CancelToken,
}

impl Drop for ScopeLease {
    /// 租约销毁时触发内部取消令牌，防止后台任务继续空跑。
    fn drop(&mut self) {
        self.combined_cancel.cancel();
    }
}

/// 并行着色 Diff 两侧全文；若两侧语言与文本相同则仅着色一次，大文件避免双侧同时满核竞争。
fn highlight_diff_sides(
    old_lang: Option<&str>,
    old_text: &str,
    new_lang: Option<&str>,
    new_text: &str,
    cancel: &CancelToken,
) -> Option<DiffBlobs> {
    if old_lang == new_lang && old_text == new_text {
        let blob = highlight_optional_side(old_lang, old_text, cancel)?;
        return Some((Arc::clone(&blob), blob));
    }

    // 两侧均达并行分块阈值时依次独占共享细粒度线程池，避免双倍线程竞争核心
    if old_lang.is_some()
        && new_lang.is_some()
        && has_at_least_lines(old_text, 1_024)
        && has_at_least_lines(new_text, 1_024)
    {
        let old_res = highlight_optional_side(old_lang, old_text, cancel)?;
        let new_res = highlight_optional_side(new_lang, new_text, cancel)?;
        return Some((old_res, new_res));
    }

    let (old_res, new_res) = std::thread::scope(|scope| {
        let old_handle = scope.spawn(|| highlight_optional_side(old_lang, old_text, cancel));
        let new_res = highlight_optional_side(new_lang, new_text, cancel);
        let old_res = old_handle.join().ok().flatten();
        (old_res, new_res)
    });

    Some((old_res?, new_res?))
}

/// 快速判断文本是否至少包含指定行数，无需分配行切片向量。
fn has_at_least_lines(text: &str, threshold: usize) -> bool {
    if threshold <= 1 {
        return true;
    }

    text.as_bytes()
        .iter()
        .filter(|&&b| b == b'\n')
        .take(threshold - 1)
        .count()
        >= threshold - 1
}

/// 对单侧非空文本按可选语言着色并编码，无语言或空正文返回 0 字节缓冲。
fn highlight_optional_side(
    language: Option<&str>,
    text: &str,
    cancel: &CancelToken,
) -> Option<Arc<Vec<u8>>> {
    let Some(lang) = language else {
        return Some(Arc::new(Vec::new()));
    };

    if text.is_empty() {
        return Some(Arc::new(Vec::new()));
    }

    let lines = engine::highlight_lines(text, lang, cancel)?;
    Some(Arc::new(encode_syntax_lines(&lines)))
}
