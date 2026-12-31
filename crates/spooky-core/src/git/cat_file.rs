//! 跨平台 `cat-file --batch` 类型化解析与按单对象键复用的不可变 Blob 批量读取。

use std::collections::{HashMap, HashSet};
use std::fmt;

use memchr::memchr;

use crate::runtime::CancelToken;

use super::cache::ImmutableReadKey;
use super::command::is_full_object_id;
use super::error::GitExecutionError;
use super::{GitLocation, GitRunner};

/// 单对象批量查询的分类结果，明确区分常规 Blob、非 Blob 对象与仓库中缺失的对象。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachedBlobLookup {
    /// 常规 Blob 对象及其原始字节（已命中或已写回不可变缓存）。
    Blob(Vec<u8>),

    /// 对象存在于仓库中但类型不是 `"blob"`（如提交、树或标签），不写入 Blob 不可变缓存。
    NonBlob,

    /// 仓库对象库中缺失该对象。
    Missing,
}

/// `cat-file --batch` 输出不符合 `<oid> <type> <size>\n<bytes>\n` 或 `<oid> missing\n` 协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MalformedCatFileBatch;

impl fmt::Display for MalformedCatFileBatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("malformed cat-file --batch output")
    }
}

impl std::error::Error for MalformedCatFileBatch {}

/// 批量读取不可变 Blob 对象时可能发生的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatFileBatchError {
    /// 传入了未通过 `is_full_object_id` 校验的非法或缩写对象标识。
    InvalidObjectId,

    /// Git 命令执行失败、被取消或 SSH 传输错误。
    Execution(Box<GitExecutionError>),

    /// `cat-file --batch` 标准输出格式损坏。
    MalformedOutput,
}

impl From<GitExecutionError> for CatFileBatchError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(Box::new(error))
    }
}

impl From<MalformedCatFileBatch> for CatFileBatchError {
    fn from(_: MalformedCatFileBatch) -> Self {
        Self::MalformedOutput
    }
}

impl fmt::Display for CatFileBatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidObjectId => formatter.write_str("invalid git object id"),
            Self::Execution(error) => error.fmt(formatter),
            Self::MalformedOutput => formatter.write_str("malformed cat-file --batch output"),
        }
    }
}

impl std::error::Error for CatFileBatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(error) => Some(error.as_ref()),
            Self::InvalidObjectId | Self::MalformedOutput => None,
        }
    }
}

/// 构造与 `GitRunner::immutable_run(["cat-file", "blob", oid])` 一致的单对象缓存键。
pub fn blob_cache_key(location: &GitLocation, oid: &str) -> ImmutableReadKey {
    let arguments = ["cat-file".to_owned(), "blob".to_owned(), oid.to_owned()];
    ImmutableReadKey::new(location.clone(), &arguments, None)
}

/// 解析 `cat-file --batch` 的二进制安全输出，保留每个存在对象的类型与原始字节。
///
/// 每个存在对象为 `<oid> <type> <size>\n<bytes>\n`，不存在的对象为 `<oid> missing\n`。
pub fn parse_cat_file_batch_objects(
    output: &[u8],
) -> Result<HashMap<String, (String, Vec<u8>)>, MalformedCatFileBatch> {
    let mut objects = HashMap::new();
    let mut index = 0usize;

    while index < output.len() {
        let Some(offset) = memchr(b'\n', &output[index..]) else {
            return Err(MalformedCatFileBatch);
        };

        let newline = index + offset;
        let header_text = String::from_utf8_lossy(&output[index..newline]);
        let header: Vec<&str> = header_text
            .split(' ')
            .filter(|part| !part.is_empty())
            .collect();

        index = newline + 1;

        // 子模块等不在当前仓库对象库中的哈希会返回 `missing`，跳过即可。
        if header.len() == 2 && header[1] == "missing" {
            continue;
        }

        if header.len() != 3 || !is_full_object_id(header[0]) {
            return Err(MalformedCatFileBatch);
        }

        let Ok(size) = header[2].parse::<usize>() else {
            return Err(MalformedCatFileBatch);
        };

        // 正文后紧跟单个 `\n`，剩余长度必须严格大于声明的字节数。
        if output.len().saturating_sub(index) <= size || output[index + size] != b'\n' {
            return Err(MalformedCatFileBatch);
        }

        let object_type = header[1].to_owned();
        let bytes = output[index..index + size].to_vec();
        objects.insert(header[0].to_owned(), (object_type, bytes));
        index += size + 1;
    }

    Ok(objects)
}

