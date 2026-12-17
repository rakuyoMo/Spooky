//! 仓库历史查询服务与版本比较服务，严格区分不可变对象查询与受配置影响的动态查询。

use crate::file_views::{
    FILE_PATH_OPTIONS, FileContributor, RepositoryContributors, STORED_PATH_OPTIONS,
    file_pathspecs, needs_file_change_scope, parse_file_contributors,
    parse_repository_contributors,
};
use crate::git::{GitExecutionOptions, GitRunner, LOG_OPTIONS, is_valid_object_id};
use crate::runtime::CancelToken;

use super::HistoryError;
use super::commit::{
    CommitDiffRaw, CommitFileChange, HISTORY_COMMIT_FORMAT, HistoryCommitIndex, HistoryPage,
    HistoryPageRaw, MergeDiffMode, build_commit_diff, encode_history_records,
    materialize_history_commits, parse_commit_file_changes, parse_history_commits_indexed,
    roots_input,
};
use super::query::{HistoryPatternType, HistoryQuerySpec, resolve_pattern_type, resolve_query};

/// 历史读取服务：分页查询、提交详情变更集、补丁读取、计数、定位与可达性判断。
#[derive(Debug, Clone)]
pub struct RepositoryHistory {
    /// 共享的本机或服务器执行器。
    runner: GitRunner,
}

impl RepositoryHistory {
    /// 创建只读历史服务。
    pub fn new(runner: GitRunner) -> Self {
        Self { runner }
    }

    /// 返回关联的 Git 执行器引用。
    pub fn runner(&self) -> &GitRunner {
        &self.runner
    }

    /// 读取固定根集合按查询筛选、排序后的一页提交；空集合表示仓库没有可显示的提交。
    pub async fn page(
        &self,
        roots: &[String],
        query: &HistoryQuerySpec,
        offset: usize,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<HistoryPage, HistoryError> {
        let (raw_bytes, indices, has_more) = self
            .fetch_page_indexed(roots, query, offset, limit, cancel)
            .await?;

        Ok(HistoryPage {
            commits: materialize_history_commits(&raw_bytes, &indices),
            has_more,
        })
    }

    /// 读取固定根集合的一页原始字节与 80 字节小端序描述符表；存在下一页时截断多余的末尾提交。
    pub async fn page_raw(
        &self,
        roots: &[String],
        query: &HistoryQuerySpec,
        offset: usize,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<HistoryPageRaw, HistoryError> {
        let (raw_bytes, indices, has_more) = self
            .fetch_page_indexed(roots, query, offset, limit, cancel)
            .await?;

        Ok(HistoryPageRaw {
            raw_bytes,
            records: encode_history_records(&indices),
            has_more,
        })
    }

    /// 根提交显式显示全部新增，合并提交按指定方式比较；变更集只由提交哈希与方式决定。
    pub async fn changes(
        &self,
        commit: &str,
        merge_mode: MergeDiffMode,
        cancel: CancelToken,
    ) -> Result<Vec<CommitFileChange>, HistoryError> {
        if !is_valid_object_id(commit) {
            return Err(HistoryError::InvalidQuery);
        }

        let mut args = owned_slice(LOG_OPTIONS);
        args.extend([
            "show".to_owned(),
            "--format=".to_owned(),
            "--root".to_owned(),
        ]);
        args.extend(owned_slice(merge_mode.arguments()));
        args.extend([
            "--no-color".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "--raw".to_owned(),
            "--numstat".to_owned(),
            "--no-abbrev".to_owned(),
            "-z".to_owned(),
            "-M".to_owned(),
            commit.to_owned(),
            "--".to_owned(),
        ]);

        let output = self.runner.immutable_run(&args, None, cancel).await?;
        parse_commit_file_changes(&output, merge_mode == MergeDiffMode::MergedFilePaths)
    }

    /// 按需加载指定提交的文件补丁，不沿历史搜索更早修改；补丁按提交哈希、方式与路径缓存。
    #[expect(
        clippy::too_many_arguments,
        reason = "需完整透传合并方式、Diff 选项、阈值与放行开关"
    )]
    pub async fn diff(
        &self,
        commit: &str,
        file: &CommitFileChange,
        merge_mode: MergeDiffMode,
        options: &super::DiffOptions,
        warning_kilobytes: usize,
        show_large: bool,
        cancel: CancelToken,
    ) -> Result<CommitDiffRaw, HistoryError> {
        if !is_valid_object_id(commit) {
            return Err(HistoryError::InvalidQuery);
        }

        let paths = collect_file_paths(file);

        let scope = if needs_file_change_scope(&paths) {
            self.changes(commit, merge_mode, cancel.clone()).await?
        } else {
            Vec::new()
        };

        let changed_paths = flatten_changed_paths(scope);
        let pathspecs = file_pathspecs(&paths, &changed_paths);

        let mut args = owned_slice(FILE_PATH_OPTIONS);
        args.extend(owned_slice(LOG_OPTIONS));
        args.extend([
            "show".to_owned(),
            "--format=".to_owned(),
            "--root".to_owned(),
        ]);
        args.extend(owned_slice(merge_mode.arguments()));
        args.extend([
            "--no-color".to_owned(),
            "--word-diff=none".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "--full-index".to_owned(),
            "-M".to_owned(),
            "--src-prefix=a/".to_owned(),
            "--dst-prefix=b/".to_owned(),
        ]);
        args.extend(options.arguments());
        args.push(commit.to_owned());
        args.push("--".to_owned());
        args.extend(pathspecs);

        let patch = self.runner.immutable_run(&args, None, cancel).await?;
        build_commit_diff(patch, options, warning_kilobytes, show_large)
    }

