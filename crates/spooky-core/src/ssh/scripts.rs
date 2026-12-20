//! 远端体检脚本、原子部署脚本、宿主环境探测与 Git 路径/版本校验逻辑。

use std::collections::HashSet;

use crate::process::ProcessTerminationStatus;

use super::config::{global_git_options, posix_shell_quote};
use super::protocol::HealthSplitter;
use super::{
    RemoteCommandResult, RemoteHostEnvironment, RemoteTrashProgram, SshError, SshErrorKind,
    WRAPPER_RETENTION_DAYS,
};

/// 远端包装器硬链接提供的 4 个交互回调入口后缀。
pub const CALLBACK_LINKS: [&str; 4] = ["askpass", "git-askpass", "gpg", "ssh-keygen"];

/// 版本化远端包装器文件名的固定前缀。
pub const WRAPPER_FILENAME_PREFIX: &str = "spooky-remote-v1-";

/// Spooky 要求远端及本机共同满足的最低 Git 版本号（`2.41.0`）。
pub const MINIMUM_GIT_VERSION: (u32, u32, u32) = (2, 41, 0);

/// 工作区连接体检执行的全套 10 个步骤。
pub const REPOSITORY_STEPS: [HealthStep; 10] = [
    HealthStep::Session,
    HealthStep::Environment,
    HealthStep::GitPath,
    HealthStep::GitVersion,
    HealthStep::Directory,
    HealthStep::Permission,
    HealthStep::Listing,
    HealthStep::WorkTree,
    HealthStep::Status,
    HealthStep::Root,
];

/// 主机作用域连接体检执行的 4 个步骤（不检查具体仓库工作区）。
pub const HOST_STEPS: [HealthStep; 4] = [
    HealthStep::Session,
    HealthStep::Environment,
    HealthStep::GitPath,
    HealthStep::GitVersion,
];

/// 在远端非交互 shell 中探查主目录、`PATH`、`git`、废纸篓程序及 `GIT_*` 环境变量名的脚本。
pub const REMOTE_HOST_ENVIRONMENT_SCRIPT: &str = r#"printf '%s\0%s\0' "$HOME" "$PATH"
command -v git || :
printf '\0'
case $(uname -s) in
    Darwin) if test -x /usr/bin/trash; then printf 'trash:/usr/bin/trash'; fi ;;
    *)
        if trash=$(command -v gio); then printf 'gio:%s' "$trash"
        elif trash=$(command -v trash-put); then printf 'trash-put:%s' "$trash"
        fi
        ;;
esac
printf '\0'
exec /usr/bin/perl -e 'print map { "$_\0" } sort grep { /\AGIT_/ } keys %ENV'"#;

/// 连接体检脚本按顺序执行的各个检查步骤。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HealthStep {
    /// 复用已部署的同版本包装器新建会话目录。
    Session,

    /// 采集远端非交互环境信息。
    Environment,

    /// 在非交互环境查找 Git 并解析 macOS `/usr/bin/git` shim。
    GitPath,

    /// 读取远端 `git --version`。
    GitVersion,

    /// 检查目标路径是否存在且为目录。
    Directory,

    /// 检查当前登录用户对目标目录的读和执行权限。
    Permission,

    /// 检查 SSH 会话是否被系统隐私保护允许列举目录内容。
    Listing,

    /// 验证目标目录是否位于 Git 工作区内。
    WorkTree,

    /// 运行完整工作区状态解析以确认输出格式兼容。
    Status,

    /// 读取 Git 返回的规范工作区根路径。
    Root,
}

/// 单个体检步骤的切分后输出记录。
#[derive(Debug, Clone, PartialEq, Eq)]
struct StepOutput {
    /// 该步骤的标准输出字节。
    stdout: Vec<u8>,

    /// 该步骤的标准错误字节。
    stderr: Vec<u8>,

    /// 该步骤对应的进程结束状态。
    termination: Option<ProcessTerminationStatus>,
}

