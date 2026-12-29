//! 自定义工具栏脚本 `#!` 解析与跨平台解释器路由纯规则模块（PowerShell / `cmd.exe` / Git Bash / Unix）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use spooky_core::files::strip_windows_verbatim_prefix;
use spooky_core::platform::ScriptRunnerError;
use spooky_core::process::platform::{TargetPlatform, normalize_crlf, resolve_executable_for};

use crate::environment::{is_absolute_host_path, strip_wrapping_quotes};

/// UTF-8 字节顺序标记（BOM），用于确保 Windows PowerShell 5.1 与 PowerShell 7 正确按 UTF-8 读取 `.ps1`。
pub(crate) const UTF8_BOM_BYTES: &[u8] = &[0xEF, 0xBB, 0xBF];

/// UTF-8 BOM 字符常量。
const UTF8_BOM_CHAR: char = '\u{FEFF}';

/// 解析脚本首行 `#!` 后的结构化结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedShebang {
    /// 保留原样的 `#!` 首行文本（不含末尾 `\r` / `\n`），用于启动失败诊断。
    pub(crate) raw_line: String,

    /// `#!` 后的解释器路径或名称（如 `/usr/bin/env`、`/bin/bash`、`cmd.exe`）。
    pub(crate) interpreter: String,

    /// 解释器之后可选的单段参数文本（已去除前后空白）。
    pub(crate) argument: Option<String>,
}

/// 写入临时会话目录的脚本文件规范。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScriptFileSpec {
    /// 脚本文件名（如 `script.ps1`、`script.cmd`、`script.sh` 或 `script`）。
    pub(crate) file_name: &'static str,

    /// 实际写入磁盘的字节内容（含必要的 BOM 或行尾规范化处理）。
    pub(crate) contents: Vec<u8>,
}

/// `cmd.exe` 启动计划用于传递安全引号字符的内部临时环境变量名（命令执行前立即清空）。
pub(crate) const CMD_INTERNAL_QUOTE_ENV: &str = "__SPOOKY_CMD_QUOTE__";

/// `cmd.exe` 启动计划用于传递脚本文本路径的内部临时环境变量名（命令执行前立即清空）。
pub(crate) const CMD_INTERNAL_SCRIPT_ENV: &str = "__SPOOKY_CMD_SCRIPT__";

/// PowerShell 启动计划用于传递 `.ps1` 脚本路径的内部临时环境变量名（引导代码执行脚本前立即清空）。
pub(crate) const POWERSHELL_INTERNAL_SCRIPT_ENV: &str = "__SPOOKY_PS_SCRIPT__";

/// PowerShell UTF-8 引导启动命令常量（纯静态字符串、零路径拼接、零引号，兼容 PowerShell 5.1 与 PowerShell 7）。
///
/// 在 `CREATE_NO_WINDOW` + 重定向管道下将控制台与管道编码强制切为无 BOM UTF-8，
/// 清理内部环境变量并通过 `Parser::ParseFile` 获取 `ScriptBlock` 在独立子作用域中执行；
/// `exit 0` / `exit N` 直接透传为进程退出码，避免 `Write-Error` 触发的 `ExecutionFailed` 误改写显式 `exit 0`，
/// 仅在脚本未显式退出且 `$?` 为 `$false` 时返回 `1`，避免盲目泄漏历史 `$LASTEXITCODE`。
pub(crate) const POWERSHELL_UTF8_BOOTSTRAP: &str = "$private:__spookyUtf8 = [System.Text.UTF8Encoding]::new($false); try { [Console]::InputEncoding = $private:__spookyUtf8 } catch {}; try { [Console]::OutputEncoding = $private:__spookyUtf8 } catch {}; $OutputEncoding = $private:__spookyUtf8; $private:__spookyScript = $env:__SPOOKY_PS_SCRIPT__; Remove-Item -LiteralPath Env:\\__SPOOKY_PS_SCRIPT__ -ErrorAction SilentlyContinue; $private:__spookyTokens = [ref]$null; $private:__spookyErrors = [ref]$null; $private:__spookyAst = [System.Management.Automation.Language.Parser]::ParseFile($private:__spookyScript, $private:__spookyTokens, $private:__spookyErrors); if ($private:__spookyErrors.Value.Count -gt 0) { throw [System.Management.Automation.ParseException]::new($private:__spookyErrors.Value) }; $global:LASTEXITCODE = $null; & $private:__spookyAst.GetScriptBlock(); if (-not $?) { exit 1 }; exit 0";

/// 经解释器路由后产出的完整脚本执行计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScriptInvocationPlan {
    /// 需落盘的脚本文件与字节内容。
    pub(crate) file: ScriptFileSpec,

    /// 最终要启动的可执行文件路径或程序名。
    pub(crate) executable: String,

    /// 传给可执行文件的原生参数列表。
    pub(crate) arguments: Vec<String>,

    /// 仅本次启动所需的附加内部环境变量（例如 `cmd.exe` 安全传递路径所用的临时变量）。
    pub(crate) extra_environment: Vec<(String, String)>,

    /// 若原脚本含 `#!` 首行，则保留该首行文本供启动失败诊断前置显示。
    pub(crate) shebang_line: Option<String>,

    /// 最终执行器是否为 `cmd.exe`（用于启动前拦截不支持的 UNC 工作目录）。
    pub(crate) uses_cmd_exe: bool,
}

/// 解释器查找所需的纯值上下文，支持在任意平台上注入平台与候选路径进行单元测试。
pub(crate) struct InterpreterSearchContext<'a> {
    /// 目标平台语义（Windows 或 Unix）。
    pub(crate) platform: TargetPlatform,

    /// 已合并的子进程环境变量表。
    pub(crate) environment: &'a HashMap<String, String>,

    /// 可选配置或测试注入的 Git Bash 可执行文件 / 安装目录候选。
    pub(crate) git_bash_search_paths: &'a [PathBuf],

    /// 可选配置或测试注入的 PowerShell 可执行文件 / 安装目录候选。
    pub(crate) powershell_search_paths: &'a [PathBuf],

    /// 注册表 `Software\GitForWindows` 读出的 Git 安装根目录列表。
    pub(crate) git_registry_install_paths: &'a [String],
}

/// 剥离脚本开头可选的 UTF-8 BOM，返回正文切片与是否原本携带 BOM 的标志。
pub(crate) fn strip_utf8_bom(script: &str) -> (&str, bool) {
    match script.strip_prefix(UTF8_BOM_CHAR) {
        Some(rest) => (rest, true),
        None => (script, false),
    }
}

