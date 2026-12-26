//! 跨平台 Git 单元测试基础设施：隔离全局配置与身份的临时 Git 仓库。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::process::platform::{null_device_path, resolve_executable};
use crate::process::{EnvOverride, ProcessEnvironment};

use super::command::{COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, global_git_options};
use super::{GitRunner, GitRuntime, LocalGitSettings};

pub use crate::files::strip_windows_verbatim_prefix;

/// 生成唯一临时测试目录的全局自增计数器。
static TEMP_REPO_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 空仓库 `.git` 模板中的单个目录或文件项。
struct TemplateEntry {
    /// 相对 `.git` 根目录的路径。
    rel_path: PathBuf,

    /// 文件字节内容；为 `None` 时表示子目录。
    contents: Option<Vec<u8>>,
}

/// 按对象格式（如 `"sha1"`、`"sha256"`）缓存空仓库 `.git` 模板内容。
static TEMPLATE_CACHE: OnceLock<Mutex<HashMap<String, Arc<Vec<TemplateEntry>>>>> = OnceLock::new();

/// 查找本机可用的 `git` 可执行文件绝对路径。
pub fn find_git_executable() -> String {
    let search_path = std::env::var("PATH").ok();
    let pathext = std::env::var("PATHEXT").ok();

    resolve_executable("git", search_path.as_deref(), pathext.as_deref())
        .map(|path| {
            strip_windows_verbatim_prefix(&path)
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| "git".to_owned())
}

/// 构造完全隔离宿主用户配置、系统配置与全局提交身份的本机测试环境变量。
pub fn build_isolated_git_environment(home_dir: &Path) -> ProcessEnvironment {
    let mut overrides = Vec::new();

    for key in [
        "PATH",
        "SYSTEMROOT",
        "COMSPEC",
        "TEMP",
        "TMP",
        "PATHEXT",
        "WINDIR",
    ] {
        if let Ok(value) = std::env::var(key) {
            overrides.push(EnvOverride {
                key: key.to_owned(),
                value: Some(value),
            });
        }
    }

    let home_str = home_dir.to_string_lossy().into_owned();
    let xdg_dir = home_dir.join("xdg");
    let _ = std::fs::create_dir_all(&xdg_dir);

    overrides.extend([
        EnvOverride {
            key: "GIT_CONFIG_NOSYSTEM".to_owned(),
            value: Some("1".to_owned()),
        },
        EnvOverride {
            key: "GIT_CONFIG_GLOBAL".to_owned(),
            value: Some(null_device_path().to_owned()),
        },
        EnvOverride {
            key: "HOME".to_owned(),
            value: Some(home_str.clone()),
        },
        EnvOverride {
            key: "XDG_CONFIG_HOME".to_owned(),
            value: Some(xdg_dir.to_string_lossy().into_owned()),
        },
        EnvOverride {
            key: "USERPROFILE".to_owned(),
            value: Some(home_str),
        },
        EnvOverride {
            key: "GIT_AUTHOR_NAME".to_owned(),
            value: Some("Spooky Tester".to_owned()),
        },
        EnvOverride {
            key: "GIT_AUTHOR_EMAIL".to_owned(),
            value: Some("tester@spooky.local".to_owned()),
        },
        EnvOverride {
            key: "GIT_AUTHOR_DATE".to_owned(),
            value: Some("1700000000 +0000".to_owned()),
        },
        EnvOverride {
            key: "GIT_COMMITTER_NAME".to_owned(),
            value: Some("Spooky Tester".to_owned()),
        },
        EnvOverride {
            key: "GIT_COMMITTER_EMAIL".to_owned(),
            value: Some("tester@spooky.local".to_owned()),
        },
        EnvOverride {
            key: "GIT_COMMITTER_DATE".to_owned(),
            value: Some("1700000000 +0000".to_owned()),
        },
    ]);

    ProcessEnvironment {
        inherit_current: false,
        overrides,
    }
}

/// 在临时目录下初始化好的隔离 Git 仓库，测试结束后自动清理目录。
pub struct TempGitRepo {
    /// 隔离测试根目录（包含 `home/` 与 `repo/`）。
    root: PathBuf,

    /// 实际仓库工作区目录路径。
    repo_path: PathBuf,

    /// 仓库工作区路径的字符串形式。
    repo_path_str: String,

    /// 解析到的本机 `git` 可执行文件路径。
    git_executable: String,

    /// 隔离的基础子进程环境变量。
    isolated_env: ProcessEnvironment,

    /// 关联的共享 Git 运行时实例。
    runtime: Arc<GitRuntime>,
}

impl TempGitRepo {
    /// 使用默认 `GitRuntime` 创建并初始化一个空的隔离 Git 仓库。
    pub fn new() -> Self {
        Self::with_runtime(Arc::new(GitRuntime::new()))
    }

    /// 使用默认 `GitRuntime` 与指定对象哈希格式（如 `sha1` 或 `sha256`）创建并初始化隔离 Git 仓库。
    pub fn initialize_with_object_format(object_format: &str) -> Self {
        Self::create(Arc::new(GitRuntime::new()), Some(object_format))
    }

    /// 使用指定的 `GitRuntime` 创建并初始化一个空的隔离 Git 仓库。
    pub fn with_runtime(git_runtime: Arc<GitRuntime>) -> Self {
        Self::create(git_runtime, None)
    }

    /// 按可选对象哈希格式构造临时目录并完成仓库初始化。
    fn create(git_runtime: Arc<GitRuntime>, object_format: Option<&str>) -> Self {
        let seq = TEMP_REPO_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw_root =
            std::env::temp_dir().join(format!("spooky-git-test-{}-{seq}", std::process::id()));

        std::fs::create_dir_all(&raw_root).expect("failed to create temp git root");
        let canonical_root = std::fs::canonicalize(&raw_root).unwrap_or(raw_root);
        let root = strip_windows_verbatim_prefix(&canonical_root);

        let home_dir = root.join("home");
        let repo_path = root.join("repo");
        std::fs::create_dir_all(&home_dir).expect("failed to create isolated home dir");
        std::fs::create_dir_all(&repo_path).expect("failed to create temp repo dir");

        let git_executable = find_git_executable();
        let isolated_env = build_isolated_git_environment(&home_dir);
        let repo_path_str = repo_path.to_string_lossy().into_owned();

        let repo = Self {
            root,
            repo_path,
            repo_path_str,
            git_executable,
            isolated_env,
            runtime: git_runtime,
        };

        repo.initialize(object_format);
        repo
    }

    /// 返回针对本临时仓库、注入隔离环境与 `git` 路径的 `GitRunner`。
    pub fn runner(&self) -> GitRunner {
        self.runner_at(&self.repo_path)
    }

    /// 复用临时仓库的隔离环境与运行时，在指定工作区运行 Git。
    pub fn runner_at(&self, path: &Path) -> GitRunner {
        GitRunner::new_local(path.to_string_lossy(), Arc::clone(&self.runtime))
            .with_base_environment(self.isolated_env.clone())
            .with_fixed_settings(LocalGitSettings {
                git_executable: self.git_executable.clone(),
                ..LocalGitSettings::default()
            })
    }

    /// 返回关联的 `GitRuntime` 引用。
    pub fn runtime(&self) -> &Arc<GitRuntime> {
        &self.runtime
    }

    /// 返回仓库工作区路径引用。
    pub fn path(&self) -> &Path {
        &self.repo_path
    }

    /// 返回仓库工作区路径字符串。
    pub fn path_str(&self) -> &str {
        &self.repo_path_str
    }

    /// 返回解析到的本机 `git` 可执行文件路径。
    pub fn git_executable(&self) -> &str {
        &self.git_executable
    }

    /// 在工作区内写入相对路径文件（自动创建缺少的父目录）。
    pub fn write_file(&self, rel: &str, bytes: &[u8]) {
        let target = self.repo_path.join(rel);

        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("failed to create parent directory");
        }

        std::fs::write(&target, bytes).expect("failed to write repo test file");
    }

    /// 暂存当前工作区全部改动并创建一条提交。
    pub fn commit_all(&self, message: &str) {
        self.run_sync_at(&self.repo_path, &["add", "-A"]);
        self.run_sync_at(&self.repo_path, &["commit", "-q", "-m", message]);
    }

    /// 在指定目录中同步执行隔离环境 Git 命令，可在同步与异步测试上下文中安全调用。
    fn run_sync_at(&self, workdir: &Path, arguments: &[&str]) {
        let mut command = Command::new(&self.git_executable);
        command.arg("-C").arg(workdir);
        command.args(global_git_options());
        command.args(arguments);
        command.env_clear();

        for entry in &self.isolated_env.overrides {
            match &entry.value {
                Some(value) => {
                    command.env(&entry.key, value);
                }

                None => {
                    command.env_remove(&entry.key);
                }
            }
        }

        for key in COMMON_REMOVED_GIT_ENV_VARS {
            command.env_remove(key);
        }

        for (key, value) in FIXED_GIT_ENV_VARS {
            command.env(key, value);
        }

        let output = command
            .output()
            .expect("failed to execute isolated git command");

        assert!(
            output.status.success(),
            "isolated git command {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// 按对象格式读取或构建缓存模板，将 `.git` 目录与隔离配置写出到当前仓库。
    fn initialize(&self, object_format: Option<&str>) {
        let entries = self.template_entries(object_format);
        let git_dir = self.repo_path.join(".git");
        std::fs::create_dir_all(&git_dir).expect("failed to create .git directory");

        for entry in entries.iter() {
            let target = git_dir.join(&entry.rel_path);

            if let Some(contents) = &entry.contents {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).expect("failed to create .git parent dir");
                }

                std::fs::write(&target, contents).expect("failed to write .git template file");
            } else {
                std::fs::create_dir_all(&target).expect("failed to create .git template dir");
            }
        }
    }

    /// 读取或按需构建指定对象格式（默认 `"sha1"`）的空仓库 `.git` 模板。
    fn template_entries(&self, object_format: Option<&str>) -> Arc<Vec<TemplateEntry>> {
        let key = object_format.unwrap_or("sha1");
        let cache = TEMPLATE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = cache.lock().expect("template cache mutex poisoned");

        if let Some(entries) = guard.get(key) {
            return Arc::clone(entries);
        }

        let entries = Arc::new(self.build_template(object_format));
        guard.insert(key.to_owned(), Arc::clone(&entries));
        entries
    }

    /// 在临时目录初始化空仓库并直接写入本地测试配置，收集 `.git` 条目后清理临时目录。
    fn build_template(&self, object_format: Option<&str>) -> Vec<TemplateEntry> {
        let seq = TEMP_REPO_COUNTER.fetch_add(1, Ordering::Relaxed);
        let template_root =
            std::env::temp_dir().join(format!("spooky-git-template-{}-{seq}", std::process::id()));

        // 通过守卫确保模板临时目录在构建结束或提前异常时都被移除。
        struct TemplateDirGuard(PathBuf);

        impl Drop for TemplateDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        std::fs::create_dir_all(&template_root).expect("failed to create template root dir");
        let _guard = TemplateDirGuard(template_root.clone());

        if let Some(format) = object_format {
            let format_arg = format!("--object-format={format}");
            self.run_sync_at(
                &template_root,
                &[
                    "-c",
                    "init.templateDir=",
                    "init",
                    "-q",
                    "-b",
                    "main",
                    &format_arg,
                ],
            );
        } else {
            self.run_sync_at(
                &template_root,
                &["-c", "init.templateDir=", "init", "-q", "-b", "main"],
            );
        }

        let git_dir = template_root.join(".git");
        let config_path = git_dir.join("config");
        let mut config_bytes =
            std::fs::read(&config_path).expect("failed to read template .git/config");

        if !config_bytes.is_empty() && !config_bytes.ends_with(b"\n") {
            config_bytes.push(b'\n');
        }

        #[cfg(windows)]
        let core_extra = "\tlongpaths = true\n";

        #[cfg(not(windows))]
        let core_extra = "";

        let appended = format!(
            "[user]\n\tname = Spooky Tester\n\temail = tester@spooky.local\n\
             [core]\n\tautocrlf = false\n\teol = lf\n{core_extra}\
             [commit]\n\tgpgsign = false\n\
             [tag]\n\tgpgsign = false\n"
        );

        config_bytes.extend_from_slice(appended.as_bytes());
        std::fs::write(&config_path, config_bytes).expect("failed to write template .git/config");

        // 保持 `.git/info` 目录存在，以便测试直接写入 `info/exclude` 而无需先建目录。
        std::fs::create_dir_all(git_dir.join("info")).expect("failed to create template .git/info");

        let mut entries = Vec::new();
        collect_template_entries(&git_dir, &git_dir, &mut entries);
        entries
    }
}

/// 递归收集模板 `.git` 目录下的子目录与文件字节内容（按名称排序以保证目录先于文件）。
fn collect_template_entries(root: &Path, current: &Path, out: &mut Vec<TemplateEntry>) {
    let mut children: Vec<_> = std::fs::read_dir(current)
        .expect("failed to read template .git directory")
        .map(|entry| entry.expect("failed to read template entry"))
        .collect();

    children.sort_by_key(|entry| entry.file_name());

    for entry in children {
        let path = entry.path();
        let rel_path = path
            .strip_prefix(root)
            .expect("template entry must be inside .git root")
            .to_path_buf();
        let file_type = entry
            .file_type()
            .expect("failed to read template entry file type");

        if file_type.is_dir() {
            out.push(TemplateEntry {
                rel_path,
                contents: None,
            });
            collect_template_entries(root, &path, out);
        } else if file_type.is_file() {
            let contents = std::fs::read(&path).expect("failed to read template file bytes");
            out.push(TemplateEntry {
                rel_path,
                contents: Some(contents),
            });
        }
    }
}

impl Drop for TempGitRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
