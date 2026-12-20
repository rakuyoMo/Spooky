//! 跨平台交互式变基回调子命令：核对并改写 todo 序列，以及按规格覆写提交信息。

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use serde::Deserialize;

/// 规格 JSON 文件允许读取的最大字节数（64 MiB）。
const MAX_SPEC_BYTES: usize = 64 * 1024 * 1024;

/// 交互式变基序列与信息编辑器的共享 JSON 规格。
#[derive(Debug, Deserialize)]
struct RewriteEditorSpec {
    /// 期望出现在 Git todo 中的提交哈希序列。
    expected: Vec<String>,

    /// 核对通过后用来替换 todo 的指令行；为空时保留 Git 原文件（Autosquash）。
    instructions: Vec<String>,

    /// 是否要求 todo 中的提交与 `expected` 保持严格一致的顺序。
    ordered: bool,

    /// 序列不一致时写入标准错误的固定中止标记。
    marker: String,

    /// 改写提交信息时写入的目标正文；为 `None` 时保留原文件不动。
    message: Option<String>,
}

/// 执行 `rewrite-sequence <spec_path> <todo_path>` 子命令，返回进程退出码。
pub(crate) fn run_rewrite_sequence(args: &[OsString]) -> i32 {
    let Some(spec_arg) = args.first().filter(|arg| !arg.is_empty()) else {
        eprintln!("rewrite-sequence arguments unavailable");
        return 1;
    };

    let Some(todo_arg) = args.get(1).filter(|arg| !arg.is_empty()) else {
        eprintln!("rewrite-sequence arguments unavailable");
        return 1;
    };

    let spec = match read_spec(Path::new(spec_arg)) {
        Ok(spec) => spec,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let todo_path = Path::new(todo_arg);

    let raw_todo = match fs::read(todo_path) {
        Ok(bytes) => bytes,

        Err(_) => {
            eprintln!("rewrite-sequence input unavailable");
            return 1;
        }
    };

    let todo_text = String::from_utf8_lossy(&raw_todo);

    if !verify_todo_sequence(&todo_text, &spec.expected, spec.ordered) {
        eprintln!("{}", spec.marker);
        return 1;
    }

    // Autosquash 场景下由 Git 自行重排指令，规格中的 `instructions` 为空时不改动原文件。
    if spec.instructions.is_empty() {
        return 0;
    }

    let mut content = spec.instructions.join("\n");
    content.push('\n');

    if fs::write(todo_path, content.as_bytes()).is_err() {
        eprintln!("rewrite-sequence output unavailable");
        return 1;
    }

    0
}

/// 执行 `rewrite-message <spec_path> <message_path>` 子命令，返回进程退出码。
pub(crate) fn run_rewrite_message(args: &[OsString]) -> i32 {
    let Some(spec_arg) = args.first().filter(|arg| !arg.is_empty()) else {
        eprintln!("rewrite-message arguments unavailable");
        return 1;
    };

    let Some(message_arg) = args.get(1).filter(|arg| !arg.is_empty()) else {
        eprintln!("rewrite-message arguments unavailable");
        return 1;
    };

    let spec = match read_spec(Path::new(spec_arg)) {
        Ok(spec) => spec,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let Some(message) = spec.message else {
        return 0;
    };

    if fs::write(Path::new(message_arg), message.as_bytes()).is_err() {
        eprintln!("rewrite-message output unavailable");
        return 1;
    }

    0
}

/// 读取并解析带大小上限保护的 `RewriteEditorSpec` JSON 文件。
fn read_spec(path: &Path) -> Result<RewriteEditorSpec, &'static str> {
    let file = File::open(path).map_err(|_| "rewrite spec unavailable")?;
    let mut raw = Vec::new();

    file.take((MAX_SPEC_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|_| "rewrite spec unavailable")?;

    if raw.len() > MAX_SPEC_BYTES {
        return Err("rewrite spec too large");
    }

    serde_json::from_slice(&raw).map_err(|_| "invalid rewrite spec")
}

/// 核对 Git 生成的 todo 提交序列是否与预期一致；跳过空行与 `#` 注释行并兼容 CRLF。
fn verify_todo_sequence(todo_text: &str, expected: &[String], ordered: bool) -> bool {
    let mut used = vec![false; expected.len()];
    let mut count = 0usize;
    let mut failed = false;

    for raw_line in todo_text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_start();

        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // `fixup -C <sha>` 与 `fixup -c <sha>` 在第 2 字段带选项，提交哈希位于第 3 字段。
        let mut fields = trimmed.split_whitespace();
        let _command = fields.next();
        let second = fields.next().unwrap_or("");

        let hash = if second.starts_with('-') {
            fields.next().unwrap_or("")
        } else {
            second
        };

        let row_index = count;
        count += 1;

        let mut matched = false;

        for k in 0..expected.len() {
            if !used[k]
                && (!ordered || k == row_index)
                && hash.len() >= 4
                && expected[k].starts_with(hash)
            {
                used[k] = true;
                matched = true;
                break;
            }
        }

        if !matched {
            failed = true;
        }
    }

    !failed && count == expected.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "spooky-callback-rewrite-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn os_args(items: &[&Path]) -> Vec<OsString> {
        items
            .iter()
            .map(|path| path.as_os_str().to_owned())
            .collect()
    }

    #[test]
    fn sequence_verification_handles_ordered_unordered_flags_and_crlf() {
        let a = "0123456789abcdef0123456789abcdef01234567".to_owned();
        let b = "fedcba9876543210fedcba9876543210fedcba98".to_owned();
        let expected = vec![a.clone(), b.clone()];

        let todo = "  # comment\r\n\r\npick 0123456 First\r\nfixup -C fedcba9 Second\r\n";
        assert!(verify_todo_sequence(todo, &expected, true));

        let reordered = "pick fedcba9 Second\npick 0123456 First\n";
        assert!(!verify_todo_sequence(reordered, &expected, true));
        assert!(verify_todo_sequence(reordered, &expected, false));

        // 少于 4 位十六进制前缀或重复命中同一期望条目时必须拒绝。
        assert!(!verify_todo_sequence(
            "pick 012 First\npick fedcba9 Second\n",
            &expected,
            true
        ));
        assert!(!verify_todo_sequence(
            "pick 0123456 First\npick 0123456 Dup\n",
            &expected,
            false
        ));
        assert!(!verify_todo_sequence(
            "pick 0123456 First\n",
            &expected,
            true
        ));
    }

    #[test]
    fn run_rewrite_sequence_overwrites_on_match_and_preserves_on_failure_or_autosquash() {
        let dir = TempDir::new();
        let spec_path = dir.path.join("spec.json");
        let todo_path = dir.path.join("git-rebase-todo");

        let spec_json = serde_json::json!({
            "expected": [
                "0123456789abcdef0123456789abcdef01234567",
                "fedcba9876543210fedcba9876543210fedcba98"
            ],
            "instructions": [
                "pick 0123456789abcdef0123456789abcdef01234567 # First",
                "drop fedcba9876543210fedcba9876543210fedcba98 # Second"
            ],
            "ordered": true,
            "marker": "spooky-rewrite: commit sequence changed",
            "message": null
        });
        fs::write(&spec_path, serde_json::to_vec(&spec_json).unwrap()).unwrap();

        // 核对失败时保持原 todo 文件不变并返回 1。
        let mismatch_todo = "pick 0123456 First\n";
        fs::write(&todo_path, mismatch_todo).unwrap();
        assert_eq!(run_rewrite_sequence(&os_args(&[&spec_path, &todo_path])), 1);
        assert_eq!(fs::read_to_string(&todo_path).unwrap(), mismatch_todo);

        // 核对通过且指令非空时覆写 todo 文件为指定指令。
        let valid_todo = "pick 0123456 First\npick fedcba9 Second\n";
        fs::write(&todo_path, valid_todo).unwrap();
        assert_eq!(run_rewrite_sequence(&os_args(&[&spec_path, &todo_path])), 0);
        assert_eq!(
            fs::read_to_string(&todo_path).unwrap(),
            "pick 0123456789abcdef0123456789abcdef01234567 # First\n\
             drop fedcba9876543210fedcba9876543210fedcba98 # Second\n"
        );

        // Autosquash 场景 `instructions` 为空时保留原 todo 文件不动。
        let autosquash_spec = serde_json::json!({
            "expected": [
                "0123456789abcdef0123456789abcdef01234567",
                "fedcba9876543210fedcba9876543210fedcba98"
            ],
            "instructions": [],
            "ordered": false,
            "marker": "spooky-rewrite: commit sequence changed",
            "message": null
        });
        fs::write(&spec_path, serde_json::to_vec(&autosquash_spec).unwrap()).unwrap();
        let reordered_todo = "pick fedcba9 Second\nfixup -C 0123456 First\n";
        fs::write(&todo_path, reordered_todo).unwrap();
        assert_eq!(run_rewrite_sequence(&os_args(&[&spec_path, &todo_path])), 0);
        assert_eq!(fs::read_to_string(&todo_path).unwrap(), reordered_todo);
    }

    #[test]
    fn run_rewrite_message_respects_none_and_writes_exact_bytes() {
        let dir = TempDir::new();
        let spec_path = dir.path.join("spec.json");
        let msg_path = dir.path.join("COMMIT_EDITMSG");

        fs::write(&msg_path, "original message\n").unwrap();

        let noop_spec = serde_json::json!({
            "expected": [],
            "instructions": [],
            "ordered": true,
            "marker": "m",
            "message": null
        });
        fs::write(&spec_path, serde_json::to_vec(&noop_spec).unwrap()).unwrap();
        assert_eq!(run_rewrite_message(&os_args(&[&spec_path, &msg_path])), 0);
        assert_eq!(fs::read_to_string(&msg_path).unwrap(), "original message\n");

        let replace_spec = serde_json::json!({
            "expected": [],
            "instructions": [],
            "ordered": true,
            "marker": "m",
            "message": "new title\n\nbody without trailing newline"
        });
        fs::write(&spec_path, serde_json::to_vec(&replace_spec).unwrap()).unwrap();
        assert_eq!(run_rewrite_message(&os_args(&[&spec_path, &msg_path])), 0);
        assert_eq!(
            fs::read_to_string(&msg_path).unwrap(),
            "new title\n\nbody without trailing newline"
        );
    }

    #[test]
    fn missing_arguments_or_spec_returns_exit_code_one() {
        assert_eq!(run_rewrite_sequence(&[]), 1);
        assert_eq!(run_rewrite_sequence(&[OsString::from("/tmp/only-one")]), 1);
        assert_eq!(run_rewrite_message(&[]), 1);
        assert_eq!(run_rewrite_message(&[OsString::from("/tmp/only-one")]), 1);

        let dir = TempDir::new();
        let missing = dir.path.join("missing.json");
        let target = dir.path.join("target");
        assert_eq!(run_rewrite_sequence(&os_args(&[&missing, &target])), 1);
        assert_eq!(run_rewrite_message(&os_args(&[&missing, &target])), 1);
    }
}