/// 按完整对象哈希批量查询不可变 Blob 内容，优先命中 `GitRuntime.immutable_cache` 并保留非 Blob 与缺失区分。
///
/// 缺失项去重后经单次非交互 `cat-file --batch` 批量拉取，仅将 `"blob"` 对象按单对象键写回缓存。
pub async fn lookup_blobs_cached(
    runner: &GitRunner,
    oids: &[&str],
    cancel: CancelToken,
) -> Result<HashMap<String, CachedBlobLookup>, CatFileBatchError> {
    for &oid in oids {
        if !is_full_object_id(oid) {
            return Err(CatFileBatchError::InvalidObjectId);
        }
    }

    if oids.is_empty() {
        return Ok(HashMap::new());
    }

    let cache = runner.runtime().immutable_cache();
    let location = runner.location();
    let mut results = HashMap::with_capacity(oids.len());
    let mut missing = Vec::new();
    let mut seen_missing = HashSet::new();

    // 优先逐个查单对象不可变缓存，仅把未命中的去重哈希送入批量读取。
    for &oid in oids {
        if results.contains_key(oid) || seen_missing.contains(oid) {
            continue;
        }

        let key = blob_cache_key(location, oid);

        if let Some(bytes) = cache.get(&key) {
            results.insert(oid.to_owned(), CachedBlobLookup::Blob(bytes));
        } else {
            seen_missing.insert(oid);
            missing.push(oid);
        }
    }

    if missing.is_empty() {
        return Ok(results);
    }

    let mut stdin_payload = String::new();

    for oid in &missing {
        stdin_payload.push_str(oid);
        stdin_payload.push('\n');
    }

    let args = vec!["cat-file".to_owned(), "--batch".to_owned()];

    // 后台对象读取禁用交互提示，避免触发认证或签名弹窗。
    let output = runner
        .allowing_interaction(false)
        .run(&args, Some(stdin_payload.as_bytes()), cancel)
        .await?;

    let mut parsed = parse_cat_file_batch_objects(&output)?;

    // 仅将 `"blob"` 对象按单对象键写回缓存，并显式区分非 Blob 与仓库缺失对象。
    for oid in missing {
        match parsed.remove(oid) {
            Some((object_type, bytes)) if object_type == "blob" => {
                cache.store(blob_cache_key(location, oid), bytes.clone());
                results.insert(oid.to_owned(), CachedBlobLookup::Blob(bytes));
            }

            Some(_) => {
                results.insert(oid.to_owned(), CachedBlobLookup::NonBlob);
            }

            None => {
                results.insert(oid.to_owned(), CachedBlobLookup::Missing);
            }
        }
    }

    Ok(results)
}

/// 按完整对象哈希批量读取不可变 Blob 内容，优先命中 `GitRuntime.immutable_cache` 并过滤非 Blob 与缺失对象。
pub async fn read_blobs_cached(
    runner: &GitRunner,
    oids: &[&str],
    cancel: CancelToken,
) -> Result<HashMap<String, Vec<u8>>, CatFileBatchError> {
    let looked_up = lookup_blobs_cached(runner, oids, cancel).await?;
    let mut found = HashMap::with_capacity(looked_up.len());

    for (oid, entry) in looked_up {
        if let CachedBlobLookup::Blob(bytes) = entry {
            found.insert(oid, bytes);
        }
    }

    Ok(found)
}

#[cfg(test)]
mod tests {
    use crate::git::test_support::TempGitRepo;
    use crate::git::{GitErrorKind, LocalGitSettings};
    use crate::runtime::runtime;

    use super::*;

    /// 构造带无效 `git` 路径但共享位置与缓存的派生执行器，用于断言零二次 Git 调用。
    fn broken_git_runner(repo: &TempGitRepo) -> GitRunner {
        repo.runner().with_fixed_settings(LocalGitSettings {
            git_executable: "/nonexistent/spooky-git-must-not-run".to_owned(),
            ..LocalGitSettings::default()
        })
    }

