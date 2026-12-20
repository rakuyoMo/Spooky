//! Git 与 `git-svn` 克隆进度解析器：零正则手写高性能字节切片与按行解析。

/// 克隆过程经过的阶段；含子模块时各 Git 阶段会按子模块依次重走一遍。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloneProgressPhase {
    /// 远端列举要发送的对象，仅包含数量。
    Enumerating,

    /// 远端清点对象。
    Counting,

    /// 远端压缩对象。
    Compressing,

    /// 接收对象数据包。
    Receiving,

    /// 解析增量链。
    Resolving,

    /// 检出文件到工作区（`Updating files`）。
    CheckingOut,

    /// Git LFS 下载并替换大文件内容。
    Filtering,

    /// `git-svn` 已导入的最新 SVN 修订号。
    SvnRevision,
}

impl CloneProgressPhase {
    /// 返回与领域层 `CloneProgress.Phase` 对齐的原始标题文本。
    pub fn title(self) -> &'static str {
        match self {
            Self::Enumerating => "Enumerating objects",
            Self::Counting => "Counting objects",
            Self::Compressing => "Compressing objects",
            Self::Receiving => "Receiving objects",
            Self::Resolving => "Resolving deltas",
            Self::CheckingOut => "Updating files",
            Self::Filtering => "Filtering content",
            Self::SvnRevision => "SVN revision",
        }
    }

    /// 按 Git 标准错误输出的阶段标题匹配 7 个已知 Git 克隆阶段。
    fn from_git_title(title: &str) -> Option<Self> {
        match title {
            "Enumerating objects" => Some(Self::Enumerating),
            "Counting objects" => Some(Self::Counting),
            "Compressing objects" => Some(Self::Compressing),
            "Receiving objects" => Some(Self::Receiving),
            "Resolving deltas" => Some(Self::Resolving),
            "Updating files" => Some(Self::CheckingOut),
            "Filtering content" => Some(Self::Filtering),
            _ => None,
        }
    }
}

/// 克隆实时进度快照：包含阶段、百分比（可选）、已完成数量与总数（可选）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CloneProgress {
    /// 当前阶段。
    pub phase: CloneProgressPhase,

    /// 阶段内百分比（`0–100`）；仅报数量的阶段为 `None`。
    pub percent: Option<u32>,

    /// 当前已完成的对象数或修订号。
    pub completed: u64,

    /// 阶段对象总数；仅报数量的阶段为 `None`。
    pub total: Option<u64>,
}

impl CloneProgress {
    /// 返回 `0.0–1.0` 之间的完成比例；无百分比时返回 `None`。
    pub fn fraction(&self) -> Option<f64> {
        self.percent.map(|value| f64::from(value.min(100)) / 100.0)
    }
}

/// 跨流式输出块边界的进度行解析器：按 `\r` 与 `\n` 切行并保留半行残片到下一块。
#[derive(Debug, Default)]
pub struct CloneProgressParser {
    /// 尚未遇到行尾字符 `\r` 或 `\n` 的字节缓冲区。
    pending: Vec<u8>,
}

impl CloneProgressParser {
    /// 创建空的进度解析器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一块输出字节，返回本块内最新解析出的一条完整 `CloneProgress`。
    pub fn receive(&mut self, data: &[u8]) -> Option<CloneProgress> {
        self.pending.extend_from_slice(data);

        let mut latest = None;

        while let Some(end) = self
            .pending
            .iter()
            .position(|&byte| byte == b'\r' || byte == b'\n')
        {
            let line = String::from_utf8_lossy(&self.pending[..end]).into_owned();
            self.pending.drain(..=end);

            if let Some(progress) = Self::parse_line(&line) {
                latest = Some(progress);
            }
        }

        latest
    }

    /// 解析单行完整文本；不是已知阶段或格式不符时返回 `None`。
    pub fn parse_line(line: &str) -> Option<CloneProgress> {
        if let Some(svn) = parse_svn_revision_line(line) {
            return Some(svn);
        }

        parse_git_progress_line(line)
    }
}

/// 解析 `git-svn` 输出的 `r<digits> = <hex> (` 修订行。
fn parse_svn_revision_line(line: &str) -> Option<CloneProgress> {
    let rest = line.strip_prefix('r')?;
    let (digits, after_digits) = take_ascii_digits(rest)?;
    let revision: u64 = digits.parse().ok()?;
    let after_eq = after_digits.strip_prefix(" = ")?;
    let (hex_digits, after_hex) = take_lowercase_hex(after_eq)?;

    if hex_digits.is_empty() || !after_hex.starts_with(" (") {
        return None;
    }

    Some(CloneProgress {
        phase: CloneProgressPhase::SvnRevision,
        percent: None,
        completed: revision,
        total: None,
    })
}