    /// 按查询统计固定根集合里的提交数，最多数到 `limit`；条件编译不了时为 `0`。
    pub async fn count(
        &self,
        roots: &[String],
        query: &HistoryQuerySpec,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<usize, HistoryError> {
        if limit == 0 || !roots.iter().all(|root| is_valid_object_id(root)) {
            return Err(HistoryError::InvalidQuery);
        }

        if roots.is_empty() {
            return Ok(0);
        }

        let Some(resolved) = resolve_query(&self.runner, query, cancel.clone()).await? else {
            return Ok(0);
        };

        if !resolved.effective_hash_prefixes().is_empty() {
            let (raw_bytes, _) = self
                .fetch_hash_matches_raw(&resolved, roots, &[], cancel)
                .await?;
            let indices = parse_history_commits_indexed(&raw_bytes)?;
            return Ok(indices.len().min(limit));
        }

        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.extend([
            "rev-list".to_owned(),
            "--count".to_owned(),
            format!("--max-count={limit}"),
        ]);
        args.extend(resolved.filter_arguments());
        args.push("--stdin".to_owned());
        args.push("--".to_owned());
        args.extend(resolved.effective_paths());

        let input = roots_input(roots);
        let output = self
            .runner
            .immutable_run(&args, Some(&input), cancel)
            .await?;

        let text = String::from_utf8_lossy(&output);

        text.trim()
            .parse::<usize>()
            .map_err(|_| HistoryError::MalformedOutput("rev-list".to_owned()))
    }

    /// 提交在固定根集合按查询排序、筛选后的历史里的下标（0 起），只看前 `limit` 个；不支持哈希条件。
    pub async fn position(
        &self,
        commit: &str,
        roots: &[String],
        query: &HistoryQuerySpec,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<Option<usize>, HistoryError> {
        if limit == 0
            || !is_valid_object_id(commit)
            || !roots.iter().all(|root| is_valid_object_id(root))
            || !query.effective_hash_prefixes().is_empty()
        {
            return Err(HistoryError::InvalidQuery);
        }

        if roots.is_empty() {
            return Ok(None);
        }

        let Some(resolved) = resolve_query(&self.runner, query, cancel.clone()).await? else {
            return Ok(None);
        };

        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.push("rev-list".to_owned());
        args.extend(owned_slice(resolved.order.arguments()));
        args.extend(resolved.filter_arguments());
        args.push(format!("--max-count={limit}"));
        args.push("--stdin".to_owned());
        args.push("--".to_owned());
        args.extend(resolved.effective_paths());

        let input = roots_input(roots);
        let output = self
            .runner
            .immutable_run(&args, Some(&input), cancel)
            .await?;

        Self::parse_rev_list_position(commit, &output)
    }

    /// 从 `rev-list` 每行一个哈希的输出里找出提交的下标；出现非哈希文本时报告格式错误。
    pub fn parse_rev_list_position(
        commit: &str,
        output: &[u8],
    ) -> Result<Option<usize>, HistoryError> {
        let text = String::from_utf8_lossy(output);
        let lines: Vec<&str> = text.split('\n').filter(|line| !line.is_empty()).collect();

        if !lines.iter().all(|line| is_valid_object_id(line)) {
            return Err(HistoryError::MalformedOutput("rev-list".to_owned()));
        }

        Ok(lines.iter().position(|&line| line == commit))
    }

    /// 提交是否能从固定根集合中的某一个沿父提交到达。
    pub async fn contains(
        &self,
        commit: &str,
        roots: &[String],
        cancel: CancelToken,
    ) -> Result<bool, HistoryError> {
        if !is_valid_object_id(commit) || !roots.iter().all(|root| is_valid_object_id(root)) {
            return Err(HistoryError::InvalidQuery);
        }

        if roots.is_empty() {
            return Ok(false);
        }

        // 排除全部根可达的提交后，若无任何输出则说明目标提交从根集合可达。
        let mut excluded = String::new();

        for root in roots {
            excluded.push('^');
            excluded.push_str(root);
            excluded.push('\n');
        }

        let args = vec![
            "rev-list".to_owned(),
            "--max-count=1".to_owned(),
            "--stdin".to_owned(),
            commit.to_owned(),
        ];

        let output = self
            .runner
            .immutable_run(&args, Some(excluded.as_bytes()), cancel)
            .await?;

        Ok(output.is_empty())
    }

    /// 查询仓库当前生效的 `grep` 正则写法。
    pub async fn pattern_type(
        &self,
        cancel: CancelToken,
    ) -> Result<HistoryPatternType, HistoryError> {
        resolve_pattern_type(&self.runner, cancel).await
    }

    /// 读取一页原始输出并生成截断后的零拷贝索引表，供 `page` 与 `page_raw` 共用。
    async fn fetch_page_indexed(
        &self,
        roots: &[String],
        query: &HistoryQuerySpec,
        offset: usize,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<(Vec<u8>, Vec<HistoryCommitIndex>, bool), HistoryError> {
        if !(1..=1000).contains(&limit) || !roots.iter().all(|root| is_valid_object_id(root)) {
            return Err(HistoryError::InvalidQuery);
        }

        if roots.is_empty() {
            return Ok((Vec::new(), Vec::new(), false));
        }

        let owned_resolved;

        let resolved = if query.has_pattern_conditions() {
            let Some(spec) = resolve_query(&self.runner, query, cancel.clone()).await? else {
                return Ok((Vec::new(), Vec::new(), false));
            };

            owned_resolved = spec;
            &owned_resolved
        } else {
            query
        };

        // 按哈希前缀搜索最多命中数个提交，不走通用分页。
        if !resolved.effective_hash_prefixes().is_empty() {
            let (raw_bytes, _) = self
                .fetch_hash_matches_raw(resolved, roots, &[], cancel)
                .await?;
            let indices = parse_history_commits_indexed(&raw_bytes)?;
            let (paged_bytes, paged_indices, _) =
                slice_paged_raw(raw_bytes, indices, offset, limit);
            return Ok((paged_bytes, paged_indices, false));
        }

        let (single_root, input) =
            if roots.len() == 1 && (roots[0].len() == 40 || roots[0].len() == 64) {
                (Some(roots[0].clone()), None)
            } else {
                (None, Some(roots_input(roots)))
            };

        // 一次预留完整参数槽位并直接写入，避免多段中间 Vec 分配与扩容拷贝。
        let mut args = Vec::with_capacity(24 + resolved.paths.len());
        extend_owned(&mut args, STORED_PATH_OPTIONS);
        extend_owned(&mut args, LOG_OPTIONS);
        args.extend([
            "log".to_owned(),
            "--no-color".to_owned(),
            "--no-decorate".to_owned(),
            "--no-patch".to_owned(),
            "-z".to_owned(),
            HISTORY_COMMIT_FORMAT.to_owned(),
        ]);
        extend_owned(&mut args, resolved.order.arguments());

        if resolved.first_parent_only
            || resolved.has_pattern_conditions()
            || resolved.since.is_some()
            || resolved.until.is_some()
        {
            args.extend(resolved.filter_arguments());
        }

        args.push(format!("--max-count={}", limit + 1));
        args.push(format!("--skip={offset}"));

        if let Some(root) = single_root {
            args.push(root);
        } else {
            args.push("--stdin".to_owned());
        }

        args.push("--".to_owned());

        if !resolved.paths.is_empty() {
            args.extend(resolved.effective_paths());
        }

        let output = self
            .runner
            .immutable_run(&args, input.as_deref(), cancel)
            .await?;

        let indices = parse_history_commits_indexed(&output)?;
        Ok(truncate_to_limit(output, indices, limit))
    }

    /// 按哈希前缀解析仓库唯一提交并保留从 `roots` 可达且不在 `excluding` 内的提交，再套用其余筛选条件。
    async fn fetch_hash_matches_raw(
        &self,
        query: &HistoryQuerySpec,
        roots: &[String],
        excluding: &[String],
        cancel: CancelToken,
    ) -> Result<(Vec<u8>, bool), HistoryError> {
        let mut candidates: Vec<String> = Vec::new();
        let rev_parse_options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 1],
            ..GitExecutionOptions::default()
        };

        for prefix in query.effective_hash_prefixes() {
            if !is_valid_object_id(&prefix) {
                continue;
            }

            let resolve_args = vec![
                "rev-parse".to_owned(),
                "--verify".to_owned(),
                "--quiet".to_owned(),
                format!("{prefix}^{{commit}}"),
            ];

            let resolved = self
                .runner
                .execute(
                    &resolve_args,
                    None,
                    &rev_parse_options,
                    None,
                    cancel.clone(),
                )
                .await?;

            let id = String::from_utf8_lossy(&resolved.stdout).trim().to_owned();

            if resolved.exit_code() != Some(0)
                || !is_valid_object_id(&id)
                || candidates.contains(&id)
                || !self.contains(&id, roots, cancel.clone()).await?
            {
                continue;
            }

            if !excluding.is_empty() && self.contains(&id, excluding, cancel.clone()).await? {
                continue;
            }

            candidates.push(id);
        }

        if candidates.is_empty() {
            return Ok((Vec::new(), false));
        }

        // 只列出命中提交本身；前缀解析受仓库对象增长影响，不进不可变缓存。
        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.extend(owned_slice(LOG_OPTIONS));
        args.extend([
            "log".to_owned(),
            "--no-color".to_owned(),
            "--no-decorate".to_owned(),
            "--no-patch".to_owned(),
            "-z".to_owned(),
            HISTORY_COMMIT_FORMAT.to_owned(),
            "--no-walk".to_owned(),
        ]);
        args.extend(
            query
                .filter_arguments()
                .into_iter()
                .filter(|arg| arg != "--first-parent"),
        );
        args.push("--stdin".to_owned());
        args.push("--".to_owned());
        args.extend(query.effective_paths());

        let input = roots_input(&candidates);
        let output = self.runner.run(&args, Some(&input), cancel).await?;
        Ok((output, true))
    }
}

/// 两个版本的比较：目标里有、基准里没有的提交与它们的作者，以及从基准到目标的文件改动。
#[derive(Debug, Clone)]
pub struct RevisionComparison {
    /// 共享的本机或服务器执行器。
    runner: GitRunner,

