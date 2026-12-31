//! 基于 Git Blob 对象哈希直读与不可变缓存复用的 Diff 双侧语法着色快路径。

use std::collections::HashMap;
use std::fmt;

use tokio::task::JoinHandle;

use crate::foundation::sha256_chunks;
use crate::git::{
    CachedBlobLookup, CatFileBatchError, GitExecutionError, GitRunner, is_full_object_id,
    lookup_blobs_cached,
};
use crate::runtime::CancelToken;

use super::coordinator::{EncodedDiffHighlight, ScopeLease, SyntaxHighlightCoordinator};
use super::languages::{self, PathLanguage};

/// 基于 Git Blob 对象哈希执行 Diff 双侧语法着色时可能发生的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffBlobsHighlightError {
    /// 传入的对象标识不是完整的 40 位或 64 位小写十六进制哈希。
    InvalidObjectId,

    /// 底层 Git 命令或 SSH 传输通道执行失败。
    Execution(Box<GitExecutionError>),

    /// `cat-file --batch` 输出协议损坏。
    MalformedOutput,

    /// 补丁声明了非零对象哈希，但仓库对象库中缺失该对象。
    MissingObject(String),

    /// 请求被外部取消或同作用域新请求抢占。
    Cancelled,
}

impl From<CatFileBatchError> for DiffBlobsHighlightError {
    fn from(error: CatFileBatchError) -> Self {
        match error {
            CatFileBatchError::InvalidObjectId => Self::InvalidObjectId,
            CatFileBatchError::Execution(exec) => Self::Execution(exec),
            CatFileBatchError::MalformedOutput => Self::MalformedOutput,
        }
    }
}

impl fmt::Display for DiffBlobsHighlightError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidObjectId => formatter.write_str("invalid git object id"),
            Self::Execution(error) => error.fmt(formatter),
            Self::MalformedOutput => formatter.write_str("malformed cat-file --batch output"),
            Self::MissingObject(_) => formatter.write_str("missing git blob object"),
            Self::Cancelled => formatter.write_str("diff blob highlight cancelled"),
        }
    }
}

impl std::error::Error for DiffBlobsHighlightError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(error) => Some(error.as_ref()),
            Self::InvalidObjectId
            | Self::MalformedOutput
            | Self::MissingObject(_)
            | Self::Cancelled => None,
        }
    }
}

/// 单侧对象查询结果的内部视图。
enum SideBlobLookup<'a> {
    /// 该侧未声明对象（空切片）或成功取到 Blob 原始字节。
    Bytes(&'a [u8]),

    /// 对象存在但非 Blob（如子模块提交或目录树），应按纯文本正常跳过。
    NonBlob,

    /// 补丁声明的对象哈希在仓库对象库中缺失，应作为读取失败上报。
    Missing(&'a str),
}

/// 基于 Git Blob 对象哈希直接执行 Diff 双侧语法着色的请求参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDiffBlobsRequest {
    /// 可选视图作用域标识；同作用域新请求会非阻塞取消旧任务。
    pub scope: Option<String>,

    /// 旧版 Blob 对象哈希；新增文件时为 `None`。
    pub old_oid: Option<String>,

    /// 旧版文件路径。
    pub old_path: String,

    /// 新版 Blob 对象哈希；删除文件时为 `None`。
    pub new_oid: Option<String>,

    /// 新版文件路径。
    pub new_path: String,

    /// 语法着色总开关。
    pub syntax_enabled: bool,

    /// Diff 语法着色子开关。
    pub diff_syntax_enabled: bool,

    /// 单侧允许着色的最大字节上限；为 `0` 或任一侧超过该值时短路返回 `None`。
    pub warning_bytes: u64,
}