/// 解析脚本首行 `#!`（兼容 `\r\n`、`\n`、前导 UTF-8 BOM 与双引号包裹的含空格路径）；非 `#!` 开头返回 `None`。
pub(crate) fn parse_shebang(script: &str) -> Option<ParsedShebang> {
    let (body, _) = strip_utf8_bom(script);

    if !body.starts_with("#!") {
        return None;
    }

    let first_line_end = body.find('\n').unwrap_or(body.len());
    let raw_line = body[..first_line_end].trim_end_matches('\r');
    let after_prefix = raw_line[2..].trim_matches([' ', '\t']);

    if after_prefix.is_empty() {
        return Some(ParsedShebang {
            raw_line: raw_line.to_owned(),
            interpreter: String::new(),
            argument: None,
        });
    }

    // 兼容 Windows 含空格路径的引号写法，如 `#!"C:\Program Files\PowerShell\7\pwsh.exe" -NoExit`。
    if let Some(rest_after_open_quote) = after_prefix.strip_prefix('"')
        && let Some(close_quote_index) = rest_after_open_quote.find('"')
    {
        let interpreter = rest_after_open_quote[..close_quote_index].to_owned();
        let tail = rest_after_open_quote[(close_quote_index + 1)..].trim_matches([' ', '\t']);

        return Some(ParsedShebang {
            raw_line: raw_line.to_owned(),
            interpreter,
            argument: (!tail.is_empty()).then(|| tail.to_owned()),
        });
    }

    let (interpreter, argument) = match after_prefix.find([' ', '\t']) {
        Some(split_index) => {
            let head = &after_prefix[..split_index];
            let tail = after_prefix[split_index..].trim_matches([' ', '\t']);

            (head.to_owned(), (!tail.is_empty()).then(|| tail.to_owned()))
        }

        None => (after_prefix.to_owned(), None),
    };

    Some(ParsedShebang {
        raw_line: raw_line.to_owned(),
        interpreter,
        argument,
    })
}

/// 格式化脚本启动失败诊断文本：存在 `#!` 首行时保留首行原文并换行拼接系统错误。
pub(crate) fn format_launch_diagnostic(shebang_line: Option<&str>, detail: &str) -> String {
    match shebang_line {
        Some(line) if !line.is_empty() => format!("{line}\n{detail}"),
        _ => detail.to_owned(),
    }
}

/// 统一合并 Windows 环境变量表中全部大小写变体的 `Path` / `PATH` 键值，返回规范键名与合并后的搜索路径串。
pub(crate) fn merge_windows_path_entries(
    environment: &HashMap<String, String>,
) -> (String, Option<String>) {
    let mut path_entries: Vec<(&str, &str)> = environment
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();

    // 确定性排序，避免 `HashMap` 遍历次序飘移导致多键合并顺序不稳定。
    path_entries.sort_by(|left, right| left.0.cmp(right.0));

    // 优先沿用原有 `Path` 键名（Windows 默认键名），其次沿用 `PATH` 或首个已有变体，均缺失时回退 `Path`。
    let canonical_key = path_entries
        .iter()
        .find(|(key, _)| *key == "Path")
        .or_else(|| path_entries.iter().find(|(key, _)| *key == "PATH"))
        .or_else(|| path_entries.first())
        .map(|(key, _)| (*key).to_owned())
        .unwrap_or_else(|| "Path".to_owned());

    let mut combined = String::new();

    for (_, value) in &path_entries {
        if value.is_empty() {
            continue;
        }

        if !combined.is_empty() {
            combined.push(';');
        }

        combined.push_str(value);
    }

    let merged_value = (!combined.is_empty()).then_some(combined);
    (canonical_key, merged_value)
}

/// 判断路径经剥离 Windows 逐字前缀后是否属于 `cmd.exe` 不支持的无盘符工作目录（UNC、`\\?\Volume{...}` 或设备命名空间）。
pub(crate) fn is_cmd_unsupported_working_directory(path: &Path) -> bool {
    let cleaned = strip_windows_verbatim_prefix(path);
    let text = cleaned.to_string_lossy();

    text.starts_with(r"\\")
        || (text.starts_with("//")
            && text
                .as_bytes()
                .get(2)
                .is_some_and(|byte| !matches!(byte, b'/' | b'\\')))
}

/// 在启动子进程前校验工作目录与目标执行器的兼容性：拒绝在 UNC 或无盘符卷工作目录下静默回退到 `C:\Windows` 的 `cmd.exe`。
pub(crate) fn validate_invocation_working_directory(
    invocation: &ScriptInvocationPlan,
    working_directory: &Path,
    platform: TargetPlatform,
) -> Result<(), ScriptRunnerError> {
    if platform == TargetPlatform::Windows
        && invocation.uses_cmd_exe
        && is_cmd_unsupported_working_directory(working_directory)
    {
        return Err(ScriptRunnerError::LaunchFailed {
            diagnostic: format_launch_diagnostic(
                invocation.shebang_line.as_deref(),
                "cmd.exe does not support UNC or volume GUID working directories; use PowerShell or Git Bash instead",
            ),
        });
    }

    Ok(())
}

/// 为 `.ps1` 脚本编码字节内容：若原脚本未带 UTF-8 BOM 则自动前置 `\xEF\xBB\xBF` 以兼容 PowerShell 5.1。
pub(crate) fn encode_powershell_script(script: &str) -> Vec<u8> {
    let (_, has_bom) = strip_utf8_bom(script);

    if has_bom {
        return script.as_bytes().to_vec();
    }

    let mut bytes = Vec::with_capacity(UTF8_BOM_BYTES.len() + script.len());
    bytes.extend_from_slice(UTF8_BOM_BYTES);
    bytes.extend_from_slice(script.as_bytes());
    bytes
}

/// 为 `.cmd` 批处理脚本编码字节内容：剥离 BOM 与 `#!` 首行并统一为 `\r\n`，避免 `cmd.exe` 将首行当作命令报错。
pub(crate) fn encode_cmd_script(script: &str) -> Vec<u8> {
    let (without_bom, _) = strip_utf8_bom(script);

    let body = if without_bom.starts_with("#!") {
        match without_bom.find('\n') {
            Some(newline_index) => &without_bom[(newline_index + 1)..],
            None => "",
        }
    } else {
        without_bom
    };

    let lf_normalized = normalize_crlf(body);
    let crlf = lf_normalized.replace('\n', "\r\n");
    crlf.into_bytes()
}

/// 大小写不敏感地从环境变量表中查找非空字符串值（避免空目录环境变量拼出相对路径）。
pub(crate) fn lookup_non_empty_env_ci<'a>(
    env: &'a HashMap<String, String>,
    target: &str,
) -> Option<&'a str> {
    if let Some(exact) = env.get(target).filter(|value| !value.is_empty()) {
        return Some(exact.as_str());
    }

    env.iter()
        .find(|(key, value)| key.eq_ignore_ascii_case(target) && !value.is_empty())
        .map(|(_, value)| value.as_str())
}

/// 使用默认本机可执行性检查规划自定义脚本的落盘文件与启动命令。
pub(crate) fn plan_script_invocation(
    script: &str,
    session_dir: &Path,
    context: &InterpreterSearchContext<'_>,
) -> Result<ScriptInvocationPlan, ScriptRunnerError> {
    plan_script_invocation_with(script, session_dir, context, is_host_executable_file)
}

