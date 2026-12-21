//! 版本归档、整树导出、条目导出与 Git 补丁生成服务。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::configuration::{
    ConfigurationError, parse_config_boolean, parse_config_records_matching,
};
use crate::file_views::STORED_PATH_OPTIONS;
use crate::git::{GitExecutionOptions, GitRunner, LOG_OPTIONS, is_valid_object_id};
use crate::runtime::CancelToken;

use super::replace::{TempSiblingDir, move_or_replace, with_same_volume_replacement};
use super::tar_extract::extract_tar_safely;
use super::{ArchiveFormat, ExportError, ExportFailureItem, PatchPlan, PatchPlanItem};

/// `format-patch` 写进目录时封面信的固定文件名。
pub const COVER_LETTER_NAME: &str = "0000-cover-letter.patch";

/// 单个提交的解析摘要：是否为合并提交与整理后的 ASCII 标题。
struct PatchDetail {
    /// 由 `%f` 生成的 ASCII 补丁标题片段。
    subject: String,

    /// 提交是否拥有多于一个父提交。
    is_merge: bool,
}

/// 筛选出目标目录 `folder` 中已存在的条目（悬空符号链接也算），保持传入顺序。
pub fn existing_items(paths: &[String], folder: &Path) -> Vec<String> {
    paths
        .iter()
        .filter(|path| {
            join_repo_relative_path(folder, path)
                .and_then(|target| fs::symlink_metadata(target).ok())
                .is_some()
        })
        .cloned()
        .collect()
}

/// 构造与 `git format-patch` 一致的补丁文件名：“四位序号-标题” 最多取 57 个字符，再拼接 `.patch`。
pub fn patch_name(number: u32, subject: &str) -> String {
    let prefix: String = format!("{number:04}-{subject}").chars().take(57).collect();
    format!("{prefix}.patch")
}

/// 面向本机目标路径的版本导出、归档与补丁生成服务。
#[derive(Debug, Clone)]
pub struct RevisionExport {
    /// 共享的本机或远端 Git 执行器。
    runner: GitRunner,
}

impl RevisionExport {
    /// 创建版本导出服务实例，不立即访问仓库。
    pub fn new(runner: GitRunner) -> Self {
        Self { runner }
    }

    /// 返回内部持有的 Git 执行器引用。
    pub fn runner(&self) -> &GitRunner {
        &self.runner
    }

    /// 把一个版本（或其中的部分路径）打成 `zip` 或 `tar` 归档，原子替换 `destination`。
    pub async fn archive(
        &self,
        revision: &str,
        paths: &[String],
        format: ArchiveFormat,
        destination: &Path,
        cancel: CancelToken,
    ) -> Result<(), ExportError> {
        if !is_valid_object_id(revision) {
            return Err(ExportError::InvalidQuery);
        }

        let args = archive_arguments(revision, paths, format);

        with_same_volume_replacement(destination, &cancel, |temporary| {
            let runner = &self.runner;
            let args_ref = &args;
            let stream_cancel = cancel.clone();

            async move {
                runner
                    .stream_to_file(args_ref, &temporary, stream_cancel)
                    .await
                    .map_err(ExportError::from)
            }
        })
        .await
    }

    /// 把指定版本的整棵树导出为本机目录；先流式写入同卷 `.tar` 再安全解包并原子替换 `destination`。
    pub async fn export_tree(
        &self,
        revision: &str,
        destination: &Path,
        cancel: CancelToken,
    ) -> Result<(), ExportError> {
        if !is_valid_object_id(revision) {
            return Err(ExportError::InvalidQuery);
        }

        let args = archive_arguments(revision, &[], ArchiveFormat::Tar);

        with_same_volume_replacement(destination, &cancel, |folder| {
            let runner = &self.runner;
            let args_ref = &args;
            let step_cancel = cancel.clone();

            async move {
                let tarball = folder.with_extension("tar");

                runner
                    .stream_to_file(args_ref, &tarball, step_cancel.clone())
                    .await?;

                if step_cancel.is_cancelled() {
                    let _ = fs::remove_file(&tarball);
                    return Err(ExportError::Cancelled);
                }

                fs::create_dir(&folder).map_err(|err| ExportError::Io(err.to_string()))?;
                let extract_result = extract_tar_safely(&tarball, &folder, &step_cancel);
                let _ = fs::remove_file(&tarball);
                extract_result
            }
        })
        .await
    }