    #[test]
    fn parse_cat_file_batch_objects_preserves_types_binary_and_rejects_malformed() {
        let oid_blob = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let oid_commit = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let oid_tree = "cccccccccccccccccccccccccccccccccccccccc";
        let oid_missing = "dddddddddddddddddddddddddddddddddddddddd";
        let oid_empty = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

        let binary_payload = [0u8, 1, b'\n', 0xFF, b'\r', b'\n'];
        let commit_payload = format!("tree {oid_tree}\n\n{oid_blob} blob 4\n");
        let tree_payload = b"100644 file.txt\0\x01\x02\x03\x04";

        let mut raw = Vec::new();
        raw.extend_from_slice(format!("{oid_blob} blob {}\n", binary_payload.len()).as_bytes());
        raw.extend_from_slice(&binary_payload);
        raw.push(b'\n');
        raw.extend_from_slice(format!("{oid_missing} missing\n").as_bytes());
        raw.extend_from_slice(format!("{oid_commit} commit {}\n", commit_payload.len()).as_bytes());
        raw.extend_from_slice(commit_payload.as_bytes());
        raw.push(b'\n');
        raw.extend_from_slice(format!("{oid_tree} tree {}\n", tree_payload.len()).as_bytes());
        raw.extend_from_slice(tree_payload);
        raw.push(b'\n');
        raw.extend_from_slice(format!("{oid_empty} blob 0\n\n").as_bytes());

        let parsed = parse_cat_file_batch_objects(&raw).expect("合法输出应解析成功");
        assert_eq!(parsed.len(), 4);
        assert_eq!(
            parsed.get(oid_blob),
            Some(&("blob".to_owned(), binary_payload.to_vec()))
        );
        assert_eq!(
            parsed.get(oid_commit),
            Some(&("commit".to_owned(), commit_payload.into_bytes()))
        );
        assert_eq!(
            parsed.get(oid_tree),
            Some(&("tree".to_owned(), tree_payload.to_vec()))
        );
        assert_eq!(
            parsed.get(oid_empty),
            Some(&("blob".to_owned(), Vec::new()))
        );
        assert!(!parsed.contains_key(oid_missing));

        assert!(
            parse_cat_file_batch_objects(b"")
                .expect("空输入应返回空映射")
                .is_empty()
        );

        let malformed_cases: Vec<Vec<u8>> = vec![
            b"no-newline-header".to_vec(),
            b"zzzz blob 1\na\n".to_vec(),
            format!("{oid_blob} blob\nabc\n").into_bytes(),
            format!("{oid_blob} blob 1 extra\na\n").into_bytes(),
            format!("{oid_blob} blob -1\n\n").into_bytes(),
            format!("{oid_blob} blob 999999999999999999999999999999\n\n").into_bytes(),
            format!("{oid_blob} blob 10\nabc\n").into_bytes(),
            format!("{oid_blob} blob 3\nabcX").into_bytes(),
            format!("{oid_blob} blob 3\nabc").into_bytes(),
        ];

        for malformed in &malformed_cases {
            assert_eq!(
                parse_cat_file_batch_objects(malformed),
                Err(MalformedCatFileBatch)
            );
        }
    }