/// 远端连接体检脚本输出解析器与步骤断言辅助结构。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthCheck {
    /// 本次体检按顺序执行的步骤列表。
    steps: Vec<HealthStep>,

    /// 完整写完分隔帧的各步骤输出。
    outputs: Vec<StepOutput>,

    /// 最后一个完整步骤之后的剩余输出，携带通道进程的结束状态。
    remainder: StepOutput,

    /// 体检通道是否因任务取消而结束。
    is_cancelled: bool,

    /// 两侧输出流的宣告标记或分隔帧格式是否损坏。
    is_malformed: bool,
}

impl HealthCheck {
    /// 使用 `HealthSplitter` 同时切分体检的 stdout 与 stderr，构造步骤结果表。
    pub fn parse(result: RemoteCommandResult, steps: &[HealthStep]) -> Self {
        let mut out_splitter = HealthSplitter::new();
        let mut err_splitter = HealthSplitter::new();

        let out_scan = out_splitter.receive(&result.stdout);
        let err_scan = err_splitter.receive(&result.stderr);

        let malformed = out_splitter.is_malformed()
            || err_splitter.is_malformed()
            || out_splitter.marker() != err_splitter.marker();

        let count = if malformed {
            0
        } else {
            out_scan.frames.len().min(err_scan.frames.len())
        };

        let mut outputs = Vec::with_capacity(count);

        for index in 0..count {
            outputs.push(StepOutput {
                stdout: out_scan.frames[index].output.clone(),
                stderr: err_scan.frames[index].output.clone(),
                termination: Some(ProcessTerminationStatus::Exited(
                    out_scan.frames[index].code,
                )),
            });
        }

        let out_rest_start = if count > 0 {
            out_scan.frames[count - 1].end
        } else if malformed {
            0
        } else {
            out_splitter.announcement_end()
        };

        let err_rest_start = if count > 0 {
            err_scan.frames[count - 1].end
        } else if malformed {
            0
        } else {
            err_splitter.announcement_end()
        };

        let remainder = StepOutput {
            stdout: result
                .stdout
                .get(out_rest_start..)
                .unwrap_or_default()
                .to_vec(),
            stderr: result
                .stderr
                .get(err_rest_start..)
                .unwrap_or_default()
                .to_vec(),
            termination: result.termination,
        };

        Self {
            steps: steps.to_vec(),
            outputs,
            remainder,
            is_cancelled: result.is_cancelled,
            is_malformed: malformed,
        }
    }

    /// 读取指定步骤的命令结果；若脚本未完成该步骤则按连接结束状态归类。
    pub fn result(
        &self,
        step: HealthStep,
        argument: &str,
    ) -> Result<RemoteCommandResult, SshError> {
        if let Some(index) = self.steps.iter().position(|&item| item == step)
            && index < self.outputs.len()
        {
            return Ok(Self::build_step_result(
                &self.outputs[index],
                argument,
                self.is_cancelled,
            ));
        }

        let rest = Self::build_step_result(&self.remainder, argument, self.is_cancelled);

        if rest.exit_code() == Some(255) {
            return Err(SshError::from_ssh_result(rest));
        }

        if rest.exit_code() == Some(0) || self.is_malformed {
            return Err(SshError::with_result(SshErrorKind::ProtocolFailure, rest));
        }

        Ok(rest)
    }

    /// 返回已完成分隔帧写入的步骤结果；未执行到该步骤时返回 `None`。
    pub fn completed(&self, step: HealthStep, argument: &str) -> Option<RemoteCommandResult> {
        let index = self.steps.iter().position(|&item| item == step)?;
        let output = self.outputs.get(index)?;
        Some(Self::build_step_result(output, argument, self.is_cancelled))
    }

    /// 要求指定步骤退出码为 `0`；退出码 `255` 归入 SSH 诊断，其余非零归入 `kind`。
    pub fn require(
        &self,
        step: HealthStep,
        kind: SshErrorKind,
    ) -> Result<RemoteCommandResult, SshError> {
        let result = self.result(step, kind.as_str())?;

        if result.exit_code() == Some(255) {
            return Err(SshError::from_ssh_result(result));
        }

        if result.exit_code() != Some(0) {
            return Err(SshError::with_result(kind, result));
        }

        Ok(result)
    }