/// 使用可注入的可执行性判定回调规划脚本落盘文件与启动命令（支持全平台单元测试 Windows 路由）。
pub(crate) fn plan_script_invocation_with<F>(
    script: &str,
    session_dir: &Path,
    context: &InterpreterSearchContext<'_>,
    mut is_executable: F,
) -> Result<ScriptInvocationPlan, ScriptRunnerError>
where
    F: FnMut(&Path) -> bool,
{
    let shebang = parse_shebang(script);

    match context.platform {
        TargetPlatform::Windows => plan_windows_invocation(
            script,
            shebang.as_ref(),
            session_dir,
            context,
            &mut is_executable,
        ),

        TargetPlatform::Unix => plan_unix_invocation(script, shebang.as_ref(), session_dir),
    }
}

/// 按 Windows 规则规划默认 PowerShell 与各类 `#!` 脚本的执行方案。
fn plan_windows_invocation<F>(
    script: &str,
    shebang: Option<&ParsedShebang>,
    session_dir: &Path,
    context: &InterpreterSearchContext<'_>,
    is_executable: &mut F,
) -> Result<ScriptInvocationPlan, ScriptRunnerError>
where
    F: FnMut(&Path) -> bool,
{
    let Some(shebang) = shebang else {
        let executable = resolve_default_powershell(context, is_executable).ok_or_else(|| {
            ScriptRunnerError::LaunchFailed {
                diagnostic: "neither pwsh.exe nor powershell.exe could be located".to_owned(),
            }
        })?;

        return Ok(build_powershell_plan(
            script,
            executable,
            &[],
            session_dir,
            None,
        ));
    };

    if shebang.interpreter.is_empty() {
        return Err(ScriptRunnerError::LaunchFailed {
            diagnostic: format_launch_diagnostic(
                Some(&shebang.raw_line),
                "missing interpreter path after #!",
            ),
        });
    }

    let (target_program, extra_args) = resolve_shebang_program_and_args(shebang)?;

    route_windows_shebang_target(
        script,
        shebang,
        &target_program,
        &extra_args,
        session_dir,
        context,
        is_executable,
    )
}