    /// 把指定版本里的若干条目导出进已存在的 `folder` 目录，替换同名条目并保留其它内容。
    ///
    /// 单个条目移动或替换失败时会继续处理其余条目，最终通过 `ExportError::PartialExport` 统一报告。
    pub async fn export_items(
        &self,
        revision: &str,
        paths: &[String],
        folder: &Path,
        cancel: CancelToken,
    ) -> Result<(), ExportError> {
        if !is_valid_object_id(revision) || paths.is_empty() {
            return Err(ExportError::InvalidQuery);
        }

        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        let staging = create_items_staging_dir(folder)?;

        let tarball = staging.path().join("items.tar");
        let unpacked = staging.path().join("items");
        let args = archive_arguments(revision, paths, ArchiveFormat::Tar);

        self.runner
            .stream_to_file(&args, &tarball, cancel.clone())
            .await?;

        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        fs::create_dir(&unpacked).map_err(|err| ExportError::Io(err.to_string()))?;
        extract_tar_safely(&tarball, &unpacked, &cancel)?;

        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        // 若父目录已被选中，子项随父目录整体导出，不再单独移动；同时去重保持顺序。
        let mut seen = HashSet::new();

        let roots: Vec<&String> = paths
            .iter()
            .filter(|path| {
                !paths.iter().any(|parent| {
                    path.as_bytes() != parent.as_bytes() && is_descendant(path, parent)
                })
            })
            .filter(|path| seen.insert(path.as_bytes()))
            .collect();

        let mut failures: Vec<ExportFailureItem> = Vec::new();

        for path in roots {
            let Some(source) = join_repo_relative_path(&unpacked, path) else {
                failures.push(ExportFailureItem {
                    path: path.clone(),
                    reason: "invalid relative path".to_owned(),
                });

                continue;
            };

            let Some(destination) = join_repo_relative_path(folder, path) else {
                failures.push(ExportFailureItem {
                    path: path.clone(),
                    reason: "invalid destination path".to_owned(),
                });

                continue;
            };

            if let Err(err) = move_or_replace(&source, &destination) {
                failures.push(ExportFailureItem {
                    path: path.clone(),
                    reason: err.to_string(),
                });
            }
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(ExportError::PartialExport(failures))
        }
    }

    /// 预处理一批提交的补丁计划：过滤合并提交但保留 1-based 序号，按需读取 `format.coverLetter`。
    pub async fn prepare_patch_plan(
        &self,
        commits: &[String],
        check_cover_letter: bool,
        cancel: CancelToken,
    ) -> Result<PatchPlan, ExportError> {
        if commits.is_empty() || !commits.iter().all(|commit| is_valid_object_id(commit)) {
            return Err(ExportError::InvalidQuery);
        }

        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        let details = self.patch_details(commits, &cancel).await?;

        let cover_letter = if check_cover_letter {
            self.writes_cover_letter(&cancel).await?
        } else {
            false
        };

        let mut items = Vec::with_capacity(commits.len());

        // `format-patch` 对合并提交会跳过并向更早提交回退，因此先在计划中排除合并提交。
        for (index, commit) in commits.iter().enumerate() {
            let Some(detail) = details.get(commit) else {
                continue;
            };

            if detail.is_merge {
                continue;
            }

            let number = u32::try_from(index + 1).map_err(|_| ExportError::InvalidQuery)?;

            items.push(PatchPlanItem {
                commit: commit.clone(),
                number,
                file_name: patch_name(number, &detail.subject),
            });
        }

        Ok(PatchPlan {
            cover_letter,
            items,
        })
    }