    /// 要求目录或工作区访问步骤成功，当 stderr 含 `"Operation not permitted"` 时升级为 `DiskAccess`。
    pub fn require_access(
        &self,
        step: HealthStep,
        kind: SshErrorKind,
    ) -> Result<RemoteCommandResult, SshError> {
        match self.require(step, kind) {
            Ok(result) => Ok(result),

            Err(error) if error.kind == kind => {
                let has_eperm = error.result.as_ref().is_some_and(|res| {
                    String::from_utf8_lossy(&res.stderr).contains("Operation not permitted")
                });

                if has_eperm {
                    Err(SshError::from_parts(
                        SshErrorKind::DiskAccess,
                        error.result,
                        error.diagnostic,
                    ))
                } else {
                    Err(error)
                }
            }

            Err(error) => Err(error),
        }
    }

    /// 从步骤输出结构构造 `RemoteCommandResult`。
    fn build_step_result(
        output: &StepOutput,
        argument: &str,
        is_cancelled: bool,
    ) -> RemoteCommandResult {
        RemoteCommandResult::new(
            vec![argument.to_owned()],
            output.stdout.clone(),
            output.stderr.clone(),
            output.termination,
            is_cancelled,
        )
    }
}

/// 生成一次往返完成全部连接体检、可选会话新建及可选转入常驻通道的 POSIX shell 脚本。
pub fn build_health_check_script(steps: &[HealthStep], enters_channel: bool) -> String {
    let mut commands = Vec::with_capacity(steps.len());

    for &step in steps {
        let continues = matches!(step, HealthStep::Session | HealthStep::Environment);
        let tail = if continues {
            "spooky_frame $? || :"
        } else {
            "spooky_frame $? || { spooky_cleanup_session; exit 0; }"
        };

        commands.push(format!("{}\n{}", step_command(step), tail));
    }

    let mut script = format!(
        "exec 3<&0 </dev/null\n\
spooky_marker=$(/usr/bin/od -A n -t x1 -N 16 /dev/urandom 3<&- | /usr/bin/tr -d ' \\n' 3<&-)\n\
test ${{#spooky_marker}} -eq 32 || exit 1\n\
spooky_session=\n\
spooky_wrapper=\n\
\n\
spooky_cleanup_session() {{\n\
    if test -n \"$spooky_session\"; then\n\
        \"$spooky_wrapper\" close \"$spooky_session\" >/dev/null 2>&1 3<&- || /bin/rm -rf \"$spooky_session\" 3<&-\n\
        spooky_session=\n\
    fi\n\
}}\n\
trap 'spooky_cleanup_session' EXIT HUP INT TERM\n\
\n\
printf '\\036%s\\037' \"$spooky_marker\"\n\
printf '\\036%s\\037' \"$spooky_marker\" >&2\n\
\n\
spooky_frame() {{\n\
    printf '\\036%s:%s\\037' \"$spooky_marker\" \"$1\"\n\
    printf '\\036%s:%s\\037' \"$spooky_marker\" \"$1\" >&2\n\
    return \"$1\"\n\
}}\n\
\n\
{}",
        commands.join("\n")
    );

    if enters_channel {
        script.push_str(
            "\n\n\
test -n \"$spooky_session\" || exit 0\n\
printf '\\036%s:channel\\037' \"$spooky_marker\"\n\
printf '\\036%s:channel\\037' \"$spooky_marker\" >&2\n\
trap - EXIT HUP INT TERM\n\
exec \"$spooky_wrapper\" serve \"$spooky_session\" <&3 3<&-",
        );
    } else {
        script.push_str("\ntrap - EXIT HUP INT TERM");
    }

    script
}