impl SyntaxHighlightCoordinator {
    /// 按双侧完整 Blob 对象哈希直接读取不可变对象并并行着色，跳过整文件补丁重读与跨 FFI 全文往返。
    ///
    /// 禁用、纯文本、超 `warning_bytes`、无匹配语言或非 Blob 对象返回 `Ok(None)`；
    /// 非法/缩写对象哈希、Git/SSH 读取失败、声明对象缺失或取消/抢占返回明确错误。
    pub async fn highlight_diff_blobs(
        &self,
        runner: &GitRunner,
        request: GitDiffBlobsRequest,
        cancel: CancelToken,
    ) -> Result<Option<EncodedDiffHighlight>, DiffBlobsHighlightError> {
        if cancel.is_cancelled() {
            return Err(DiffBlobsHighlightError::Cancelled);
        }

        let scope = request.scope.as_deref();
        let old_oid = request.old_oid.as_deref();
        let new_oid = request.new_oid.as_deref();

        // 开关关闭、阈值为零、路径均为纯文本或双侧哈希为空时作为正常跳过返回 `Ok(None)`。
        if !Self::effective_enabled(request.syntax_enabled, true, request.diff_syntax_enabled)
            || request.warning_bytes == 0
            || !languages::may_color_diff(false, &request.old_path, &request.new_path)
            || (old_oid.is_none() && new_oid.is_none())
        {
            self.cancel_scope(scope);
            return Ok(None);
        }

        // 不可变缓存只接受完整的 40 位或 64 位对象哈希，拒绝缩写或非法哈希进入 `cat-file --batch`。
        if old_oid.is_some_and(|oid| !is_full_object_id(oid))
            || new_oid.is_some_and(|oid| !is_full_object_id(oid))
        {
            self.cancel_scope(scope);
            return Err(DiffBlobsHighlightError::InvalidObjectId);
        }

        let warning_bytes_le = request.warning_bytes.to_le_bytes();

        let fingerprint = sha256_chunks(&[
            b"blob-diff-v1\0",
            old_oid.unwrap_or("").as_bytes(),
            b"\0",
            request.old_path.as_bytes(),
            b"\0",
            new_oid.unwrap_or("").as_bytes(),
            b"\0",
            request.new_path.as_bytes(),
            b"\0",
            &warning_bytes_le,
        ])
        .to_vec();

        // 两侧语言均不依赖未知扩展名正文探测时，先查语法缓存，命中则零 Git 读取直出。
        if let (Some(old_lang), Some(new_lang)) = (
            path_only_language(old_oid, &request.old_path),
            path_only_language(new_oid, &request.new_path),
        ) {
            let early_key = (fingerprint.clone(), old_lang, new_lang);

            if let Some((old_blob, new_blob)) = self.lookup_diff_cache(&early_key) {
                self.cancel_scope(scope);
                return Ok(Some(EncodedDiffHighlight { old_blob, new_blob }));
            }
        }

        // 用单一租约贯穿对象读取与着色全过程，确保同作用域抢占覆盖 Git 子进程与后台线程池。
        let lease = self.acquire_scope_lease(scope);
        let mut requested_oids = Vec::with_capacity(2);

        if let Some(oid) = old_oid {
            requested_oids.push(oid);
        }

        if let Some(oid) = new_oid {
            requested_oids.push(oid);
        }

        let blobs =
            match lookup_blobs_with_lease(runner, &requested_oids, &cancel, scope, &lease).await {
                Ok(blobs) => blobs,
                Err(err) => {
                    let cancelled = cancel.is_cancelled()
                        || lease.combined_cancel.is_cancelled()
                        || !self.is_generation_current(scope, lease.generation);
                    self.release_scope_lease(scope, lease.generation);

                    if cancelled {
                        return Err(DiffBlobsHighlightError::Cancelled);
                    }

                    return Err(DiffBlobsHighlightError::from(err));
                }
            };

        if cancel.is_cancelled()
            || lease.combined_cancel.is_cancelled()
            || !self.is_generation_current(scope, lease.generation)
        {
            self.release_scope_lease(scope, lease.generation);
            return Err(DiffBlobsHighlightError::Cancelled);
        }

        let old_bytes = match extract_side_lookup(old_oid, &blobs) {
            SideBlobLookup::Bytes(bytes) => bytes,
            SideBlobLookup::NonBlob => {
                self.release_scope_lease(scope, lease.generation);
                return Ok(None);
            }
            SideBlobLookup::Missing(oid) => {
                self.release_scope_lease(scope, lease.generation);
                return Err(DiffBlobsHighlightError::MissingObject(oid.to_owned()));
            }
        };

        let new_bytes = match extract_side_lookup(new_oid, &blobs) {
            SideBlobLookup::Bytes(bytes) => bytes,
            SideBlobLookup::NonBlob => {
                self.release_scope_lease(scope, lease.generation);
                return Ok(None);
            }
            SideBlobLookup::Missing(oid) => {
                self.release_scope_lease(scope, lease.generation);
                return Err(DiffBlobsHighlightError::MissingObject(oid.to_owned()));
            }
        };

        if (old_bytes.len().max(new_bytes.len()) as u64) > request.warning_bytes {
            self.release_scope_lease(scope, lease.generation);
            return Ok(None);
        }

        let old_text = String::from_utf8_lossy(old_bytes).into_owned();
        let new_text = String::from_utf8_lossy(new_bytes).into_owned();

        let old_lang = languages::language_for_path(&request.old_path, Some(&old_text));
        let new_lang = languages::language_for_path(&request.new_path, Some(&new_text));

        if old_lang.is_none() && new_lang.is_none() {
            self.release_scope_lease(scope, lease.generation);
            return Ok(None);
        }

        let cache_key = (fingerprint, old_lang, new_lang);

        // 内容探测确定语言（如 Objective-C `.h` 或无扩展名脚本）后二次复查缓存，避免重复着色。
        if let Some((old_blob, new_blob)) = self.lookup_diff_cache(&cache_key) {
            self.release_scope_lease(scope, lease.generation);
            return Ok(Some(EncodedDiffHighlight { old_blob, new_blob }));
        }

        self.run_diff_highlight_with_lease(scope, lease, cache_key, old_text, new_text, cancel)
            .await
            .map(Some)
            .ok_or(DiffBlobsHighlightError::Cancelled)
    }
}