    /// 比较的基准提交完整哈希。
    base: String,

    /// 比较的目标提交完整哈希。
    target: String,
}

impl RevisionComparison {
    /// 创建两个提交哈希的比较服务。
    pub fn new(runner: GitRunner, base: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            runner,
            base: base.into(),
            target: target.into(),
        }
    }

    /// 返回关联的 Git 执行器引用。
    pub fn runner(&self) -> &GitRunner {
        &self.runner
    }

    /// 返回基准提交哈希。
    pub fn base(&self) -> &str {
        &self.base
    }

    /// 返回目标提交哈希。
    pub fn target(&self) -> &str {
        &self.target
    }

    /// 读取一页目标独有提交，按拓扑序从新到旧，支持按条件筛选。
    pub async fn commits(
        &self,
        offset: usize,
        limit: usize,
        query: &HistoryQuerySpec,
        cancel: CancelToken,
    ) -> Result<HistoryPage, HistoryError> {
        let (raw_bytes, indices, has_more) = self
            .fetch_commits_indexed(offset, limit, query, cancel)
            .await?;

        Ok(HistoryPage {
            commits: materialize_history_commits(&raw_bytes, &indices),
            has_more,
        })
    }

    /// 读取一页目标独有提交的原始字节与 80 字节小端序描述符表。
    pub async fn commits_raw(
        &self,
        offset: usize,
        limit: usize,
        query: &HistoryQuerySpec,
        cancel: CancelToken,
    ) -> Result<HistoryPageRaw, HistoryError> {
        let (raw_bytes, indices, has_more) = self
            .fetch_commits_indexed(offset, limit, query, cancel)
            .await?;

        Ok(HistoryPageRaw {
            raw_bytes,
            records: encode_history_records(&indices),
            has_more,
        })
    }