/// 生成原子安装远端包装器及其 4 个回调硬链接、清理旧版本并启动会话或直接进入常驻通道的 POSIX shell 脚本。
pub fn build_deploy_script(filename: &str, length: usize, enters_channel: bool) -> String {
    let links = CALLBACK_LINKS
        .iter()
        .map(|link| format!("\"$spooky_install_file-{link}\""))
        .collect::<Vec<String>>()
        .join(" ");

    let linking = CALLBACK_LINKS
        .iter()
        .map(|link| format!("ln \"$spooky_install_file\" \"$spooky_install_file-{link}\""))
        .collect::<Vec<String>>()
        .join("\n");

    let moving = CALLBACK_LINKS
        .iter()
        .map(|link| {
            format!("mv -f \"$spooky_install_file-{link}\" \"$HOME/.spooky/bin/{filename}-{link}\"")
        })
        .collect::<Vec<String>>()
        .join("\n");

    let copying = "binmode STDIN;\n\
binmode STDOUT;\n\
my $left = $ARGV[0];\n\
\n\
while ($left > 0) {\n\
    my $count = sysread(STDIN, my $chunk, $left < 65536 ? $left : 65536) or exit 1;\n\
    print $chunk;\n\
    $left -= $count;\n\
}";

    let quoted_copying = posix_shell_quote(copying);

    let cleaning = format!(
        "find \"$HOME/.spooky/bin\" -maxdepth 1 -type f -name '{WRAPPER_FILENAME_PREFIX}*' -atime +{WRAPPER_RETENTION_DAYS} -exec rm -f {{}} + 3<&- || :"
    );

    if !enters_channel {
        return format!(
            "set -eu\n\
umask 077\n\
/usr/bin/perl -MIO::Socket::UNIX -MJSON::PP -MPOSIX -MFcntl -e 'exit 0'\n\
test ! -L \"$HOME/.spooky\"\n\
test ! -L \"$HOME/.spooky/bin\"\n\
mkdir -p \"$HOME/.spooky/bin\"\n\
chmod 700 \"$HOME/.spooky\" \"$HOME/.spooky/bin\"\n\
spooky_install_file=$(mktemp \"$HOME/.spooky/bin/.install-XXXXXXXX\")\n\
trap 'rm -f \"$spooky_install_file\" {links}' EXIT HUP INT TERM\n\
/usr/bin/perl -e {quoted_copying} {length} > \"$spooky_install_file\"\n\
chmod 700 \"$spooky_install_file\"\n\
{linking}\n\
mv -f \"$spooky_install_file\" \"$HOME/.spooky/bin/{filename}\"\n\
{moving}\n\
{cleaning}\n\
printf '%s\\n' \"$HOME/.spooky/bin/{filename}\"\n\
spooky_session=$(\"$HOME/.spooky/bin/{filename}\" create-session)\n\
\"$HOME/.spooky/bin/{filename}\" start-session \"$spooky_session\" \"$1\" \"$2\"\n\
printf '%s\\n' \"$spooky_session\""
        );
    }

    // 单通道部署模式下保留原 stdin 于 FD 3：Perl 精确消费源码字节后，剩余字节流直接转交给 `serve`。
    format!(
        "set -eu\n\
umask 077\n\
exec 3<&0 </dev/null\n\
/usr/bin/perl -MIO::Socket::UNIX -MJSON::PP -MPOSIX -MFcntl -e 'exit 0' 3<&-\n\
test ! -L \"$HOME/.spooky\"\n\
test ! -L \"$HOME/.spooky/bin\"\n\
mkdir -p \"$HOME/.spooky/bin\"\n\
chmod 700 \"$HOME/.spooky\" \"$HOME/.spooky/bin\"\n\
spooky_install_file=$(mktemp \"$HOME/.spooky/bin/.install-XXXXXXXX\")\n\
spooky_wrapper=\"$HOME/.spooky/bin/{filename}\"\n\
spooky_session=\n\
spooky_cleanup_deploy() {{\n\
    rm -f \"$spooky_install_file\" {links}\n\
    if test -n \"$spooky_session\"; then\n\
        \"$spooky_wrapper\" close \"$spooky_session\" >/dev/null 2>&1 3<&- || /bin/rm -rf \"$spooky_session\" 3<&-\n\
        spooky_session=\n\
    fi\n\
}}\n\
trap 'spooky_cleanup_deploy' EXIT HUP INT TERM\n\
/usr/bin/perl -e {quoted_copying} {length} <&3 3<&- > \"$spooky_install_file\"\n\
chmod 700 \"$spooky_install_file\"\n\
{linking}\n\
mv -f \"$spooky_install_file\" \"$spooky_wrapper\"\n\
{moving}\n\
{cleaning}\n\
spooky_marker=$(/usr/bin/od -A n -t x1 -N 16 /dev/urandom 3<&- | /usr/bin/tr -d ' \\n' 3<&-)\n\
test ${{#spooky_marker}} -eq 32 || exit 1\n\
printf '\\036%s\\037' \"$spooky_marker\"\n\
printf '\\036%s\\037' \"$spooky_marker\" >&2\n\
spooky_session=$(\"$spooky_wrapper\" create-session 3<&-)\n\
test -n \"$spooky_session\"\n\
printf '%s\\n%s\\n' \"$spooky_wrapper\" \"$spooky_session\"\n\
printf '\\036%s:0\\037' \"$spooky_marker\"\n\
printf '\\036%s:0\\037' \"$spooky_marker\" >&2\n\
printf '\\036%s:channel\\037' \"$spooky_marker\"\n\
printf '\\036%s:channel\\037' \"$spooky_marker\" >&2\n\
trap - EXIT HUP INT TERM\n\
exec \"$spooky_wrapper\" serve \"$spooky_session\" <&3 3<&-"
    )
}