/// 离场时自动中止取消桥接任务的 RAII 守卫。
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 仅依据路径判断单侧是否可直接参与早期 `diff_cache` 命中；需要按未知扩展名探测正文时返回 `None`。
fn path_only_language(oid: Option<&str>, path: &str) -> Option<Option<String>> {
    if oid.is_none() {
        return Some(languages::language_for_path(path, Some("")));
    }

    match languages::path_language(path, None) {
        PathLanguage::Language(lang) => Some(Some(lang)),
        PathLanguage::Plaintext => Some(None),
        PathLanguage::Unknown => None,
    }
}

/// 按单侧声明的对象哈希分类提取字节、非 Blob 或缺失状态。
fn extract_side_lookup<'a>(
    oid: Option<&'a str>,
    blobs: &'a HashMap<String, CachedBlobLookup>,
) -> SideBlobLookup<'a> {
    let Some(hash) = oid else {
        return SideBlobLookup::Bytes(&[]);
    };

    match blobs.get(hash) {
        Some(CachedBlobLookup::Blob(bytes)) => SideBlobLookup::Bytes(bytes.as_slice()),
        Some(CachedBlobLookup::NonBlob) => SideBlobLookup::NonBlob,
        Some(CachedBlobLookup::Missing) | None => SideBlobLookup::Missing(hash),
    }
}