    /// 目标独有提交中的原始作者与提交人，不经 `.mailmap` 合并，按从新到旧第一次出现顺序排列。
    pub async fn search_contributors(
        &self,
        cancel: CancelToken,
    ) -> Result<RepositoryContributors, HistoryError> {
        if !self.is_valid() {
            return Err(HistoryError::InvalidQuery);
        }

        let mut args = owned_slice(LOG_OPTIONS);
        args.extend([
            "log".to_owned(),
            "--no-color".to_owned(),
            "--no-decorate".to_owned(),
            "--no-patch".to_owned(),
            "-z".to_owned(),
            "--format=tformat:%an%x00%ae%x00%cn%x00%ce".to_owned(),
            self.target.clone(),
            format!("^{}", self.base),
            "--".to_owned(),
        ]);

        let output = self.runner.immutable_run(&args, None, cancel).await?;
        Ok(parse_repository_contributors(&output)?)
    }

    /// 目标独有提交的作者，经仓库 `.mailmap` 合并，按提交数从多到少排列；不使用不可变缓存。
    pub async fn contributors(
        &self,
        cancel: CancelToken,
    ) -> Result<Vec<FileContributor>, HistoryError> {
        if !self.is_valid() {
            return Err(HistoryError::InvalidQuery);
        }

        // `shortlog` 缺少显式起点时会改读标准输入；结果受 `.mailmap` 影响，不能走 `immutable_run`。
        let mut args = owned_slice(LOG_OPTIONS);
        args.extend([
            "shortlog".to_owned(),
            "-n".to_owned(),
            "-s".to_owned(),
            "-e".to_owned(),
            self.target.clone(),
            format!("^{}", self.base),
            "--".to_owned(),
        ]);

        let output = self.runner.run(&args, None, cancel).await?;
        Ok(parse_file_contributors(&output)?)
    }