/// 解析可选 `"remote: "` 前缀的 Git 进度行。
fn parse_git_progress_line(line: &str) -> Option<CloneProgress> {
    let body = line.strip_prefix("remote: ").unwrap_or(line);
    let (title, after_colon) = body.split_once(':')?;
    let phase = CloneProgressPhase::from_git_title(title)?;

    if !after_colon.starts_with(' ') {
        return None;
    }

    let values = after_colon.trim_start_matches(' ');

    if let Some(progress) = parse_percent_progress(phase, values) {
        return Some(progress);
    }

    parse_count_progress(phase, values)
}

/// 解析 `<percent>% (<completed>/<total>)` 形式的带百分比进度值。
fn parse_percent_progress(phase: CloneProgressPhase, values: &str) -> Option<CloneProgress> {
    let (percent_digits, after_percent) = take_ascii_digits(values)?;
    let after_open = after_percent.strip_prefix("% (")?;
    let (completed_digits, after_completed) = take_ascii_digits(after_open)?;
    let after_slash = after_completed.strip_prefix('/')?;
    let (total_digits, after_total) = take_ascii_digits(after_slash)?;

    if !after_total.starts_with(')') {
        return None;
    }

    Some(CloneProgress {
        phase,
        percent: Some(percent_digits.parse().ok()?),
        completed: completed_digits.parse().ok()?,
        total: Some(total_digits.parse().ok()?),
    })
}

/// 解析 `<completed>` 后接 `','` 或行尾的纯数量进度值。
fn parse_count_progress(phase: CloneProgressPhase, values: &str) -> Option<CloneProgress> {
    let (completed_digits, remainder) = take_ascii_digits(values)?;

    if !remainder.is_empty() && !remainder.starts_with(',') {
        return None;
    }

    Some(CloneProgress {
        phase,
        percent: None,
        completed: completed_digits.parse().ok()?,
        total: None,
    })
}

/// 从字符串前缀提取 1 个以上连续 ASCII 数字。
fn take_ascii_digits(input: &str) -> Option<(&str, &str)> {
    let end = input
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(input.len());

    if end == 0 {
        return None;
    }

    Some(input.split_at(end))
}

/// 从字符串前缀提取 1 个以上连续小写十六进制字符（`0–9` / `a–f`）。
fn take_lowercase_hex(input: &str) -> Option<(&str, &str)> {
    let end = input
        .bytes()
        .position(|byte| !matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        .unwrap_or(input.len());

    if end == 0 {
        return None;
    }

    Some(input.split_at(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_percent_count_and_svn_lines_and_rejects_unknown_lines() {
        assert_eq!(
            CloneProgressParser::parse_line(
                "Receiving objects:  45% (555/1234), 1.20 MiB | 2.30 MiB/s"
            ),
            Some(CloneProgress {
                phase: CloneProgressPhase::Receiving,
                percent: Some(45),
                completed: 555,
                total: Some(1234),
            })
        );

        assert_eq!(
            CloneProgressParser::parse_line("remote: Enumerating objects: 1234, done.        "),
            Some(CloneProgress {
                phase: CloneProgressPhase::Enumerating,
                percent: None,
                completed: 1234,
                total: None,
            })
        );

        assert_eq!(
            CloneProgressParser::parse_line(
                "Filtering content: 100% (3/3), 1.10 MiB | 4.00 MiB/s, done."
            ),
            Some(CloneProgress {
                phase: CloneProgressPhase::Filtering,
                percent: Some(100),
                completed: 3,
                total: Some(3),
            })
        );

        assert_eq!(
            CloneProgressParser::parse_line("Updating files:  50% (1/2)")
                .map(|progress| progress.phase),
            Some(CloneProgressPhase::CheckingOut)
        );

        assert_eq!(
            CloneProgressParser::parse_line("r42 = 0123abcd (refs/remotes/git-svn)"),
            Some(CloneProgress {
                phase: CloneProgressPhase::SvnRevision,
                percent: None,
                completed: 42,
                total: None,
            })
        );

        assert_eq!(
            CloneProgressParser::parse_line("Cloning into '/tmp/clone'..."),
            None
        );
        assert_eq!(
            CloneProgressParser::parse_line("Checking connectivity: 12, done."),
            None
        );
        assert_eq!(
            CloneProgressParser::parse_line("Receiving objects: abc"),
            None
        );
        assert_eq!(
            CloneProgressParser::parse_line("fatal: repository '/tmp/missing' does not exist"),
            None
        );
    }

    #[test]
    fn parser_buffers_split_multibyte_utf8_and_waits_for_terminator() {
        let mut parser = CloneProgressParser::new();
        let text = "Cloning into '/tmp/仓库'...\nReceiving objects:  10% (1/10)\r".as_bytes();
        let split = text.iter().position(|&b| b == 0xE4).unwrap() + 1;

        assert_eq!(parser.receive(&text[..split]), None);
        assert_eq!(parser.receive(&text[split..text.len() - 3]), None);
        assert_eq!(
            parser
                .receive(&text[text.len() - 3..])
                .and_then(|p| p.percent),
            Some(10)
        );

        assert_eq!(parser.receive(b"Receiving objects:  20% (2/10)"), None);
        assert_eq!(parser.receive(b"\r").and_then(|p| p.percent), Some(20));
    }
}