/// 按 Unix 规则规划默认 `/bin/sh` 或 `#!` 脚本的执行方案，兼容前导 BOM 与 `\r\n` 行尾。
fn plan_unix_invocation(
    script: &str,
    shebang: Option<&ParsedShebang>,
    session_dir: &Path,
) -> Result<ScriptInvocationPlan, ScriptRunnerError> {
    let (without_bom, _) = strip_utf8_bom(script);
    let normalized = normalize_crlf(without_bom).into_owned();
    let script_path = join_script_path(session_dir, "script", TargetPlatform::Unix);

    let file = ScriptFileSpec {
        file_name: "script",
        contents: normalized.into_bytes(),
    };

    let Some(shebang) = shebang else {
        return Ok(ScriptInvocationPlan {
            file,
            executable: "/bin/sh".to_owned(),
            arguments: vec![script_path],
            extra_environment: Vec::new(),
            shebang_line: None,
            uses_cmd_exe: false,
        });
    };

    if shebang.interpreter.is_empty() {
        return Err(ScriptRunnerError::LaunchFailed {
            diagnostic: format_launch_diagnostic(
                Some(&shebang.raw_line),
                "missing interpreter path after #!",
            ),
        });
    }

    // 含 `/` 的 POSIX 解释器路径直接执行脚本文件本身，交由操作系统内核按 `#!` 解析，语义与 macOS 完全一致。
    if shebang.interpreter.contains('/') {
        return Ok(ScriptInvocationPlan {
            file,
            executable: script_path,
            arguments: Vec::new(),
            extra_environment: Vec::new(),
            shebang_line: Some(shebang.raw_line.clone()),
            uses_cmd_exe: false,
        });
    }

    // 裸解释器名（如 `#!sh`、`#!python3 -u -B`）按空白切分附加标志并经 `PATH` 启动解释器。
    let mut arguments: Vec<String> = shebang
        .argument
        .as_deref()
        .map(|raw| raw.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();

    arguments.push(script_path);

    Ok(ScriptInvocationPlan {
        file,
        executable: shebang.interpreter.clone(),
        arguments,
        extra_environment: Vec::new(),
        shebang_line: Some(shebang.raw_line.clone()),
        uses_cmd_exe: false,
    })
}

/// 将 `#!` 拆解为最终目标程序与可选附加参数，支持 `/usr/bin/env <prog>`、`/bin/env <prog>`、`-S` 与多标志切分。
fn resolve_shebang_program_and_args(
    shebang: &ParsedShebang,
) -> Result<(String, Vec<String>), ScriptRunnerError> {
    if is_env_interpreter(&shebang.interpreter) {
        let Some(raw_arg) = shebang.argument.as_deref() else {
            return Err(ScriptRunnerError::LaunchFailed {
                diagnostic: format_launch_diagnostic(
                    Some(&shebang.raw_line),
                    "missing target program after env",
                ),
            });
        };

        let mut tokens = raw_arg.split_whitespace();
        let first = tokens.next().unwrap_or_default();

        // 兼容 `#!/usr/bin/env -S python3 -u` 写法，剥离 `-S` 后拆分程序与后续参数。
        if first == "-S" {
            let Some(program) = tokens.next() else {
                return Err(ScriptRunnerError::LaunchFailed {
                    diagnostic: format_launch_diagnostic(
                        Some(&shebang.raw_line),
                        "missing target program after env -S",
                    ),
                });
            };

            let extra: Vec<String> = tokens.map(str::to_owned).collect();
            return Ok((program.to_owned(), extra));
        }

        let extra: Vec<String> = tokens.map(str::to_owned).collect();
        return Ok((first.to_owned(), extra));
    }

    let extra = shebang
        .argument
        .as_deref()
        .map(|raw| raw.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();

    Ok((shebang.interpreter.clone(), extra))
}

/// 将解析出的 Windows `#!` 目标程序分派至 PowerShell、`cmd.exe`、Git Bash 或通用可执行文件。
fn route_windows_shebang_target<F>(
    script: &str,
    shebang: &ParsedShebang,
    program: &str,
    extra_args: &[String],
    session_dir: &Path,
    context: &InterpreterSearchContext<'_>,
    is_executable: &mut F,
) -> Result<ScriptInvocationPlan, ScriptRunnerError>
where
    F: FnMut(&Path) -> bool,
{
    let raw_line = shebang.raw_line.as_str();

    match classify_windows_shebang_program(program) {
        WindowsProgramKind::ExplicitPowerShell => {
            let executable = resolve_or_launch_failed(
                resolve_generic_windows_program(program, context, is_executable),
                raw_line,
                &format!("PowerShell executable not found: {program}"),
            )?;

            Ok(build_powershell_plan(
                script,
                executable,
                extra_args,
                session_dir,
                Some(raw_line.to_owned()),
            ))
        }

        WindowsProgramKind::Pwsh => {
            let executable = resolve_or_launch_failed(
                resolve_pwsh(context, is_executable),
                raw_line,
                "pwsh.exe could not be located",
            )?;

            Ok(build_powershell_plan(
                script,
                executable,
                extra_args,
                session_dir,
                Some(raw_line.to_owned()),
            ))
        }

        WindowsProgramKind::WindowsPowerShell => {
            let executable = resolve_or_launch_failed(
                resolve_windows_powershell(context, is_executable),
                raw_line,
                "powershell.exe could not be located",
            )?;

            Ok(build_powershell_plan(
                script,
                executable,
                extra_args,
                session_dir,
                Some(raw_line.to_owned()),
            ))
        }

        WindowsProgramKind::ExplicitCmd => {
            let executable = resolve_or_launch_failed(
                resolve_generic_windows_program(program, context, is_executable),
                raw_line,
                &format!("cmd.exe not found: {program}"),
            )?;

            build_cmd_plan(script, executable, extra_args, session_dir, raw_line)
        }

        WindowsProgramKind::Cmd => {
            let executable = resolve_or_launch_failed(
                resolve_cmd_exe(context, is_executable),
                raw_line,
                "cmd.exe could not be located",
            )?;

            build_cmd_plan(script, executable, extra_args, session_dir, raw_line)
        }

        WindowsProgramKind::ExplicitPosixShell => {
            let executable = resolve_or_launch_failed(
                resolve_generic_windows_program(program, context, is_executable),
                raw_line,
                &format!("shell executable not found: {program}"),
            )?;

            Ok(build_posix_shell_plan(
                script,
                executable,
                extra_args,
                session_dir,
                raw_line,
            ))
        }

        WindowsProgramKind::PosixBash => {
            let executable = resolve_or_launch_failed(
                resolve_git_shell(true, context, is_executable),
                raw_line,
                "Git Bash (bash.exe) could not be located",
            )?;

            Ok(build_posix_shell_plan(
                script,
                executable,
                extra_args,
                session_dir,
                raw_line,
            ))
        }

        WindowsProgramKind::PosixSh => {
            let executable = resolve_or_launch_failed(
                resolve_git_shell(false, context, is_executable),
                raw_line,
                "Git Bash shell (sh.exe / bash.exe) could not be located",
            )?;

            Ok(build_posix_shell_plan(
                script,
                executable,
                extra_args,
                session_dir,
                raw_line,
            ))
        }

        WindowsProgramKind::Generic => {
            let executable = resolve_or_launch_failed(
                resolve_generic_windows_program(program, context, is_executable),
                raw_line,
                &format!("interpreter not found: {program}"),
            )?;

            let (without_bom, _) = strip_utf8_bom(script);
            let script_path = join_script_path(session_dir, "script", TargetPlatform::Windows);
            let mut arguments = extra_args.to_vec();
            arguments.push(script_path);

            Ok(ScriptInvocationPlan {
                file: ScriptFileSpec {
                    file_name: "script",
                    contents: without_bom.as_bytes().to_vec(),
                },
                executable,
                arguments,
                extra_environment: Vec::new(),
                shebang_line: Some(raw_line.to_owned()),
                uses_cmd_exe: false,
            })
        }
    }
}

/// 将解释器查找缺失转换为携带 `#!` 首行原文的 `ScriptRunnerError::LaunchFailed`。
fn resolve_or_launch_failed(
    resolved: Option<String>,
    shebang_line: &str,
    message: &str,
) -> Result<String, ScriptRunnerError> {
    resolved.ok_or_else(|| ScriptRunnerError::LaunchFailed {
        diagnostic: format_launch_diagnostic(Some(shebang_line), message),
    })
}

/// 构造 PowerShell（`.ps1` 原样 UTF-8 BOM + `-Command` UTF-8 引导启动）执行计划。
fn build_powershell_plan(
    script: &str,
    executable: String,
    extra_args: &[String],
    session_dir: &Path,
    shebang_line: Option<String>,
) -> ScriptInvocationPlan {
    let script_path = join_script_path(session_dir, "script.ps1", TargetPlatform::Windows);

    ScriptInvocationPlan {
        file: ScriptFileSpec {
            file_name: "script.ps1",
            contents: encode_powershell_script(script),
        },
        executable,
        arguments: build_powershell_arguments(extra_args),
        extra_environment: vec![(POWERSHELL_INTERNAL_SCRIPT_ENV.to_owned(), script_path)],
        shebang_line,
        uses_cmd_exe: false,
    }
}

/// 构造 `cmd.exe`（`.cmd` + 去 BOM / `#!` + `/d /v:off /s /c` + 环境变量安全传径）执行计划。
fn build_cmd_plan(
    script: &str,
    executable: String,
    extra_args: &[String],
    session_dir: &Path,
    shebang_line: &str,
) -> Result<ScriptInvocationPlan, ScriptRunnerError> {
    let script_path = join_script_path(session_dir, "script.cmd", TargetPlatform::Windows);
    let spec = build_cmd_arguments_and_env(extra_args, &script_path)?;

    Ok(ScriptInvocationPlan {
        file: ScriptFileSpec {
            file_name: "script.cmd",
            contents: encode_cmd_script(script),
        },
        executable,
        arguments: spec.arguments,
        extra_environment: spec.extra_environment,
        shebang_line: Some(shebang_line.to_owned()),
        uses_cmd_exe: true,
    })
}

/// 构造 Windows Git Bash / POSIX Shell（`.sh` + 去 BOM + LF 规范化 + 正斜杠路径）执行计划。
fn build_posix_shell_plan(
    script: &str,
    executable: String,
    extra_args: &[String],
    session_dir: &Path,
    shebang_line: &str,
) -> ScriptInvocationPlan {
    // 传给 MSYS2 `bash.exe` / `sh.exe` 的脚本路径统一使用正斜杠 `/`，
    // 保证脚本内 `dirname "$0"` 正常且不被 MSYS2 `globify` 吞掉反斜杠。
    let script_path =
        join_script_path(session_dir, "script.sh", TargetPlatform::Windows).replace('\\', "/");

    let mut arguments = extra_args.to_vec();
    arguments.push(script_path);

    ScriptInvocationPlan {
        file: ScriptFileSpec {
            file_name: "script.sh",
            contents: encode_posix_shell_script(script),
        },
        executable,
        arguments,
        extra_environment: Vec::new(),
        shebang_line: Some(shebang_line.to_owned()),
        uses_cmd_exe: false,
    }
}

/// Windows 平台上 `#!` 目标解释器的路由分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowsProgramKind {
    /// 显式绝对 / 相对 Windows 路径指向的 `pwsh` / `powershell`。
    ExplicitPowerShell,

    /// 显式绝对 / 相对 Windows 路径指向的 `cmd` / `cmd.exe`。
    ExplicitCmd,

    /// 显式绝对 / 相对 Windows 路径指向的 `bash` / `sh`。
    ExplicitPosixShell,

    /// PowerShell 7（`pwsh` / `pwsh.exe`）。
    Pwsh,

    /// Windows PowerShell 5.1（`powershell` / `powershell.exe`）。
    WindowsPowerShell,

    /// Windows 命令提示符（`cmd` / `cmd.exe`）。
    Cmd,

    /// POSIX Bash（`/bin/bash`、`/usr/bin/bash`、`bash`）。
    PosixBash,

    /// POSIX sh（`/bin/sh`、`/usr/bin/sh`、`sh`）。
    PosixSh,

    /// 其它解释器（如 `python`、`python3`、`node` 或显式绝对路径）。
    Generic,
}

/// 判断 `#!` 解释器是否为 `env` 派发程序。
fn is_env_interpreter(interpreter: &str) -> bool {
    matches!(interpreter, "env" | "/usr/bin/env" | "/bin/env")
}

/// 将 `#!` 中解析出的目标程序名归类到对应的 Windows 路由策略。
fn classify_windows_shebang_program(program: &str) -> WindowsProgramKind {
    if matches!(program, "/bin/sh" | "/usr/bin/sh" | "/usr/local/bin/sh") {
        return WindowsProgramKind::PosixSh;
    }

    if matches!(
        program,
        "/bin/bash" | "/usr/bin/bash" | "/usr/local/bin/bash"
    ) {
        return WindowsProgramKind::PosixBash;
    }

    if matches!(program, "/usr/bin/pwsh" | "/usr/local/bin/pwsh") {
        return WindowsProgramKind::Pwsh;
    }

    // 裸程序名（不含任何路径分隔符或盘符）按不区分大小写匹配内建解释器族。
    let is_bare = !program.contains('/') && !program.contains('\\') && !program.contains(':');

    if is_bare {
        if program.eq_ignore_ascii_case("pwsh") || program.eq_ignore_ascii_case("pwsh.exe") {
            return WindowsProgramKind::Pwsh;
        }

        if program.eq_ignore_ascii_case("powershell")
            || program.eq_ignore_ascii_case("powershell.exe")
        {
            return WindowsProgramKind::WindowsPowerShell;
        }

        if program.eq_ignore_ascii_case("cmd") || program.eq_ignore_ascii_case("cmd.exe") {
            return WindowsProgramKind::Cmd;
        }

        if program.eq_ignore_ascii_case("bash") || program.eq_ignore_ascii_case("bash.exe") {
            return WindowsProgramKind::PosixBash;
        }

        if program.eq_ignore_ascii_case("sh") || program.eq_ignore_ascii_case("sh.exe") {
            return WindowsProgramKind::PosixSh;
        }

        return WindowsProgramKind::Generic;
    }

    // 对显式路径（含省略 `.exe` 扩展名的写法，如 `C:\Windows\System32\cmd`）保留原路径并沿用对应脚本封装规则。
    let tail = program.rsplit(['/', '\\']).next().unwrap_or(program);

    if tail.eq_ignore_ascii_case("pwsh")
        || tail.eq_ignore_ascii_case("pwsh.exe")
        || tail.eq_ignore_ascii_case("powershell")
        || tail.eq_ignore_ascii_case("powershell.exe")
    {
        return WindowsProgramKind::ExplicitPowerShell;
    }

    if tail.eq_ignore_ascii_case("cmd") || tail.eq_ignore_ascii_case("cmd.exe") {
        return WindowsProgramKind::ExplicitCmd;
    }

    if tail.eq_ignore_ascii_case("bash")
        || tail.eq_ignore_ascii_case("bash.exe")
        || tail.eq_ignore_ascii_case("sh")
        || tail.eq_ignore_ascii_case("sh.exe")
    {
        return WindowsProgramKind::ExplicitPosixShell;
    }

    WindowsProgramKind::Generic
}

/// 为 POSIX Shell（Git Bash）脚本编码字节内容：剥离 BOM 并将 `\r\n` 规范化为 `\n`。
fn encode_posix_shell_script(script: &str) -> Vec<u8> {
    let (without_bom, _) = strip_utf8_bom(script);
    normalize_crlf(without_bom).into_owned().into_bytes()
}

/// 构造 PowerShell 启动参数列表：将静态 UTF-8 引导命令作为末尾 `-Command` 参数传递，路径经内部环境变量注入，
/// 同时过滤与内置引导冲突或重复的 `-Command` / `-File` / `-NoLogo` / `-NoProfile` / `-NonInteractive` / `-ExecutionPolicy` 标志。
fn build_powershell_arguments(extra_args: &[String]) -> Vec<String> {
    let mut args = vec![
        "-NoLogo".to_owned(),
        "-NoProfile".to_owned(),
        "-NonInteractive".to_owned(),
        "-ExecutionPolicy".to_owned(),
        "Bypass".to_owned(),
    ];

    let mut skip_policy_value = false;

    for raw_arg in extra_args {
        if skip_policy_value {
            skip_policy_value = false;

            if !raw_arg.starts_with('-') && !raw_arg.starts_with('/') {
                continue;
            }
        }

        let normalized = raw_arg.trim_start_matches(['-', '/']);

        if normalized.eq_ignore_ascii_case("executionpolicy")
            || normalized.eq_ignore_ascii_case("ep")
        {
            skip_policy_value = true;
            continue;
        }

        if normalized.eq_ignore_ascii_case("nologo")
            || normalized.eq_ignore_ascii_case("noprofile")
            || normalized.eq_ignore_ascii_case("noninteractive")
            || normalized.eq_ignore_ascii_case("command")
            || normalized.eq_ignore_ascii_case("c")
            || normalized.eq_ignore_ascii_case("file")
            || normalized.eq_ignore_ascii_case("f")
        {
            continue;
        }

        args.push(raw_arg.clone());
    }

    args.push("-Command".to_owned());
    args.push(POWERSHELL_UTF8_BOOTSTRAP.to_owned());
    args
}

/// `cmd.exe` 安全启动所需的参数列表与配套临时环境变量。
struct CmdLaunchSpec {
    /// 不含空白与引号的命令行参数列表。
    arguments: Vec<String>,

    /// 供 Phase 1 单次非递归展开使用的临时内部环境变量。
    extra_environment: Vec<(String, String)>,
}

/// 构造 `cmd.exe /d /v:off /s /c` 参数与临时环境变量：通过 Phase 1 单次非递归环境变量展开传递字面路径，
/// 禁用注册表延迟环境变量展开（`/v:off`）以保护含 `!` 的临时路径，并过滤与内置开关冲突或重复的标志。
fn build_cmd_arguments_and_env(
    extra_args: &[String],
    script_path: &str,
) -> Result<CmdLaunchSpec, ScriptRunnerError> {
    if script_path
        .chars()
        .any(|ch| matches!(ch, '"' | '\r' | '\n' | '\0'))
    {
        return Err(ScriptRunnerError::PreparationFailed {
            diagnostic: "script path contains characters unsupported by cmd.exe".to_owned(),
        });
    }

    let mut arguments = vec!["/d".to_owned(), "/v:off".to_owned(), "/s".to_owned()];

    for raw_arg in extra_args {
        if raw_arg.eq_ignore_ascii_case("/d")
            || raw_arg.eq_ignore_ascii_case("/s")
            || raw_arg.eq_ignore_ascii_case("/c")
            || raw_arg.eq_ignore_ascii_case("/k")
            || raw_arg.eq_ignore_ascii_case("/v:on")
            || raw_arg.eq_ignore_ascii_case("/v:off")
        {
            continue;
        }

        arguments.push(raw_arg.clone());
    }

    // 全部命令行参数不含任何空格或引号：先切入 UTF-8 代码页（`chcp 65001 >nul 2>&1`）并用内置 `ver >nul`
    // 将 `ERRORLEVEL` 归零，随后经 Phase 1 单次非递归展开清空内部变量并安全执行 `"<literal_script_path>"`。
    arguments.extend([
        "/c".to_owned(),
        "chcp".to_owned(),
        "65001".to_owned(),
        ">nul".to_owned(),
        "2>&1".to_owned(),
        "&".to_owned(),
        "ver".to_owned(),
        ">nul".to_owned(),
        "&".to_owned(),
        "set".to_owned(),
        format!("{CMD_INTERNAL_QUOTE_ENV}=&set"),
        format!("{CMD_INTERNAL_SCRIPT_ENV}=&if"),
        "1==1".to_owned(),
        format!("%{CMD_INTERNAL_QUOTE_ENV}%%{CMD_INTERNAL_SCRIPT_ENV}%%{CMD_INTERNAL_QUOTE_ENV}%"),
    ]);

    let extra_environment = vec![
        (CMD_INTERNAL_QUOTE_ENV.to_owned(), "\"".to_owned()),
        (CMD_INTERNAL_SCRIPT_ENV.to_owned(), script_path.to_owned()),
    ];

    Ok(CmdLaunchSpec {
        arguments,
        extra_environment,
    })
}

/// 解析默认 PowerShell 可执行文件：优先 `pwsh.exe`，未安装时回退 Windows PowerShell 5.1。
fn resolve_default_powershell<F>(
    context: &InterpreterSearchContext<'_>,
    is_executable: &mut F,
) -> Option<String>
where
    F: FnMut(&Path) -> bool,
{
    resolve_pwsh(context, is_executable)
        .or_else(|| resolve_windows_powershell(context, is_executable))
}

/// 查找 PowerShell 7（`pwsh.exe`）：先查注入路径，再查合并后的 `PATH`，最后查标准安装位置。
fn resolve_pwsh<F>(context: &InterpreterSearchContext<'_>, is_executable: &mut F) -> Option<String>
where
    F: FnMut(&Path) -> bool,
{
    for configured in context.powershell_search_paths {
        if let Some(found) = match_configured_executable(configured, &["pwsh.exe"], is_executable) {
            return Some(found);
        }
    }

    let (_, search_path) = merge_windows_path_entries(context.environment);
    let pathext = lookup_non_empty_env_ci(context.environment, "PATHEXT");

    if let Some(found) = resolve_executable_for(
        "pwsh.exe",
        search_path.as_deref(),
        pathext,
        TargetPlatform::Windows,
        &mut *is_executable,
    ) {
        return Some(found.to_string_lossy().into_owned());
    }

    let mut standard_candidates = Vec::new();

    if let Some(program_files) = lookup_absolute_env_ci(context.environment, "ProgramFiles") {
        standard_candidates.push(join_windows_segments(&[
            program_files,
            "PowerShell",
            "7",
            "pwsh.exe",
        ]));
    }

    if let Some(program_files_x86) =
        lookup_absolute_env_ci(context.environment, "ProgramFiles(x86)")
    {
        standard_candidates.push(join_windows_segments(&[
            program_files_x86,
            "PowerShell",
            "7",
            "pwsh.exe",
        ]));
    }

    standard_candidates
        .into_iter()
        .find(|candidate| is_executable(Path::new(candidate)))
}

/// 查找 Windows PowerShell 5.1（`powershell.exe`）：先查注入路径，再查 `%SystemRoot%` 固定路径与 `PATH`。
fn resolve_windows_powershell<F>(
    context: &InterpreterSearchContext<'_>,
    is_executable: &mut F,
) -> Option<String>
where
    F: FnMut(&Path) -> bool,
{
    for configured in context.powershell_search_paths {
        if let Some(found) =
            match_configured_executable(configured, &["powershell.exe"], is_executable)
        {
            return Some(found);
        }
    }

    let system_root =
        lookup_absolute_env_ci(context.environment, "SystemRoot").unwrap_or(r"C:\Windows");

    let builtin = join_windows_segments(&[
        system_root,
        "System32",
        "WindowsPowerShell",
        "v1.0",
        "powershell.exe",
    ]);

    if is_executable(Path::new(&builtin)) {
        return Some(builtin);
    }

    let (_, search_path) = merge_windows_path_entries(context.environment);
    let pathext = lookup_non_empty_env_ci(context.environment, "PATHEXT");

    resolve_executable_for(
        "powershell.exe",
        search_path.as_deref(),
        pathext,
        TargetPlatform::Windows,
        is_executable,
    )
    .map(|path| path.to_string_lossy().into_owned())
}

/// 查找 `cmd.exe`：依次检查 `COMSPEC`、`%SystemRoot%\System32\cmd.exe` 与合并后的 `PATH`。
fn resolve_cmd_exe<F>(
    context: &InterpreterSearchContext<'_>,
    is_executable: &mut F,
) -> Option<String>
where
    F: FnMut(&Path) -> bool,
{
    if let Some(comspec) = lookup_absolute_env_ci(context.environment, "COMSPEC")
        && is_executable(Path::new(comspec))
    {
        return Some(comspec.to_owned());
    }

    let system_root =
        lookup_absolute_env_ci(context.environment, "SystemRoot").unwrap_or(r"C:\Windows");

    let builtin = join_windows_segments(&[system_root, "System32", "cmd.exe"]);

    if is_executable(Path::new(&builtin)) {
        return Some(builtin);
    }

    let (_, search_path) = merge_windows_path_entries(context.environment);
    let pathext = lookup_non_empty_env_ci(context.environment, "PATHEXT");

    resolve_executable_for(
        "cmd.exe",
        search_path.as_deref(),
        pathext,
        TargetPlatform::Windows,
        is_executable,
    )
    .map(|path| path.to_string_lossy().into_owned())
}

/// 查找 Windows 上的 Git Bash / POSIX Shell，优先使用注入路径与 Git for Windows，并避开 WSL 的 `bash.exe` 桩程序。
fn resolve_git_shell<F>(
    prefer_bash: bool,
    context: &InterpreterSearchContext<'_>,
    is_executable: &mut F,
) -> Option<String>
where
    F: FnMut(&Path) -> bool,
{
    // 始终优先选取 `Git\bin\bash.exe` / `Git\bin\sh.exe` 官方包装器（自动注入 `/mingw64/bin:/usr/bin`，
    // 保证非登录脚本可找到 `sed` / `grep` / `awk` / `cat` / `dirname`），不存在时再回退 `usr\bin\*`。
    let relative_candidates: &[&str] = if prefer_bash {
        &[r"bin\bash.exe", r"usr\bin\bash.exe", "bash.exe"]
    } else {
        &[
            r"bin\sh.exe",
            r"bin\bash.exe",
            r"usr\bin\sh.exe",
            r"usr\bin\bash.exe",
            "sh.exe",
            "bash.exe",
        ]
    };

    // 1. 优先检查调用方或测试显式注入的 Git Bash 路径。
    for configured in context.git_bash_search_paths {
        if let Some(found) =
            match_configured_executable(configured, relative_candidates, is_executable)
        {
            return Some(found);
        }
    }

    let (_, search_path) = merge_windows_path_entries(context.environment);
    let pathext = lookup_non_empty_env_ci(context.environment, "PATHEXT");

    // 2. 若 `PATH` 中已能定位 `git.exe`，优先从其所属 Git for Windows 根目录推导 `usr\bin\bash.exe` / `bin\sh.exe`。
    if let Some(git_exe) = resolve_executable_for(
        "git.exe",
        search_path.as_deref(),
        pathext,
        TargetPlatform::Windows,
        &mut *is_executable,
    ) && let Some(git_root) = derive_git_for_windows_root(&git_exe.to_string_lossy())
        && let Some(found) =
            probe_relative_candidates(&git_root, relative_candidates, is_executable)
    {
        return Some(found);
    }

    // 3. 检查注册表 `Software\GitForWindows` 登记的安装目录（与 `environment.rs` 口径一致）。
    for install_path in context.git_registry_install_paths {
        let trimmed = strip_wrapping_quotes(install_path.trim());

        if !is_absolute_host_path(trimmed) {
            continue;
        }

        if let Some(found) = probe_relative_candidates(trimmed, relative_candidates, is_executable)
        {
            return Some(found);
        }
    }

    // 4. 检查 Git for Windows 常见安装目录与 Scoop Git（忽略空值与相对路径环境变量以防目录劫持）。
    let mut standard_roots = Vec::new();

    if let Some(program_files) = lookup_absolute_env_ci(context.environment, "ProgramFiles") {
        standard_roots.push(join_windows_segments(&[program_files, "Git"]));
    }

    if let Some(program_files_x86) =
        lookup_absolute_env_ci(context.environment, "ProgramFiles(x86)")
    {
        standard_roots.push(join_windows_segments(&[program_files_x86, "Git"]));
    }

    if let Some(local_app_data) = lookup_absolute_env_ci(context.environment, "LocalAppData") {
        standard_roots.push(join_windows_segments(&[local_app_data, "Programs", "Git"]));
    }

    if let Some(user_profile) = lookup_absolute_env_ci(context.environment, "USERPROFILE") {
        standard_roots.push(join_windows_segments(&[
            user_profile,
            "scoop",
            "apps",
            "git",
            "current",
        ]));
    }

    for root in standard_roots {
        if let Some(found) = probe_relative_candidates(&root, relative_candidates, is_executable) {
            return Some(found);
        }
    }

    // 5. 回退在 `PATH` 中查找 `sh.exe` / `bash.exe`，同时排除 Windows 自带的 WSL 桩程序。
    let path_programs: &[&str] = if prefer_bash {
        &["bash.exe"]
    } else {
        &["sh.exe", "bash.exe"]
    };

    for program in path_programs {
        if let Some(found) = resolve_executable_for(
            program,
            search_path.as_deref(),
            pathext,
            TargetPlatform::Windows,
            |candidate| !is_wsl_stub_bash(candidate) && is_executable(candidate),
        ) {
            return Some(found.to_string_lossy().into_owned());
        }
    }

    None
}

/// 查找通用 Windows 解释器（`python`、`python3`、`node` 或显式路径），自动跳过微软商店 `WindowsApps` 空壳 Python 桩。
fn resolve_generic_windows_program<F>(
    program: &str,
    context: &InterpreterSearchContext<'_>,
    is_executable: &mut F,
) -> Option<String>
where
    F: FnMut(&Path) -> bool,
{
    let (_, search_path) = merge_windows_path_entries(context.environment);
    let pathext = lookup_non_empty_env_ci(context.environment, "PATHEXT");

    // 裸名或 POSIX 标准路径指向 `python` / `python3` 时跳过 `\Microsoft\WindowsApps\` 空壳桩，
    // 且当 `python3` 仅命中空壳桩或缺失时自动回退查找真实 `python.exe`。
    let posix_mapped = program
        .strip_prefix("/usr/bin/")
        .or_else(|| program.strip_prefix("/usr/local/bin/"))
        .filter(|name| !name.is_empty() && !name.contains('/'));

    let bare_lookup_name = if !program.contains(['/', '\\', ':']) {
        Some(program)
    } else {
        posix_mapped
    };

    if let Some(bare_name) = bare_lookup_name
        && is_python_program_name(bare_name)
    {
        if let Some(found) = resolve_executable_for(
            bare_name,
            search_path.as_deref(),
            pathext,
            TargetPlatform::Windows,
            |candidate| !is_windows_store_python_stub(candidate) && is_executable(candidate),
        ) {
            return Some(found.to_string_lossy().into_owned());
        }

        if is_python3_program_name(bare_name)
            && let Some(found) = resolve_executable_for(
                "python",
                search_path.as_deref(),
                pathext,
                TargetPlatform::Windows,
                |candidate| !is_windows_store_python_stub(candidate) && is_executable(candidate),
            )
        {
            return Some(found.to_string_lossy().into_owned());
        }

        return None;
    }

    // 对常见的 POSIX 标准路径（如 `/usr/local/bin/node`），若原路径不存在则按裸名在 `PATH` 中查找。
    if let Some(found) = resolve_executable_for(
        program,
        search_path.as_deref(),
        pathext,
        TargetPlatform::Windows,
        &mut *is_executable,
    ) {
        return Some(found.to_string_lossy().into_owned());
    }

    if let Some(bare_name) = posix_mapped
        && let Some(found) = resolve_executable_for(
            bare_name,
            search_path.as_deref(),
            pathext,
            TargetPlatform::Windows,
            is_executable,
        )
    {
        return Some(found.to_string_lossy().into_owned());
    }

    None
}

/// 匹配配置注入的单个可执行文件路径或安装目录候选。
fn match_configured_executable<F>(
    configured: &Path,
    relative_candidates: &[&str],
    is_executable: &mut F,
) -> Option<String>
where
    F: FnMut(&Path) -> bool,
{
    let raw = configured.to_string_lossy();
    let file_name = raw.rsplit(['/', '\\']).next().unwrap_or(&raw);

    // 若配置项本身就是匹配目标文件名的可执行文件，直接校验返回。
    let matches_direct_name = relative_candidates.iter().any(|candidate| {
        let candidate_name = candidate.rsplit(['/', '\\']).next().unwrap_or(candidate);
        file_name.eq_ignore_ascii_case(candidate_name)
    });

    if matches_direct_name && is_executable(configured) {
        return Some(raw.into_owned());
    }

    // 否则按安装根目录探测相对子路径。
    probe_relative_candidates(&raw, relative_candidates, is_executable)
}

/// 在指定安装根目录下依次探测相对可执行路径。
fn probe_relative_candidates<F>(
    root: &str,
    relative_candidates: &[&str],
    is_executable: &mut F,
) -> Option<String>
where
    F: FnMut(&Path) -> bool,
{
    for relative in relative_candidates {
        let candidate = join_windows_segments(&[root, relative]);

        if is_executable(Path::new(&candidate)) {
            return Some(candidate);
        }
    }

    None
}

/// 从 `git.exe` 路径（如 `C:\Program Files\Git\cmd\git.exe` 或 `...\mingw64\bin\git.exe`）反推 Git 安装根目录。
fn derive_git_for_windows_root(git_exe_path: &str) -> Option<String> {
    let trimmed = git_exe_path.trim_end_matches(['\\', '/']);

    for suffix in [
        r"\cmd\git.exe",
        r"\bin\git.exe",
        r"\mingw64\bin\git.exe",
        r"\mingw32\bin\git.exe",
        "/cmd/git.exe",
        "/bin/git.exe",
        "/mingw64/bin/git.exe",
        "/mingw32/bin/git.exe",
    ] {
        if let Some(prefix_len) = trimmed.len().checked_sub(suffix.len())
            && trimmed.is_char_boundary(prefix_len)
            && trimmed[prefix_len..].eq_ignore_ascii_case(suffix)
        {
            return Some(trimmed[..prefix_len].to_owned());
        }
    }

    None
}

/// 判断路径是否指向 Windows WSL `bash.exe` 桩程序（按分隔符分段并过滤空段与 `.` 后比对父目录与文件名）。
fn is_wsl_stub_bash(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let mut segments = raw
        .split(['\\', '/'])
        .filter(|segment| !segment.is_empty() && *segment != ".");

    let Some(file_name) = segments.next_back() else {
        return false;
    };

    if !file_name.eq_ignore_ascii_case("bash.exe") {
        return false;
    }

    let Some(parent_dir) = segments.next_back() else {
        return false;
    };

    parent_dir.eq_ignore_ascii_case("system32")
        || parent_dir.eq_ignore_ascii_case("sysnative")
        || parent_dir.eq_ignore_ascii_case("syswow64")
        || parent_dir.eq_ignore_ascii_case("windowsapps")
}

/// 大小写不敏感地读取环境变量并剥离首尾空白与包裹双引号，仅在值为合法宿主机绝对路径时返回。
fn lookup_absolute_env_ci<'a>(env: &'a HashMap<String, String>, target: &str) -> Option<&'a str> {
    lookup_non_empty_env_ci(env, target)
        .map(|raw| strip_wrapping_quotes(raw.trim()))
        .filter(|trimmed| is_absolute_host_path(trimmed))
}