/// 在作用域租约保护下查询缺失 Blob；带作用域时合并外部取消与作用域抢占信号，确保子进程完整回收。
async fn lookup_blobs_with_lease(
    runner: &GitRunner,
    oids: &[&str],
    cancel: &CancelToken,
    scope: Option<&str>,
    lease: &ScopeLease,
) -> Result<HashMap<String, CachedBlobLookup>, CatFileBatchError> {
    if scope.is_none() {
        return lookup_blobs_cached(runner, oids, cancel.clone()).await;
    }

    let merged_cancel = CancelToken::new();
    let caller_cancel = cancel.clone();
    let scope_cancel = lease.combined_cancel.clone();
    let target_cancel = merged_cancel.clone();

    let _bridge = AbortOnDrop(tokio::spawn(async move {
        tokio::select! {
            () = caller_cancel.cancelled() => {}
            () = scope_cancel.cancelled() => {}
        }

        target_cancel.cancel();
    }));

    lookup_blobs_cached(runner, oids, merged_cancel).await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    use crate::git::LocalGitSettings;
    use crate::git::test_support::TempGitRepo;
    use crate::runtime::runtime;

    use super::*;
    use crate::syntax::{DiffSyntaxHighlightRequest, SyntaxStyle, decode_syntax_lines};

    /// 构造带无效 `git` 路径但共享仓库位置与不可变缓存的执行器，用于断言零二次 Git 执行。
    fn broken_git_runner(repo: &TempGitRepo) -> GitRunner {
        repo.runner().with_fixed_settings(LocalGitSettings {
            git_executable: "/nonexistent/spooky-git-must-not-run".to_owned(),
            ..LocalGitSettings::default()
        })
    }

    /// 同步解析仓库中指定修订或路径对应的完整对象哈希。
    async fn rev_parse(runner: &GitRunner, rev: &str) -> String {
        let out = runner
            .run(
                &["rev-parse".to_owned(), rev.to_owned()],
                None,
                CancelToken::new(),
            )
            .await
            .expect("rev-parse 应成功");

        String::from_utf8(out).expect("UTF-8").trim().to_owned()
    }

    #[test]
    fn highlight_diff_blobs_matches_full_text_and_reuses_both_caches_without_git() {
        let repo = TempGitRepo::new();
        let old_src = "let count = 1\n// old comment\n";
        let new_src = "let count = 2\nfunc greet() -> String { \"hi\" }\n";
        let objc_header = "@interface Ghost : NSObject\n@end\n";
        let shebang_script = "#!/usr/bin/env python3\ndef run():\n    return 42\n";

        repo.write_file("App.swift", old_src.as_bytes());
        repo.write_file("Ghost.h", objc_header.as_bytes());
        repo.write_file("tool", shebang_script.as_bytes());
        repo.commit_all("v1");

        let new_objc = "@interface Ghost : NSObject\n@property (nonatomic) int value;\n@end\n";
        let new_script = "#!/usr/bin/env python3\ndef run():\n    return 99\n";

        repo.write_file("App.swift", new_src.as_bytes());
        repo.write_file("Ghost.h", new_objc.as_bytes());
        repo.write_file("tool", new_script.as_bytes());
        repo.commit_all("v2");

        let runner = repo.runner();
        let no_git = broken_git_runner(&repo);
        let coordinator = SyntaxHighlightCoordinator::new();

        runtime().block_on(async {
            let old_swift = rev_parse(&runner, "HEAD~1:App.swift").await;
            let new_swift = rev_parse(&runner, "HEAD:App.swift").await;

            // 1. 常规双侧修改文件：结果必须与 `highlight_diff_encoded` 逐行逐片段等价。
            let blob_res = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(old_swift.clone()),
                        old_path: "App.swift".to_owned(),
                        new_oid: Some(new_swift.clone()),
                        new_path: "App.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024 * 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("Blob 着色不应出错")
                .expect("Blob 着色应返回结果");

            let text_res = SyntaxHighlightCoordinator::new()
                .highlight_diff_encoded(
                    DiffSyntaxHighlightRequest {
                        scope: None,
                        fingerprint: Vec::new(),
                        old_path: "App.swift".to_owned(),
                        old_text: old_src.to_owned(),
                        new_path: "App.swift".to_owned(),
                        new_text: new_src.to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        max_bytes: None,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("文本着色应成功");

            assert_eq!(blob_res.old_blob.as_slice(), text_res.old_blob.as_slice());
            assert_eq!(blob_res.new_blob.as_slice(), text_res.new_blob.as_slice());

            let new_lines = decode_syntax_lines(&blob_res.new_blob).expect("合法平面缓冲");
            assert_eq!(
                new_lines[0].first().and_then(|span| span.style),
                Some(SyntaxStyle::Keyword)
            );

            // 2. 同协调器二次调用命中 `diff_cache`（零 Git 执行且返回同一 `Arc`）。
            let cached_same = coordinator
                .highlight_diff_blobs(
                    &no_git,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(old_swift.clone()),
                        old_path: "App.swift".to_owned(),
                        new_oid: Some(new_swift.clone()),
                        new_path: "App.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024 * 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("diff_cache 命中不应出错")
                .expect("diff_cache 应零 Git 命中");

            assert!(Arc::ptr_eq(&blob_res.old_blob, &cached_same.old_blob));
            assert!(Arc::ptr_eq(&blob_res.new_blob, &cached_same.new_blob));

            // 3. 新建协调器仍命中 `GitRuntime.immutable_cache`（同样零 Git 执行）。
            let fresh_coordinator = SyntaxHighlightCoordinator::new();
            let cached_blob = fresh_coordinator
                .highlight_diff_blobs(
                    &no_git,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(old_swift.clone()),
                        old_path: "App.swift".to_owned(),
                        new_oid: Some(new_swift.clone()),
                        new_path: "App.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024 * 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("immutable_cache 命中不应出错")
                .expect("immutable_cache 应零 Git 命中");

            assert_eq!(
                cached_blob.old_blob.as_slice(),
                blob_res.old_blob.as_slice()
            );
            assert_eq!(
                cached_blob.new_blob.as_slice(),
                blob_res.new_blob.as_slice()
            );

            // 4. 仅单侧存在（新增文件 / 删除文件）与内容探测文件（Objective-C `.h` 与 `#!` 脚本）。
            let added = coordinator
                .highlight_diff_blobs(
                    &no_git,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: None,
                        old_path: "App.swift".to_owned(),
                        new_oid: Some(new_swift),
                        new_path: "App.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024 * 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("新增文件着色不应出错")
                .expect("新增文件应着色成功");
            assert!(added.old_blob.is_empty());
            assert_eq!(added.new_blob.as_slice(), blob_res.new_blob.as_slice());

            let old_h = rev_parse(&runner, "HEAD~1:Ghost.h").await;
            let new_h = rev_parse(&runner, "HEAD:Ghost.h").await;

            let header_first = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(old_h.clone()),
                        old_path: "Ghost.h".to_owned(),
                        new_oid: Some(new_h.clone()),
                        new_path: "Ghost.h".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024 * 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("Objective-C 头文件着色不应出错")
                .expect("Objective-C 头文件应着色成功");

            let header_second = coordinator
                .highlight_diff_blobs(
                    &no_git,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(old_h),
                        old_path: "Ghost.h".to_owned(),
                        new_oid: Some(new_h),
                        new_path: "Ghost.h".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024 * 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("Objective-C 头文件二次调用不应出错")
                .expect("Objective-C 头文件二次调用应复用缓存");
            assert!(Arc::ptr_eq(&header_first.new_blob, &header_second.new_blob));

            let old_tool = rev_parse(&runner, "HEAD~1:tool").await;
            let new_tool = rev_parse(&runner, "HEAD:tool").await;

            let script_first = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(old_tool.clone()),
                        old_path: "tool".to_owned(),
                        new_oid: Some(new_tool.clone()),
                        new_path: "tool".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024 * 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("无扩展名 #! 脚本着色不应出错")
                .expect("无扩展名 #! 脚本应按内容识别并着色");

            let script_second = coordinator
                .highlight_diff_blobs(
                    &no_git,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(old_tool),
                        old_path: "tool".to_owned(),
                        new_oid: Some(new_tool),
                        new_path: "tool".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024 * 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("无扩展名脚本二次调用不应出错")
                .expect("无扩展名脚本二次调用应复用缓存");
            assert!(Arc::ptr_eq(&script_first.new_blob, &script_second.new_blob));
        });
    }

    #[test]
    fn highlight_diff_blobs_handles_missing_non_blob_threshold_utf8_and_short_circuits() {
        let repo = TempGitRepo::new();
        let valid_swift = b"let x = 1\n";
        let lossy_swift = b"let name = \"\xff\xfe\"\nlet after = 2\n";

        repo.write_file("ok.swift", valid_swift);
        repo.write_file("lossy.swift", lossy_swift);
        repo.commit_all("initial");

        let runner = repo.runner();
        let no_git = broken_git_runner(&repo);
        let coordinator = SyntaxHighlightCoordinator::new();

        runtime().block_on(async {
            let blob_ok = rev_parse(&runner, "HEAD:ok.swift").await;
            let blob_lossy = rev_parse(&runner, "HEAD:lossy.swift").await;
            let commit_oid = rev_parse(&runner, "HEAD").await;
            let tree_oid = rev_parse(&runner, "HEAD^{tree}").await;
            let missing_oid = "0123456789abcdef0123456789abcdef01234567".to_owned();

            // 1. 缺失 OID 与底层执行失败必须返回明确错误，不能折叠成 `Ok(None)`。
            let missing = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(blob_ok.clone()),
                        old_path: "ok.swift".to_owned(),
                        new_oid: Some(missing_oid.clone()),
                        new_path: "ok.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024,
                    },
                    CancelToken::new(),
                )
                .await;
            assert_eq!(
                missing,
                Err(DiffBlobsHighlightError::MissingObject(missing_oid))
            );

            let exec_err = coordinator
                .highlight_diff_blobs(
                    &no_git,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: None,
                        old_path: "lossy.swift".to_owned(),
                        new_oid: Some(blob_lossy.clone()),
                        new_path: "lossy.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024,
                    },
                    CancelToken::new(),
                )
                .await;
            assert!(matches!(
                exec_err,
                Err(DiffBlobsHighlightError::Execution(_))
            ));

            // 2. 非 Blob 对象（提交 / 树，等同子模块或目录对象）必须被过滤并正常返回 `Ok(None)`。
            let non_blob_commit = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: None,
                        old_path: "sub.swift".to_owned(),
                        new_oid: Some(commit_oid),
                        new_path: "sub.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024,
                    },
                    CancelToken::new(),
                )
                .await;
            assert_eq!(non_blob_commit, Ok(None));

            let non_blob_tree = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: Some(tree_oid),
                        old_path: "dir.swift".to_owned(),
                        new_oid: None,
                        new_path: "dir.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024,
                    },
                    CancelToken::new(),
                )
                .await;
            assert_eq!(non_blob_tree, Ok(None));

            // 3. 阈值校验：精确边界允许着色，超过阈值或为 0 时必须正常返回 `Ok(None)`（即使此前大阈值已缓存）。
            let exact_limit = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: None,
                        old_path: "ok.swift".to_owned(),
                        new_oid: Some(blob_ok.clone()),
                        new_path: "ok.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: valid_swift.len() as u64,
                    },
                    CancelToken::new(),
                )
                .await;
            assert!(matches!(exact_limit, Ok(Some(_))));

            let over_limit = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: None,
                        old_path: "ok.swift".to_owned(),
                        new_oid: Some(blob_ok.clone()),
                        new_path: "ok.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: (valid_swift.len() - 1) as u64,
                    },
                    CancelToken::new(),
                )
                .await;
            assert_eq!(over_limit, Ok(None));

            let zero_limit = coordinator
                .highlight_diff_blobs(
                    &no_git,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: None,
                        old_path: "ok.swift".to_owned(),
                        new_oid: Some(blob_ok.clone()),
                        new_path: "ok.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 0,
                    },
                    CancelToken::new(),
                )
                .await;
            assert_eq!(zero_limit, Ok(None));

            // 4. 非法 UTF-8 字节经 lossy 解码容错着色，且阈值按原始 Blob 字节长度校验。
            let lossy_res = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: None,
                        old_path: "lossy.swift".to_owned(),
                        new_oid: Some(blob_lossy),
                        new_path: "lossy.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: lossy_swift.len() as u64,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("非法 UTF-8 字节不应出错")
                .expect("非法 UTF-8 字节应容错着色");

            let lossy_lines = decode_syntax_lines(&lossy_res.new_blob).expect("合法平面缓冲");
            assert!(lossy_lines.len() >= 2);
            assert_eq!(
                lossy_lines[0].first().and_then(|span| span.style),
                Some(SyntaxStyle::Keyword)
            );
            assert_eq!(
                lossy_lines[1].first().and_then(|span| span.style),
                Some(SyntaxStyle::Keyword)
            );

            // 5. 开关关闭、纯文本路径与全空 OID 均零 Git 短路并返回 `Ok(None)`。
            for req in [
                GitDiffBlobsRequest {
                    scope: None,
                    old_oid: Some(blob_ok.clone()),
                    old_path: "ok.swift".to_owned(),
                    new_oid: None,
                    new_path: "ok.swift".to_owned(),
                    syntax_enabled: false,
                    diff_syntax_enabled: true,
                    warning_bytes: 1024,
                },
                GitDiffBlobsRequest {
                    scope: None,
                    old_oid: Some(blob_ok.clone()),
                    old_path: "ok.swift".to_owned(),
                    new_oid: None,
                    new_path: "ok.swift".to_owned(),
                    syntax_enabled: true,
                    diff_syntax_enabled: false,
                    warning_bytes: 1024,
                },
                GitDiffBlobsRequest {
                    scope: None,
                    old_oid: Some(blob_ok.clone()),
                    old_path: "notes.txt".to_owned(),
                    new_oid: None,
                    new_path: "readme.txt".to_owned(),
                    syntax_enabled: true,
                    diff_syntax_enabled: true,
                    warning_bytes: 1024,
                },
                GitDiffBlobsRequest {
                    scope: None,
                    old_oid: None,
                    old_path: "ok.swift".to_owned(),
                    new_oid: None,
                    new_path: "ok.swift".to_owned(),
                    syntax_enabled: true,
                    diff_syntax_enabled: true,
                    warning_bytes: 1024,
                },
            ] {
                assert_eq!(
                    coordinator
                        .highlight_diff_blobs(&no_git, req, CancelToken::new())
                        .await,
                    Ok(None)
                );
            }

            // 6. 非法 OID 返回 `InvalidObjectId`，预取消令牌返回 `Cancelled`。
            assert_eq!(
                coordinator
                    .highlight_diff_blobs(
                        &no_git,
                        GitDiffBlobsRequest {
                            scope: None,
                            old_oid: Some("HEAD".to_owned()),
                            old_path: "ok.swift".to_owned(),
                            new_oid: None,
                            new_path: "ok.swift".to_owned(),
                            syntax_enabled: true,
                            diff_syntax_enabled: true,
                            warning_bytes: 1024,
                        },
                        CancelToken::new(),
                    )
                    .await,
                Err(DiffBlobsHighlightError::InvalidObjectId)
            );

            let cancelled = CancelToken::new();
            cancelled.cancel();

            assert_eq!(
                coordinator
                    .highlight_diff_blobs(
                        &no_git,
                        GitDiffBlobsRequest {
                            scope: None,
                            old_oid: None,
                            old_path: "ok.swift".to_owned(),
                            new_oid: Some(blob_ok),
                            new_path: "ok.swift".to_owned(),
                            syntax_enabled: true,
                            diff_syntax_enabled: true,
                            warning_bytes: 1024,
                        },
                        cancelled,
                    )
                    .await,
                Err(DiffBlobsHighlightError::Cancelled)
            );
        });
    }

    #[test]
    fn highlight_diff_blobs_scope_preemption_cancels_stale_without_cache_pollution() {
        /// 确定性门禁状态：仅暂停首个后台着色请求，待同作用域抢占完成后再放行。
        struct GateState {
            /// 首个请求是否已进入门禁。
            entered: bool,

            /// 门禁是否已放行。
            released: bool,
        }

        let repo = TempGitRepo::new();
        repo.write_file("stale.swift", b"let stale = 1\n");
        repo.write_file("fresh.swift", b"let fresh = 2\n");
        repo.commit_all("initial");

        let runner = repo.runner();
        let coordinator = Arc::new(SyntaxHighlightCoordinator::new());

        let gate = Arc::new((
            Mutex::new(GateState {
                entered: false,
                released: false,
            }),
            Condvar::new(),
        ));

        let gate_hook = Arc::clone(&gate);
        let armed = Arc::new(AtomicBool::new(true));
        let armed_hook = Arc::clone(&armed);

        coordinator.set_test_gate(Some(Arc::new(move || {
            if !armed_hook.swap(false, Ordering::SeqCst) {
                return;
            }

            let (lock, cvar) = &*gate_hook;
            let mut state = lock.lock().expect("gate lock");
            state.entered = true;
            cvar.notify_all();

            while !state.released {
                state = cvar.wait(state).expect("gate wait");
            }
        })));

        runtime().block_on(async {
            let stale_oid = rev_parse(&runner, "HEAD:stale.swift").await;
            let fresh_oid = rev_parse(&runner, "HEAD:fresh.swift").await;

            let req1_coordinator = Arc::clone(&coordinator);
            let req1_runner = runner.clone();
            let stale_oid_clone = stale_oid.clone();

            let req1_handle = tokio::spawn(async move {
                req1_coordinator
                    .highlight_diff_blobs(
                        &req1_runner,
                        GitDiffBlobsRequest {
                            scope: Some("blob-diff".to_owned()),
                            old_oid: None,
                            old_path: "stale.swift".to_owned(),
                            new_oid: Some(stale_oid_clone),
                            new_path: "stale.swift".to_owned(),
                            syntax_enabled: true,
                            diff_syntax_enabled: true,
                            warning_bytes: 1024,
                        },
                        CancelToken::new(),
                    )
                    .await
            });

            // 在阻塞池外确定性等待首个请求进入后台着色门禁。
            let wait_gate = Arc::clone(&gate);
            tokio::task::spawn_blocking(move || {
                let (lock, cvar) = &*wait_gate;
                let mut state = lock.lock().expect("gate lock");

                while !state.entered {
                    state = cvar.wait(state).expect("wait entered");
                }
            })
            .await
            .expect("wait join");

            // 首个请求停在门禁时，同作用域新请求立即非阻塞完成。
            let fresh_res = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: Some("blob-diff".to_owned()),
                        old_oid: None,
                        old_path: "fresh.swift".to_owned(),
                        new_oid: Some(fresh_oid),
                        new_path: "fresh.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("抢占请求不应出错")
                .expect("抢占请求应成功完成");

            let fresh_lines = decode_syntax_lines(&fresh_res.new_blob).expect("合法平面缓冲");
            assert_eq!(
                fresh_lines[0].first().and_then(|span| span.style),
                Some(SyntaxStyle::Keyword)
            );

            // 放行门禁，验证被抢占的旧请求返回 `Cancelled` 错误且不污染 `diff_cache`。
            {
                let (lock, cvar) = &*gate;
                let mut state = lock.lock().expect("gate lock");
                state.released = true;
                cvar.notify_all();
            }

            let stale_res = req1_handle.await.expect("req1 join");
            assert_eq!(stale_res, Err(DiffBlobsHighlightError::Cancelled));

            // 确认旧请求结束后未把过期条目写入缓存，后续独立请求仍可正常计算。
            let retry_res = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: Some("blob-diff".to_owned()),
                        old_oid: None,
                        old_path: "stale.swift".to_owned(),
                        new_oid: Some(stale_oid),
                        new_path: "stale.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024,
                    },
                    CancelToken::new(),
                )
                .await
                .expect("独立重试不应出错")
                .expect("独立重试应正常着色");

            assert!(!retry_res.new_blob.is_empty());
        });
    }

    #[test]
    fn highlight_diff_blobs_rejects_short_oids_without_polluting_immutable_cache() {
        let repo = TempGitRepo::new();
        repo.write_file("short.swift", b"let value = 1\n");
        repo.commit_all("initial");

        let runner = repo.runner();
        let coordinator = SyntaxHighlightCoordinator::new();

        runtime().block_on(async {
            let full_oid = rev_parse(&runner, "HEAD:short.swift").await;
            let short_oid = full_oid[..7].to_owned();

            let result = coordinator
                .highlight_diff_blobs(
                    &runner,
                    GitDiffBlobsRequest {
                        scope: None,
                        old_oid: None,
                        old_path: "short.swift".to_owned(),
                        new_oid: Some(short_oid),
                        new_path: "short.swift".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        warning_bytes: 1024,
                    },
                    CancelToken::new(),
                )
                .await;

            assert_eq!(result, Err(DiffBlobsHighlightError::InvalidObjectId));
            assert!(repo.runtime().immutable_cache().is_empty());
        });
    }
}