    #[test]
    fn read_blobs_cached_populates_immutable_cache_and_filters_non_blobs() {
        let repo = TempGitRepo::new();
        repo.write_file("a.swift", b"let a = 1\n");
        repo.write_file("b.swift", b"let b = 2\r\n");
        repo.commit_all("initial");

        let runner = repo.runner();
        let no_git = broken_git_runner(&repo);

        runtime().block_on(async {
            let resolve = |rev: &str| {
                let runner = runner.clone();
                let rev = rev.to_owned();

                async move {
                    let out = runner
                        .run(&["rev-parse".to_owned(), rev], None, CancelToken::new())
                        .await
                        .expect("rev-parse 应成功");
                    String::from_utf8(out).expect("UTF-8").trim().to_owned()
                }
            };

            let blob_a = resolve("HEAD:a.swift").await;
            let blob_b = resolve("HEAD:b.swift").await;
            let commit_oid = resolve("HEAD").await;
            let tree_oid = resolve("HEAD^{tree}").await;
            let missing_oid = "0123456789abcdef0123456789abcdef01234567";

            // 首次批量读取混合 Blob、重复 OID、非 Blob（commit / tree）与缺失 OID。
            let first = read_blobs_cached(
                &runner,
                &[
                    &blob_a,
                    &blob_a,
                    &blob_b,
                    &commit_oid,
                    &tree_oid,
                    missing_oid,
                ],
                CancelToken::new(),
            )
            .await
            .expect("批量读取应成功");

            assert_eq!(first.len(), 2);
            assert_eq!(
                first.get(&blob_a).map(Vec::as_slice),
                Some(&b"let a = 1\n"[..])
            );
            assert_eq!(
                first.get(&blob_b).map(Vec::as_slice),
                Some(&b"let b = 2\r\n"[..])
            );
            assert!(!first.contains_key(&commit_oid));
            assert!(!first.contains_key(&tree_oid));
            assert!(!first.contains_key(missing_oid));

            // 仅 Blob 写入单对象不可变缓存，非 Blob 与缺失对象不污染缓存。
            assert_eq!(repo.runtime().immutable_cache().len(), 2);

            // 二次读取走不可变缓存，即使底层 git 路径无效也必须命中成功。
            let second = read_blobs_cached(&no_git, &[&blob_a, &blob_b], CancelToken::new())
                .await
                .expect("缓存命中应零 Git 执行");
            assert_eq!(second, first);

            // 验证单对象缓存键与 `GitRunner::immutable_run(["cat-file", "blob", oid])` 完全互通。
            let direct = no_git
                .immutable_run(
                    &["cat-file".to_owned(), "blob".to_owned(), blob_b.clone()],
                    None,
                    CancelToken::new(),
                )
                .await
                .expect("单对象不可变读取应直接命中共享缓存");
            assert_eq!(direct, b"let b = 2\r\n");

            // 非法 OID 在启动任何 Git 进程前即被拒绝。
            let invalid = read_blobs_cached(&no_git, &["--help"], CancelToken::new()).await;
            assert_eq!(invalid, Err(CatFileBatchError::InvalidObjectId));

            // 预取消令牌在未命中缓存时中止读取并返回取消错误。
            let pre_cancelled = CancelToken::new();
            pre_cancelled.cancel();

            let cancelled = read_blobs_cached(&runner, &[missing_oid], pre_cancelled).await;
            assert!(matches!(
                cancelled,
                Err(CatFileBatchError::Execution(ref inner))
                    if matches!(
                        inner.as_ref(),
                        GitExecutionError::Git(err)
                            if err.kind == GitErrorKind::Cancelled && err.is_cancelled()
                    )
            ));
        });
    }

    #[test]
    fn rejects_abbreviated_object_ids_and_accepts_full_sha256() {
        let repo = TempGitRepo::new();
        repo.write_file("short.swift", b"let short = 1\n");
        repo.commit_all("initial");

        let runner = repo.runner();

        runtime().block_on(async {
            let out = runner
                .run(
                    &["rev-parse".to_owned(), "HEAD:short.swift".to_owned()],
                    None,
                    CancelToken::new(),
                )
                .await
                .expect("rev-parse should succeed");
            let full_oid = String::from_utf8(out).expect("UTF-8").trim().to_owned();
            let short_oid = &full_oid[..7];

            // 1. 缩写哈希必须被 `read_blobs_cached` 拒绝，且不污染不可变缓存。
            let short_result = read_blobs_cached(&runner, &[short_oid], CancelToken::new()).await;
            assert_eq!(short_result, Err(CatFileBatchError::InvalidObjectId));
            assert!(repo.runtime().immutable_cache().is_empty());

            // 2. `parse_cat_file_batch_objects` 拒绝缩写头并接受完整 64 位 SHA-256 对象头。
            assert_eq!(
                parse_cat_file_batch_objects(format!("{short_oid} blob 1\na\n").as_bytes()),
                Err(MalformedCatFileBatch)
            );

            let sha256_oid = "a".repeat(64);
            let parsed_sha256 =
                parse_cat_file_batch_objects(format!("{sha256_oid} blob 2\nhi\n").as_bytes())
                    .expect("64-char SHA-256 header should parse");
            assert_eq!(
                parsed_sha256.get(&sha256_oid),
                Some(&("blob".to_owned(), b"hi".to_vec()))
            );
        });
    }
}