/// 使用 Windows 反斜杠拼接路径段，避免在非 Windows 宿主上运行测试时出现斜杠混排。
fn join_windows_segments(segments: &[&str]) -> String {
    let mut joined = String::new();

    for segment in segments {
        let trimmed = segment.trim_matches(['\\', '/']);

        if joined.is_empty() {
            joined.push_str(segment.trim_end_matches(['\\', '/']));
        } else if !trimmed.is_empty() {
            joined.push('\\');
            joined.push_str(trimmed);
        }
    }

    joined
}

/// 按目标平台规则拼接会话目录与脚本文件名。
fn join_script_path(session_dir: &Path, file_name: &str, platform: TargetPlatform) -> String {
    match platform {
        TargetPlatform::Windows => {
            let base = session_dir.to_string_lossy();
            join_windows_segments(&[&base, file_name])
        }

        TargetPlatform::Unix => session_dir.join(file_name).to_string_lossy().into_owned(),
    }
}

/// 判断裸程序名是否属于 `python` / `python3` 解释器族。
fn is_python_program_name(program: &str) -> bool {
    program.eq_ignore_ascii_case("python")
        || program.eq_ignore_ascii_case("python.exe")
        || is_python3_program_name(program)
}

/// 判断裸程序名是否为 `python3` / `python3.exe`。
fn is_python3_program_name(program: &str) -> bool {
    program.eq_ignore_ascii_case("python3") || program.eq_ignore_ascii_case("python3.exe")
}