    /// 将单个计划项导出为补丁文件到 `directory`，开启封面信时同步拆分并替换 `0000-cover-letter.patch`。
    ///
    /// 返回实际写入的封面信路径（若本次写入了封面信），否则返回 `None`。
    pub async fn save_single_patch_to_directory(
        &self,
        item: &PatchPlanItem,
        omits_prefixes: bool,
        directory: &Path,
        write_cover_letter: bool,
        cancel: CancelToken,
    ) -> Result<Option<PathBuf>, ExportError> {
        if !is_valid_object_id(&item.commit) || !is_safe_single_file_name(&item.file_name) {
            return Err(ExportError::InvalidQuery);
        }

        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        let mut args = vec![
            "format-patch".to_owned(),
            "--stdout".to_owned(),
            format!("--start-number={}", item.number),
            "-1".to_owned(),
        ];

        if omits_prefixes {
            args.push("--no-prefix".to_owned());
        }

        args.push(item.commit.clone());

        let destination = directory.join(&item.file_name);
        let cover_letter_path = directory.join(COVER_LETTER_NAME);
        let mut written_cover: Option<PathBuf> = None;

        with_same_volume_replacement(&destination, &cancel, |temporary| {
            let runner = &self.runner;
            let args_ref = &args;
            let step_cancel = cancel.clone();
            let commit_ref = &item.commit;
            let cover_ref = &cover_letter_path;
            let written_ref = &mut written_cover;

            async move {
                if !write_cover_letter {
                    return runner
                        .stream_to_file(args_ref, &temporary, step_cancel)
                        .await
                        .map_err(ExportError::from);
                }

                // 开启封面信时标准输出包含封面信与补丁两封邮件，先落盘至同目录临时 `.mbox` 再拆分。
                let mail = temporary.with_extension("mbox");

                runner
                    .stream_to_file(args_ref, &mail, step_cancel.clone())
                    .await?;

                let result =
                    split_cover_letter(&mail, commit_ref, cover_ref, &temporary, &step_cancel)
                        .await?;

                let _ = fs::remove_file(&mail);
                *written_ref = result;
                Ok(())
            }
        })
        .await?;

        Ok(written_cover)
    }

    /// 让仓库所在机器的 Git 直接把单个计划项写进仓库根目录，返回 Git 输出的补丁文件路径列表。
    pub async fn save_single_patch_to_repository_root(
        &self,
        item: &PatchPlanItem,
        omits_prefixes: bool,
        cancel: CancelToken,
    ) -> Result<Vec<String>, ExportError> {
        if !is_valid_object_id(&item.commit) {
            return Err(ExportError::InvalidQuery);
        }

        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        // 写死 `.patch` 后缀，防止仓库 `format.suffix` 改变导出文件名。
        let mut args = vec![
            "format-patch".to_owned(),
            "-o".to_owned(),
            self.runner.location().path().to_owned(),
            format!("--start-number={}", item.number),
            "--suffix=.patch".to_owned(),
            "-1".to_owned(),
        ];

        if omits_prefixes {
            args.push("--no-prefix".to_owned());
        }

        args.push(item.commit.clone());

        let output = self.runner.run(&args, None, cancel).await?;
        let decoded = String::from_utf8_lossy(&output);

        let paths = decoded
            .split('\n')
            .map(|line| line.trim_end_matches('\r'))
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();

        Ok(paths)
    }

    /// 批量将提交列表导出为补丁文件到本机 `directory`；封面信只保留一条并排在返回列表最前。
    pub async fn save_patches(
        &self,
        commits: &[String],
        omits_prefixes: bool,
        directory: &Path,
        cancel: CancelToken,
    ) -> Result<Vec<PathBuf>, ExportError> {
        let plan = self
            .prepare_patch_plan(commits, true, cancel.clone())
            .await?;
        let mut saved: Vec<PathBuf> = Vec::new();

        for item in &plan.items {
            if cancel.is_cancelled() {
                return Err(ExportError::Cancelled);
            }

            let patch_path = directory.join(&item.file_name);

            let written_cover = self
                .save_single_patch_to_directory(
                    item,
                    omits_prefixes,
                    directory,
                    plan.cover_letter,
                    cancel.clone(),
                )
                .await?;

            // 每个提交都会重写同一封封面信，返回列表里仅保留一条并置于最前。
            if let Some(cover_path) = written_cover
                && !saved.contains(&cover_path)
            {
                saved.insert(0, cover_path);
            }

            saved.push(patch_path);
        }

        Ok(saved)
    }