    /// 从基准到目标改动的文件清单。
    pub async fn changes(
        &self,
        cancel: CancelToken,
    ) -> Result<Vec<CommitFileChange>, HistoryError> {
        if !self.is_valid() {
            return Err(HistoryError::InvalidQuery);
        }

        let args = vec![
            "diff".to_owned(),
            "--no-color".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "--raw".to_owned(),
            "--numstat".to_owned(),
            "--no-abbrev".to_owned(),
            "-z".to_owned(),
            "-M".to_owned(),
            self.base.clone(),
            self.target.clone(),
            "--".to_owned(),
        ];

        let output = self.runner.immutable_run(&args, None, cancel).await?;
        parse_commit_file_changes(&output, false)
    }

    /// 单个文件从基准到目标的补丁，超过大 Diff 阈值且未放行时只返回字节数。
    pub async fn diff(
        &self,
        file: &CommitFileChange,
        options: &super::DiffOptions,
        warning_kilobytes: usize,
        show_large: bool,
        cancel: CancelToken,
    ) -> Result<CommitDiffRaw, HistoryError> {
        if !self.is_valid() {
            return Err(HistoryError::InvalidQuery);
        }

        let paths = collect_file_paths(file);

        let scope = if needs_file_change_scope(&paths) {
            self.changes(cancel.clone()).await?
        } else {
            Vec::new()
        };

        let changed_paths = flatten_changed_paths(scope);
        let pathspecs = file_pathspecs(&paths, &changed_paths);

        let mut args = owned_slice(FILE_PATH_OPTIONS);
        args.extend([
            "diff".to_owned(),
            "--no-color".to_owned(),
            "--word-diff=none".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "--full-index".to_owned(),
            "-M".to_owned(),
            "--src-prefix=a/".to_owned(),
            "--dst-prefix=b/".to_owned(),
        ]);
        args.extend(options.arguments());
        args.push(self.base.clone());
        args.push(self.target.clone());
        args.push("--".to_owned());
        args.extend(pathspecs);

        let patch = self.runner.immutable_run(&args, None, cancel).await?;
        build_commit_diff(patch, options, warning_kilobytes, show_large)
    }