/// 判断路径是否位于 `\Microsoft\WindowsApps\` 下的微软商店 Python 执行别名路径。
fn is_windows_store_python_alias_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let mut segments = raw
        .split(['\\', '/'])
        .filter(|segment| !segment.is_empty() && *segment != ".");

    let Some(file_name) = segments.next_back() else {
        return false;
    };

    if !file_name.eq_ignore_ascii_case("python.exe")
        && !file_name.eq_ignore_ascii_case("python3.exe")
    {
        return false;
    }

    let Some(parent_dir) = segments.next_back() else {
        return false;
    };

    let Some(grandparent_dir) = segments.next_back() else {
        return false;
    };

    parent_dir.eq_ignore_ascii_case("windowsapps")
        && grandparent_dir.eq_ignore_ascii_case("microsoft")
}

/// 判断候选路径是否为微软商店 `WindowsApps\python*.exe` 空壳执行别名桩（0 字节文件或重解析点别名）。
fn is_windows_store_python_stub(path: &Path) -> bool {
    if !is_windows_store_python_alias_path(path) {
        return false;
    }

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;

                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

                meta.len() == 0 || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            }

            #[cfg(not(windows))]
            {
                meta.len() == 0
            }
        }

        // 纯内存路由测试中无真实磁盘文件，命中 `\Microsoft\WindowsApps\python*.exe` 按空壳桩跳过。
        Err(_) => true,
    }
}

/// 默认本机可执行文件判定（Unix 检查可执行位，Windows 检查普通文件存在）。
fn is_host_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        metadata.is_file() && (metadata.permissions().mode() & 0o111) != 0
    }

    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}