    /// 批量由仓库所在机器的 Git 将补丁直接写入仓库根目录；封面信只保留第一次路径并排在最前。
    pub async fn save_patches_to_repository_root(
        &self,
        commits: &[String],
        omits_prefixes: bool,
        cancel: CancelToken,
    ) -> Result<Vec<String>, ExportError> {
        let plan = self
            .prepare_patch_plan(commits, false, cancel.clone())
            .await?;

        let mut saved: Vec<String> = Vec::new();

        for item in &plan.items {
            if cancel.is_cancelled() {
                return Err(ExportError::Cancelled);
            }

            let paths = self
                .save_single_patch_to_repository_root(item, omits_prefixes, cancel.clone())
                .await?;

            for path in paths {
                if !saved.contains(&path) {
                    saved.push(path);
                }
            }
        }

        Ok(saved)
    }

    /// 批量查询各提交的父提交与 `%f` 整理标题；父提交列表受 `.git/shallow` 浅克隆边界影响，直接执行读取。
    async fn patch_details(
        &self,
        commits: &[String],
        cancel: &CancelToken,
    ) -> Result<HashMap<String, PatchDetail>, ExportError> {
        let mut args: Vec<String> = LOG_OPTIONS.iter().map(|opt| (*opt).to_owned()).collect();

        args.extend([
            "log".to_owned(),
            "--no-walk=unsorted".to_owned(),
            "--no-color".to_owned(),
            "--no-patch".to_owned(),
            "-z".to_owned(),
            "--format=tformat:%H%x00%P%x00%f".to_owned(),
            "--stdin".to_owned(),
            "--".to_owned(),
        ]);

        let input = format!("{}\n", commits.join("\n"));

        let output = self
            .runner
            .run(&args, Some(input.as_bytes()), cancel.clone())
            .await?;

        if output.is_empty() {
            return Ok(HashMap::new());
        }

        if output.last() != Some(&0) {
            return Err(ExportError::MalformedOutput("log".to_owned()));
        }

        let fields: Vec<String> = output[..output.len() - 1]
            .split(|&byte| byte == 0)
            .map(|slice| String::from_utf8_lossy(slice).into_owned())
            .collect();

        if !fields.len().is_multiple_of(3) {
            return Err(ExportError::MalformedOutput("log".to_owned()));
        }

        let mut details = HashMap::with_capacity(fields.len() / 3);

        for [commit, parents, subject] in fields.as_chunks::<3>().0 {
            let is_merge = parents
                .split(' ')
                .filter(|parent| !parent.is_empty())
                .count()
                > 1;

            details.insert(
                commit.clone(),
                PatchDetail {
                    subject: subject.clone(),
                    is_merge,
                },
            );
        }

        Ok(details)
    }

    /// 检查仓库生效配置 `format.coverLetter` 是否启用布尔封面信（`auto` 视作假）。
    async fn writes_cover_letter(&self, cancel: &CancelToken) -> Result<bool, ExportError> {
        let args = [
            "config".to_owned(),
            "-z".to_owned(),
            "--get-regexp".to_owned(),
            "^format\\.coverletter$".to_owned(),
        ];

        let options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 1],
            ..GitExecutionOptions::default()
        };

        let result = self
            .runner
            .execute(&args, None, &options, None, cancel.clone())
            .await?;

        let values = parse_config_records_matching(
            &result.stdout,
            |key| key == "format.coverletter",
            "format config",
        )
        .map_err(|err| match err {
            ConfigurationError::MalformedOutput { context } => {
                ExportError::MalformedOutput(context)
            }

            ConfigurationError::Execution(exec_err) => ExportError::from(exec_err),

            ConfigurationError::File(file_err) => ExportError::Io(file_err.to_string()),
        })?;

        Ok(values
            .get("format.coverletter")
            .is_some_and(|value| parse_config_boolean(value.as_deref())))
    }
}