/// 解析 `HealthStep::GitPath` 输出的 Git 绝对路径，非单行绝对路径返回 `None`。
pub fn parse_git_executable(output: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(output).ok()?;

    if !text.starts_with('/') || !text.ends_with('\n') {
        return None;
    }

    let path = &text[..text.len() - 1];

    if path.contains('\n') {
        return None;
    }

    Some(path.to_owned())
}

/// 从 `git --version` 输出中提取三段数值版本号 `(major, minor, patch)`，兼容 Apple Git 等厂商后缀。
pub fn parse_git_version(output: &[u8]) -> Option<(u32, u32, u32)> {
    let text = String::from_utf8_lossy(output);
    let rest = text.trim().strip_prefix("git version ")?.as_bytes();

    let (major, after_major) = parse_decimal_prefix(rest)?;
    let after_dot1 = after_major.strip_prefix(b".")?;
    let (minor, after_minor) = parse_decimal_prefix(after_dot1)?;
    let after_dot2 = after_minor.strip_prefix(b".")?;
    let (patch, suffix) = parse_decimal_prefix(after_dot2)?;

    // 紧随三段版本号之后的必须是空白、`.`、`-` 或字符串结尾（防止 `2.41.0abc` 被误认）。
    if let Some(&next) = suffix.first()
        && !matches!(next, b' ' | b'.' | b'-')
    {
        return None;
    }

    Some((major, minor, patch))
}

/// 从字节切片开头解析一个非空十进制无符号整数，返回数值与剩余切片。
fn parse_decimal_prefix(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let len = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();

    if len == 0 {
        return None;
    }

    let number = std::str::from_utf8(&bytes[..len])
        .ok()?
        .parse::<u32>()
        .ok()?;
    Some((number, &bytes[len..]))
}

/// 判断解析出的 Git 版本号是否满足最低版本要求（`>= 2.41.0`）。
pub fn is_supported_git_version(version: (u32, u32, u32)) -> bool {
    version >= MINIMUM_GIT_VERSION
}

/// 解析 `REMOTE_HOST_ENVIRONMENT_SCRIPT` 输出的远端非交互环境结构，排除 Spooky 自设的变量名。
pub fn parse_host_environment(
    output: &[u8],
    excluded_vars: &HashSet<String>,
) -> Option<RemoteHostEnvironment> {
    let fields: Vec<String> = output
        .split(|&byte| byte == 0)
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect();

    if fields.len() < 5 || !fields[0].starts_with('/') {
        return None;
    }

    let search_path = fields[1]
        .split(':')
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect();

    let git_trimmed = fields[2].trim_matches(['\r', '\n']);
    let git_path = if git_trimmed.is_empty() {
        None
    } else {
        Some(git_trimmed.to_owned())
    };

    let trash = parse_trash_program(&fields[3]);

    let git_variables = fields[4..]
        .iter()
        .filter(|var| !var.is_empty() && !excluded_vars.contains(*var))
        .cloned()
        .collect();

    Some(RemoteHostEnvironment {
        home_directory: fields[0].clone(),
        search_path,
        git_path,
        git_version: None,
        trash,
        git_variables,
    })
}

