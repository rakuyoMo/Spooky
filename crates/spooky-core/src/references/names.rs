//! 引用名称的输入规范化、错误原因与 Git 校验。

use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

use crate::git::{GitCommandResult, GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::runtime::CancelToken;

use super::{ReferenceError, args};

/// 分支名被拒绝的原因，供界面提示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceNameProblem {
    /// 以 “-” 开头。
    LeadingHyphen,

    /// 含 Git 保留的字符。
    Character,

    /// 含 “..”、“//” 或 “@{”。
    Sequence,

    /// 以 “/” 开头或结尾，或以 “.” 结尾。
    Boundary,

    /// 某段以 “.” 开头或以 “.lock” 结尾。
    Component,

    /// 与 HEAD 或完整对象哈希混淆。
    Ambiguous,

    /// Git 拒绝了名称，且不属于以上各类。
    Other,
}

/// 清理输入时必然非法的字符，尾部约束仍交给 Git。
pub fn normalize_name(value: &str, branch: bool) -> String {
    let replaced = if branch { "~:?*[" } else { "" };
    let removed = if branch { "^\\" } else { "~^:?*[\\" };
    let leading = if branch { "/." } else { "-/." };
    let mut normalized = String::new();

    // 原表单的空白字符集还包含零宽空格；按 Unicode 标量处理并统一组合形式。
    for scalar in value.nfc() {
        if scalar.is_whitespace() || scalar == '\u{200b}' || replaced.contains(scalar) {
            normalized.push('-');
        } else if !is_control(scalar) && !removed.contains(scalar) {
            normalized.push(scalar);
        }
    }

    normalized = normalized.replace("@{", "");

    while normalized.contains("..") {
        normalized = normalized.replace("..", ".");
    }

    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }

    // 按字素识别开头，和输入框的字符串边界一致。
    let start = normalized
        .grapheme_indices(true)
        .find(|(_, grapheme)| grapheme.len() != 1 || !leading.contains(grapheme))
        .map_or(normalized.len(), |(index, _)| index);

    normalized = normalized[start..].replace("/.", "/");

    if branch {
        while normalized.ends_with(".lock") {
            normalized.truncate(normalized.len() - ".lock".len());
        }
    }

    normalized
}

/// 按 Git 的分支命名规则校验，拒绝把快捷写法或对象表达式当作名字。
pub async fn validate_branch(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if !is_plausible_name(name) {
        return Err(ReferenceError::InvalidName {
            name: name.to_owned(),
            problem: name_problem(name),
            output: None,
        });
    }

    if let Some(output) = rejected_format(runner, &["--branch", name], cancel).await? {
        return Err(ReferenceError::InvalidName {
            name: name.to_owned(),
            problem: name_problem(name).or(Some(ReferenceNameProblem::Other)),
            output: Some(output),
        });
    }

    Ok(())
}

/// 以完整引用名校验标签短名。
pub async fn validate_tag(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if !is_plausible_name(name)
        || rejected_format(runner, &[&format!("refs/tags/{name}")], cancel)
            .await?
            .is_some()
    {
        return Err(invalid_short_name(name));
    }

    Ok(())
}

/// 远端名会出现在 Git 命令行配置键里，所以额外拒绝 “=”。
pub async fn validate_remote(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if !is_plausible_name(name)
        || matches!(name, "." | "..")
        || name.contains('=')
        || rejected_format(runner, &[&format!("refs/remotes/{name}/test")], cancel)
            .await?
            .is_some()
    {
        return Err(invalid_short_name(name));
    }

    Ok(())
}

/// 校验 fetch 或 push refspec 的结构、通配符配对与两侧名称。
pub async fn validate_refspec(
    runner: &GitRunner,
    refspec: &str,
    push: bool,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let body = refspec.strip_prefix('+').unwrap_or(refspec);
    let (source, destination) = body.split_once(':').unwrap_or((body, ""));
    let filled = [source, destination]
        .into_iter()
        .filter(|side| !side.is_empty());

    // Push 允许空来源用来删引用，fetch 始终需要目标侧。
    let source_is_valid = !source.is_empty() || (push && !destination.is_empty());
    let destination_is_valid = push || !destination.is_empty();

    if !source_is_valid
        || !destination_is_valid
        || destination.contains(':')
        || (!source.is_empty()
            && !destination.is_empty()
            && source.matches('*').count() != destination.matches('*').count())
        || !filled
            .clone()
            .all(|side| side == "HEAD" || is_plausible_name(&side.replace('*', "x")))
    {
        return Err(ReferenceError::InvalidRefspec(refspec.to_owned()));
    }

    for side in filled {
        if rejected_format(
            runner,
            &["--allow-onelevel", "--refspec-pattern", side],
            cancel.clone(),
        )
        .await?
        .is_some()
        {
            return Err(ReferenceError::InvalidRefspec(refspec.to_owned()));
        }
    }

    Ok(())
}

/// 判断 Git 不接受的 ASCII 控制字符。
fn is_control(scalar: char) -> bool {
    scalar.is_ascii_control()
}

/// 在调用 Git 之前拒绝空名称、选项形式、控制字符与对象表达式。
fn is_plausible_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("@{")
        && name != "HEAD"
        && !name.chars().any(is_control)
        && !(matches!(name.len(), 40 | 64) && is_valid_object_id(name))
}

/// 依次按字符、序列、边界、组件和对象歧义说明名称被拒的原因。
fn name_problem(name: &str) -> Option<ReferenceNameProblem> {
    use ReferenceNameProblem::*;

    if name.is_empty() {
        None
    } else if name.starts_with('-') {
        Some(LeadingHyphen)
    } else if name
        .chars()
        .any(|scalar| is_control(scalar) || " ~^:?*[\\".contains(scalar))
    {
        Some(Character)
    } else if ["..", "//", "@{"]
        .iter()
        .any(|sequence| name.contains(sequence))
    {
        Some(Sequence)
    } else if name.starts_with('/') || name.ends_with(['/', '.']) {
        Some(Boundary)
    } else if name
        .split('/')
        .any(|component| component.starts_with('.') || component.ends_with(".lock"))
    {
        Some(Component)
    } else if !is_plausible_name(name) {
        Some(Ambiguous)
    } else {
        None
    }
}

/// 标签与远端错误共用短名，分支专有的附加信息留空。
fn invalid_short_name(name: &str) -> ReferenceError {
    ReferenceError::InvalidName {
        name: name.to_owned(),
        problem: None,
        output: None,
    }
}

/// Git 以 1 或 128 拒绝名称，保留原始结果给分支校验。
async fn rejected_format(
    runner: &GitRunner,
    arguments: &[&str],
    cancel: CancelToken,
) -> Result<Option<GitCommandResult>, ReferenceError> {
    let mut command = args(["check-ref-format"]);
    command.extend(arguments.iter().map(|value| (*value).to_owned()));

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1, 128],
        ..GitExecutionOptions::default()
    };

    let result = runner
        .execute(&command, None, &options, None, cancel)
        .await?;
    Ok((result.exit_code() != Some(0)).then_some(result))
}