    /// 两侧都必须是合法对象哈希，防止修订表达式或选项注入。
    fn is_valid(&self) -> bool {
        is_valid_object_id(&self.base) && is_valid_object_id(&self.target)
    }

    /// 读取目标独有提交的原始字节并生成截断后的索引表，供 `commits` 与 `commits_raw` 共用。
    async fn fetch_commits_indexed(
        &self,
        offset: usize,
        limit: usize,
        query: &HistoryQuerySpec,
        cancel: CancelToken,
    ) -> Result<(Vec<u8>, Vec<HistoryCommitIndex>, bool), HistoryError> {
        if !self.is_valid() || !(1..=1000).contains(&limit) {
            return Err(HistoryError::InvalidQuery);
        }

        let history = RepositoryHistory::new(self.runner.clone());

        let Some(resolved) = resolve_query(&self.runner, query, cancel.clone()).await? else {
            return Ok((Vec::new(), Vec::new(), false));
        };

        if !resolved.effective_hash_prefixes().is_empty() {
            let roots = [self.target.clone()];
            let excluding = [self.base.clone()];

            let (raw_bytes, _) = history
                .fetch_hash_matches_raw(&resolved, &roots, &excluding, cancel)
                .await?;

            let indices = parse_history_commits_indexed(&raw_bytes)?;
            return Ok(slice_paged_raw(raw_bytes, indices, offset, limit));
        }

        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.extend(owned_slice(LOG_OPTIONS));
        args.extend([
            "log".to_owned(),
            "--no-color".to_owned(),
            "--no-decorate".to_owned(),
            "--no-patch".to_owned(),
            "--topo-order".to_owned(),
            "-z".to_owned(),
            HISTORY_COMMIT_FORMAT.to_owned(),
        ]);
        args.extend(resolved.filter_arguments());
        args.extend([
            format!("--max-count={}", limit + 1),
            format!("--skip={offset}"),
            self.target.clone(),
            format!("^{}", self.base),
            "--".to_owned(),
        ]);
        args.extend(resolved.effective_paths());

        let output = self.runner.immutable_run(&args, None, cancel).await?;
        let indices = parse_history_commits_indexed(&output)?;
        Ok(truncate_to_limit(output, indices, limit))
    }
}