/// 解析 `<kind>:<path>` 格式的废纸篓探针输出。
fn parse_trash_program(probe: &str) -> Option<RemoteTrashProgram> {
    let (kind, path) = probe.split_once(':')?;

    if !path.starts_with('/') {
        return None;
    }

    match kind {
        "trash" if path == "/usr/bin/trash" => Some(RemoteTrashProgram::MacOs),
        "gio" => Some(RemoteTrashProgram::Gio(path.to_owned())),
        "trash-put" => Some(RemoteTrashProgram::TrashPut(path.to_owned())),
        _ => None,
    }
}

/// 生成单个体检步骤对应的 POSIX shell 命令片段。
fn step_command(step: HealthStep) -> String {
    match step {
        HealthStep::Environment => {
            format!("(\n{REMOTE_HOST_ENVIRONMENT_SCRIPT}\n) 3<&-")
        }

        HealthStep::GitPath => "spooky_git=$(command -v git) && {\n\
    if test \"$spooky_git\" = /usr/bin/git &&\n\
        spooky_tools=$(/usr/bin/xcode-select -p 2>/dev/null 3<&-) &&\n\
        test -x \"$spooky_tools/usr/bin/git\"\n\
    then\n\
        spooky_git=$spooky_tools/usr/bin/git\n\
    fi\n\
\n\
    printf '%s\\n' \"$spooky_git\"\n\
}"
        .to_owned(),

        HealthStep::GitVersion => "\"$spooky_git\" --version 3<&-".to_owned(),

        HealthStep::Directory => {
            "(if ! test -d \"$1\"; then printf '%s\\n' 'Directory does not exist' >&2; exit 2; fi)"
                .to_owned()
        }

        HealthStep::Permission => "(if ! test -r \"$1\" || ! test -x \"$1\"; then\n\
    printf '%s\\n' 'Directory is not readable or searchable' >&2\n\
    exit 3\n\
fi)"
        .to_owned(),

        HealthStep::Listing => {
            let perl_expr = posix_shell_quote(
                "opendir(my $directory, $ARGV[0]) or do { print STDERR \"$!\\n\"; exit 3 }",
            );
            format!("/usr/bin/perl -e {perl_expr} -- \"$1\" 3<&-")
        }

        HealthStep::WorkTree => {
            "\"$spooky_git\" -C \"$1\" rev-parse --is-inside-work-tree 3<&-".to_owned()
        }

        HealthStep::Status => {
            let mut status_args: Vec<&str> = global_git_options().to_vec();
            status_args.extend([
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--untracked-files=normal",
            ]);

            let quoted_args = status_args
                .into_iter()
                .map(posix_shell_quote)
                .collect::<Vec<String>>()
                .join(" ");

            format!("\"$spooky_git\" -C \"$1\" {quoted_args} 3<&-")
        }

        HealthStep::Root => "\"$spooky_git\" -C \"$1\" rev-parse --show-toplevel 3<&-".to_owned(),

        HealthStep::Session => {
            let links = CALLBACK_LINKS
                .iter()
                .map(|link| format!("-{link}"))
                .collect::<Vec<String>>()
                .join(" ");

            format!(
                "spooky_wrapper=\"$HOME/.spooky/bin/$2\"\n\
(for spooky_entry in '' {links}; do\n\
    test -x \"$spooky_wrapper$spooky_entry\" || exit 1\n\
done\n\
test $(wc -c < \"$spooky_wrapper\") -eq \"$3\") 3<&- &&\n\
spooky_session=$(\"$spooky_wrapper\" create-session 3<&-) &&\n\
printf '%s\\n%s\\n' \"$spooky_wrapper\" \"$spooky_session\""
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_check_script_includes_fd3_cleanup_trap_and_channel_handoff() {
        let repo_script = build_health_check_script(&REPOSITORY_STEPS, true);

        assert!(repo_script.contains("exec 3<&0 </dev/null"));
        assert!(repo_script.contains("/usr/bin/od -A n -t x1 -N 16 /dev/urandom 3<&-"));
        assert!(repo_script.contains("/usr/bin/xcode-select -p 2>/dev/null 3<&-"));
        assert!(repo_script.contains("spooky_cleanup_session()"));
        assert!(repo_script.contains("\"$spooky_wrapper\" close \"$spooky_session\" >/dev/null 2>&1 3<&- || /bin/rm -rf \"$spooky_session\" 3<&-"));
        assert!(repo_script.contains("trap 'spooky_cleanup_session' EXIT HUP INT TERM"));
        assert!(repo_script.contains("spooky_frame $? || { spooky_cleanup_session; exit 0; }"));
        assert!(repo_script.contains(
            "trap - EXIT HUP INT TERM\nexec \"$spooky_wrapper\" serve \"$spooky_session\" <&3 3<&-"
        ));

        let host_script = build_health_check_script(&HOST_STEPS, false);
        assert!(!host_script.contains("serve \"$spooky_session\""));
        assert!(host_script.ends_with("trap - EXIT HUP INT TERM"));
    }

    #[test]
    fn deploy_script_supports_both_single_channel_and_legacy_modes() {
        let channel_script = build_deploy_script("spooky-remote-v1-abcd1234", 4096, true);
        assert!(channel_script.contains("exec 3<&0 </dev/null"));
        assert!(channel_script.contains("4096 <&3 3<&- > \"$spooky_install_file\""));
        assert!(channel_script.contains("-atime +30"));
        assert!(channel_script.contains("printf '\\036%s:0\\037' \"$spooky_marker\""));
        assert!(channel_script.contains("printf '\\036%s:channel\\037' \"$spooky_marker\""));
        assert!(
            channel_script.contains("exec \"$spooky_wrapper\" serve \"$spooky_session\" <&3 3<&-")
        );

        for link in CALLBACK_LINKS {
            assert!(channel_script.contains(&format!("spooky-remote-v1-abcd1234-{link}")));
        }

        let legacy_script = build_deploy_script("spooky-remote-v1-abcd1234", 4096, false);
        assert!(!legacy_script.contains("exec 3<&0"));
        assert!(legacy_script.contains("start-session \"$spooky_session\" \"$1\" \"$2\""));
    }

    #[test]
    fn git_version_and_executable_parsers_enforce_minimum_2_41_0() {
        assert_eq!(parse_git_version(b"git version 2.41.0\n"), Some((2, 41, 0)));
        assert_eq!(
            parse_git_version(b"git version 2.50.1 (Apple Git-155)\n"),
            Some((2, 50, 1))
        );
        assert_eq!(
            parse_git_version(b"git version 2.41.0.windows.1\n"),
            Some((2, 41, 0))
        );
        assert_eq!(parse_git_version(b"git version 2.9.0\n"), Some((2, 9, 0)));
        assert_eq!(parse_git_version(b"git version 2.41\n"), None);
        assert_eq!(parse_git_version(b"git version 2.41.0abc\n"), None);

        assert!(is_supported_git_version((2, 41, 0)));
        assert!(is_supported_git_version((2, 50, 1)));
        assert!(!is_supported_git_version((2, 40, 9)));
        assert!(!is_supported_git_version((2, 9, 0)));

        assert_eq!(
            parse_git_executable(b"/opt/homebrew/bin/git\n"),
            Some("/opt/homebrew/bin/git".to_owned())
        );
        assert_eq!(parse_git_executable(b"git\n"), None);
        assert_eq!(parse_git_executable(b"/usr/bin/git"), None);
        assert_eq!(parse_git_executable(b"/usr/bin/git\nextra\n"), None);
    }

    #[test]
    fn health_check_parser_handles_step_outputs_and_disk_access_classification() {
        let marker = "fedcba9876543210fedcba9876543210";
        let steps = [
            HealthStep::Session,
            HealthStep::Environment,
            HealthStep::Listing,
        ];

        let stdout = format!(
            "\x1E{marker}\x1F\
             /home/u/.spooky/bin/w\n/tmp/s\n\x1E{marker}:0\x1F\
             /home/u\0/usr/bin\0/usr/bin/git\0\0\0\x1E{marker}:0\x1F\
             \x1E{marker}:3\x1F"
        );
        let stderr = format!(
            "\x1E{marker}\x1F\
             \x1E{marker}:0\x1F\
             \x1E{marker}:0\x1F\
             opendir: Operation not permitted\n\x1E{marker}:3\x1F"
        );

        let result = RemoteCommandResult::new(
            vec!["health-check".to_owned()],
            stdout.into_bytes(),
            stderr.into_bytes(),
            Some(ProcessTerminationStatus::Exited(0)),
            false,
        );

        let checks = HealthCheck::parse(result, &steps);
        assert!(checks.completed(HealthStep::Session, "session").is_some());

        let err = checks
            .require_access(HealthStep::Listing, SshErrorKind::PathPermission)
            .unwrap_err();
        assert_eq!(err.kind, SshErrorKind::DiskAccess);
    }

    #[test]
    fn host_environment_parser_extracts_fields_and_filters_excluded_git_vars() {
        let output = b"/home/alice\0/opt/bin:/usr/bin:\0/usr/bin/git\n\0gio:/usr/bin/gio\0GIT_DIR\0GIT_CUSTOM\0";
        let excluded = HashSet::from(["GIT_DIR".to_owned()]);

        let env = parse_host_environment(output, &excluded).unwrap();
        assert_eq!(env.home_directory, "/home/alice");
        assert_eq!(env.search_path, vec!["/opt/bin", "/usr/bin"]);
        assert_eq!(env.git_path.as_deref(), Some("/usr/bin/git"));
        assert_eq!(
            env.trash,
            Some(RemoteTrashProgram::Gio("/usr/bin/gio".to_owned()))
        );
        assert_eq!(env.git_variables, vec!["GIT_CUSTOM".to_owned()]);

        // 缺失 Git 与废纸篓、无 GIT_ 变量时应返回空/None。
        let minimal = parse_host_environment(b"/Users/b\0/usr/bin\0\0\0", &HashSet::new()).unwrap();
        assert_eq!(minimal.git_path, None);
        assert_eq!(minimal.trash, None);
        assert!(minimal.git_variables.is_empty());

        // 非法相对主目录与字段数量不足应返回 None。
        assert_eq!(
            parse_host_environment(b"relative\0/usr/bin\0\0\0", &HashSet::new()),
            None
        );
        assert_eq!(
            parse_host_environment(b"/Users/b\0/usr/bin\0\0", &HashSet::new()),
            None
        );

        // 三种废纸篓探测写法与非法探测字符串校验。
        assert_eq!(
            parse_trash_program("trash:/usr/bin/trash"),
            Some(RemoteTrashProgram::MacOs)
        );
        assert_eq!(
            parse_trash_program("gio:/usr/bin/gio"),
            Some(RemoteTrashProgram::Gio("/usr/bin/gio".to_owned()))
        );
        assert_eq!(
            parse_trash_program("trash-put:/home/b/.local/bin/trash-put"),
            Some(RemoteTrashProgram::TrashPut(
                "/home/b/.local/bin/trash-put".to_owned()
            ))
        );

        for invalid in ["", "gio:relative", "trash:/opt/trash", "rm:/bin/rm"] {
            assert_eq!(parse_trash_program(invalid), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn host_environment_script_runs_on_local_unix_host() {
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", REMOTE_HOST_ENVIRONMENT_SCRIPT])
            .output()
            .expect("execute REMOTE_HOST_ENVIRONMENT_SCRIPT");

        assert!(output.status.success());

        let env = parse_host_environment(&output.stdout, &HashSet::new())
            .expect("parse local host environment output");

        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::PermissionsExt;

            let has_trash = std::fs::metadata("/usr/bin/trash")
                .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0));
            let expected = has_trash.then_some(RemoteTrashProgram::MacOs);
            assert_eq!(env.trash, expected);
        }

        #[cfg(not(target_os = "macos"))]
        let _ = env;
    }
}