/// 构造 `git archive` 参数：按字面匹配路径并保留原始 Unicode 字节，读取工作区 `.gitattributes`。
fn archive_arguments(revision: &str, paths: &[String], format: ArchiveFormat) -> Vec<String> {
    let mut args: Vec<String> = STORED_PATH_OPTIONS
        .iter()
        .map(|opt| (*opt).to_owned())
        .collect();

    args.extend([
        "archive".to_owned(),
        "--worktree-attributes".to_owned(),
        format!("--format={}", format.as_git_format()),
        revision.to_owned(),
    ]);

    if !paths.is_empty() {
        args.push("--".to_owned());
        args.extend(paths.iter().cloned());
    }

    args
}

/// 在第二封邮件的 `From <commit> Mon Sep 17 00:00:00 2001` 边界拆开封面信与补丁主体。
async fn split_cover_letter(
    mail: &Path,
    commit: &str,
    cover_letter: &Path,
    patch: &Path,
    cancel: &CancelToken,
) -> Result<Option<PathBuf>, ExportError> {
    let content = fs::read(mail).map_err(|err| ExportError::Io(err.to_string()))?;
    let boundary = format!("\nFrom {commit} Mon Sep 17 00:00:00 2001\n");

    let Some(separator_pos) = memchr::memmem::find(&content, boundary.as_bytes()) else {
        fs::rename(mail, patch).map_err(|err| ExportError::Io(err.to_string()))?;
        return Ok(None);
    };

    // 分界行之前的换行属于封面信末尾。
    let start = separator_pos + 1;
    let cover_bytes = &content[..start];
    let patch_bytes = &content[start..];

    with_same_volume_replacement(cover_letter, cancel, |temporary| async move {
        fs::write(&temporary, cover_bytes).map_err(|err| ExportError::Io(err.to_string()))
    })
    .await?;

    fs::write(patch, patch_bytes).map_err(|err| ExportError::Io(err.to_string()))?;
    Ok(Some(cover_letter.to_path_buf()))
}

/// 判断 `path` 是否在目录斜杠边界内属于 `parent` 的子项。
fn is_descendant(path: &str, parent: &str) -> bool {
    let path_bytes = path.as_bytes();
    let parent_bytes = parent.as_bytes();

    path_bytes.starts_with(parent_bytes) && path_bytes.get(parent_bytes.len()) == Some(&b'/')
}

/// 按 `/` 分段安全拼接仓库相对路径，拒绝空串、NUL、前导路径分隔符、`..`、空段或系统前缀。
fn join_repo_relative_path(base: &Path, relative: &str) -> Option<PathBuf> {
    // 仅 Windows 将前导 `\` 视作路径分隔符；Unix 下允许以 `\` 开头的普通文件名。
    let has_leading_separator =
        relative.starts_with('/') || (cfg!(windows) && relative.starts_with('\\'));

    if relative.is_empty() || relative.contains('\0') || has_leading_separator {
        return None;
    }

    let mut target = base.to_path_buf();

    for segment in relative.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return None;
        }

        let segment_path = Path::new(segment);
        let mut components = segment_path.components();

        match (components.next(), components.next()) {
            (Some(Component::Normal(_)), None) => target.push(segment),
            _ => return None,
        }
    }

    Some(target)
}

/// 校验单个输出补丁文件名不包含路径分隔符、相对跳转段或 NUL 字符。
fn is_safe_single_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// 为条目导出在目标目录或其同卷父目录下创建暂存工作目录。
fn create_items_staging_dir(folder: &Path) -> Result<TempSiblingDir, ExportError> {
    match TempSiblingDir::create_in(folder) {
        Ok(dir) => Ok(dir),

        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            // 目标目录自身只读时回退至同卷父目录暂存，确保逐项移入时能准确收集 `PartialExport`。
            let Some(parent) = folder.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
                return Err(ExportError::Io(err.to_string()));
            };

            TempSiblingDir::create_in(parent)
                .map_err(|parent_err| ExportError::Io(parent_err.to_string()))
        }

        Err(err) => Err(ExportError::Io(err.to_string())),
    }
}