/// 将字符串切片转换为 `Vec<String>`。
fn owned_slice(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// 将静态字符串切片直接追加到已有参数列表，省去临时 `Vec` 分配。
fn extend_owned(target: &mut Vec<String>, items: &[&str]) {
    target.extend(items.iter().map(|item| (*item).to_owned()));
}

/// 提取单个变更文件的新旧路径列表。
fn collect_file_paths(file: &CommitFileChange) -> Vec<String> {
    let mut paths = vec![file.path.clone()];

    if let Some(original) = &file.original_path {
        paths.push(original.clone());
    }

    paths
}

/// 将变更集展开为全部新旧路径集合，供 `file_pathspecs` 构造分叉子树排除规则。
fn flatten_changed_paths(scope: Vec<CommitFileChange>) -> Vec<String> {
    scope
        .into_iter()
        .flat_map(|item| std::iter::once(item.path).chain(item.original_path))
        .collect()
}

/// 将多读一条的查询结果截断到 `limit` 条并精确裁剪 `raw_bytes` 尾部字节。
fn truncate_to_limit(
    mut raw_bytes: Vec<u8>,
    mut indices: Vec<HistoryCommitIndex>,
    limit: usize,
) -> (Vec<u8>, Vec<HistoryCommitIndex>, bool) {
    let has_more = indices.len() > limit;

    if has_more {
        indices.truncate(limit);
        let byte_end = indices.last().map_or(0, |index| index.record_end);
        raw_bytes.truncate(byte_end);
    }

    (raw_bytes, indices, has_more)
}

/// 对内存中全部命中的哈希搜索结果按 `offset` 与 `limit` 切片并重定位偏移量。
fn slice_paged_raw(
    raw_bytes: Vec<u8>,
    indices: Vec<HistoryCommitIndex>,
    offset: usize,
    limit: usize,
) -> (Vec<u8>, Vec<HistoryCommitIndex>, bool) {
    let total = indices.len();

    if offset >= total {
        return (Vec::new(), Vec::new(), false);
    }

    let end_idx = (offset + limit).min(total);
    let has_more = total > offset + limit;
    let start_byte = if offset == 0 {
        0
    } else {
        indices[offset - 1].record_end
    };
    let end_byte = indices[end_idx - 1].record_end;

    let sliced_bytes = raw_bytes[start_byte..end_byte].to_vec();
    let delta = start_byte as u32;

    let sliced_indices = indices[offset..end_idx]
        .iter()
        .map(|index| rebase_commit_index(index, delta, start_byte))
        .collect();

    (sliced_bytes, sliced_indices, has_more)
}

/// 将单条提交索引的偏移量减去窗口起点字节偏移。
fn rebase_commit_index(
    index: &HistoryCommitIndex,
    delta: u32,
    byte_delta: usize,
) -> HistoryCommitIndex {
    HistoryCommitIndex {
        id: (index.id.0 - delta, index.id.1),
        tree: (index.tree.0 - delta, index.tree.1),
        parents: (index.parents.0 - delta, index.parents.1),
        author: (index.author.0 - delta, index.author.1),
        author_email: (index.author_email.0 - delta, index.author_email.1),
        author_timestamp: index.author_timestamp,
        committer: (index.committer.0 - delta, index.committer.1),
        committer_email: (index.committer_email.0 - delta, index.committer_email.1),
        commit_timestamp: index.commit_timestamp,
        message: (index.message.0 - delta, index.message.1),
        record_end: index.record_end - byte_delta,
    }
}
