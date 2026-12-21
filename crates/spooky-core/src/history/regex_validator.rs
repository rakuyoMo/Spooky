//! 无外部依赖的纯 Rust POSIX BRE / ERE 语法校验器，对齐 Git 的正则编译规则。

/// POSIX 标准允许的 12 个字符类名。
const POSIX_CHAR_CLASSES: [&str; 12] = [
    "alnum", "alpha", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space",
    "upper", "xdigit",
];

/// 按 Git 使用的 POSIX 基本正则（BRE）或扩展正则（ERE）规则校验模式能否编译。
pub fn accepts_posix_regex(pattern: &str, extended: bool) -> bool {
    let chars: Vec<char> = pattern.chars().collect();

    if extended {
        validate_ere(&chars)
    } else {
        validate_bre(&chars)
    }
}

/// 方括号表达式内部刚消费的条目种类，用于判定范围与链式范围合法性。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BracketItem {
    /// 普通字符，可作为字符范围起点。
    Char(char),

    /// 已完成的字符范围，不能再作为下一段范围的起点。
    Range,

    /// 字符类、排序元素或等价类，不能参与范围两端。
    Class,
}

/// BRE 扫描状态：记录前一个语法元素类型，判定 `*` 与 `\{...\}` 是否合法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrevBre {
    /// 模式开头或 `\(` 之后，紧跟的 `*` 视为字面量。
    StartOfUnit,

    /// 锚点 `^` 紧跟在开头或 `\(` 之后，以及词边界 `[[:<:]]` / `[[:>:]]` 之后：其后的 `*` 视为字面量，而 `\{...\}` 拒绝。
    CaretAtStart,

    /// 普通原子（字面字符、`.`、`[...]`、`\)`、反向引用等），可接受量词。
    Atom,

    /// 量词之后，禁止再叠放 `*` 或 `\{...\}`。
    Quantifier,
}

/// ERE 扫描状态：记录前一个语法元素类型，判定量词与空分支是否合法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrevEre {
    /// 模式开头或 `(` 之后。
    Start,

    /// 分支符 `|` 之后，右侧不得为空。
    Pipe,

    /// 锚点 `^`、`$` 或词边界 `[[:<:]]` / `[[:>:]]` 之后，不得直接跟量词。
    Anchor,

    /// 普通原子，可接受 `*`、`+`、`?` 与 `{m,n}`。
    Atom,

    /// 量词之后，禁止连续量词。
    Quantifier,
}

/// 按 POSIX BRE 规则校验字符切片。
fn validate_bre(chars: &[char]) -> bool {
    let mut pos = 0usize;
    let mut prev = PrevBre::StartOfUnit;
    let mut group_counter: u32 = 0;
    let mut open_groups: Vec<u32> = Vec::new();
    let mut closed_groups: [bool; 10] = [false; 10];

    while pos < chars.len() {
        let ch = chars[pos];

        match ch {
            '[' => {
                if consume_word_boundary(chars, &mut pos) {
                    // macOS BRE 中词边界之后的 `*` 视作字面量，而 `\{...\}` 会因缺少操作数被拒绝，与 `CaretAtStart` 一致。
                    prev = PrevBre::CaretAtStart;
                    continue;
                }

                if !parse_bracket(chars, &mut pos) {
                    return false;
                }

                prev = PrevBre::Atom;
            }

            '\\' => {
                if !step_bre_escape(
                    chars,
                    &mut pos,
                    &mut prev,
                    &mut group_counter,
                    &mut open_groups,
                    &mut closed_groups,
                ) {
                    return false;
                }
            }

            '^' => {
                prev = if prev == PrevBre::StartOfUnit {
                    PrevBre::CaretAtStart
                } else {
                    PrevBre::Atom
                };
                pos += 1;
            }

            '*' => {
                // 开头、`^` 后与 `\(` 后的 `*` 为字面量，仅紧跟量词时拒绝。
                match prev {
                    PrevBre::StartOfUnit | PrevBre::CaretAtStart | PrevBre::Atom => {
                        prev = if prev == PrevBre::Atom {
                            PrevBre::Quantifier
                        } else {
                            PrevBre::Atom
                        };
                    }

                    PrevBre::Quantifier => return false,
                }

                pos += 1;
            }

            _ => {
                prev = PrevBre::Atom;
                pos += 1;
            }
        }
    }

    open_groups.is_empty()
}

/// 处理 BRE 中反斜杠开头的转义序列、分组、反向引用与区间量词。
fn step_bre_escape(
    chars: &[char],
    pos: &mut usize,
    prev: &mut PrevBre,
    group_counter: &mut u32,
    open_groups: &mut Vec<u32>,
    closed_groups: &mut [bool; 10],
) -> bool {
    // 末尾孤立 `\` 始终拒绝。
    if *pos + 1 >= chars.len() {
        return false;
    }

    let next = chars[*pos + 1];

    match next {
        '(' => {
            *group_counter += 1;
            open_groups.push(*group_counter);
            *prev = PrevBre::StartOfUnit;
            *pos += 2;
            true
        }

        ')' => {
            let Some(closed_id) = open_groups.pop() else {
                return false;
            };

            if let Ok(index) = usize::try_from(closed_id)
                && index <= 9
            {
                closed_groups[index] = true;
            }

            *prev = PrevBre::Atom;
            *pos += 2;
            true
        }

        '1'..='9' => {
            let index = (next as u8 - b'0') as usize;

            if !closed_groups[index] {
                return false;
            }

            *prev = PrevBre::Atom;
            *pos += 2;
            true
        }

        '{' => {
            if *prev != PrevBre::Atom {
                return false;
            }

            *pos += 2;

            if !parse_interval(chars, pos, true) {
                return false;
            }

            *prev = PrevBre::Quantifier;
            true
        }

        _ => {
            *prev = PrevBre::Atom;
            *pos += 2;
            true
        }
    }
}

/// 按 POSIX ERE 规则校验字符切片。
fn validate_ere(chars: &[char]) -> bool {
    let mut pos = 0usize;
    let mut prev = PrevEre::Start;
    let mut open_parens: usize = 0;

    while pos < chars.len() {
        let ch = chars[pos];

        match ch {
            '[' => {
                if consume_word_boundary(chars, &mut pos) {
                    prev = PrevEre::Anchor;
                    continue;
                }

                if !parse_bracket(chars, &mut pos) {
                    return false;
                }

                prev = PrevEre::Atom;
            }

            '\\' => {
                if pos + 1 >= chars.len() {
                    return false;
                }

                prev = PrevEre::Atom;
                pos += 2;
            }

            '(' => {
                open_parens += 1;
                prev = PrevEre::Start;
                pos += 1;
            }

            ')' => {
                if prev == PrevEre::Pipe {
                    return false;
                }

                open_parens = open_parens.saturating_sub(1);

                prev = PrevEre::Atom;
                pos += 1;
            }

            '|' => {
                if matches!(prev, PrevEre::Start | PrevEre::Pipe) {
                    return false;
                }

                prev = PrevEre::Pipe;
                pos += 1;
            }

            '^' | '$' => {
                prev = PrevEre::Anchor;
                pos += 1;
            }

            '*' | '+' | '?' => {
                if prev != PrevEre::Atom {
                    return false;
                }

                prev = PrevEre::Quantifier;
                pos += 1;
            }

            '{' => {
                // `{` 后紧跟 ASCII 数字时按严格边界量词校验，否则视作字面 `{`。
                let starts_interval = chars.get(pos + 1).is_some_and(char::is_ascii_digit);

                if starts_interval {
                    if prev != PrevEre::Atom {
                        return false;
                    }

                    pos += 1;

                    if !parse_interval(chars, &mut pos, false) {
                        return false;
                    }

                    prev = PrevEre::Quantifier;
                } else {
                    prev = PrevEre::Atom;
                    pos += 1;
                }
            }

            _ => {
                prev = PrevEre::Atom;
                pos += 1;
            }
        }
    }

    open_parens == 0 && prev != PrevEre::Pipe
}

/// 仅识别精确的独立 7 字符 POSIX / BSD 词边界断言 `[[:<:]]` 与 `[[:>:]]`。
fn consume_word_boundary(chars: &[char], pos: &mut usize) -> bool {
    const WORD_BOUNDARY_LEN: usize = 7;
    let Some(slice) = chars.get(*pos..*pos + WORD_BOUNDARY_LEN) else {
        return false;
    };

    if matches!(
        slice,
        ['[', '[', ':', '<', ':', ']', ']'] | ['[', '[', ':', '>', ':', ']', ']']
    ) {
        *pos += WORD_BOUNDARY_LEN;
        return true;
    }

    false
}

/// 校验方括号表达式 `[...]`，支持取反、首字符字面 `]`、POSIX 字符类与字符范围。
fn parse_bracket(chars: &[char], pos: &mut usize) -> bool {
    *pos += 1;

    if *pos < chars.len() && chars[*pos] == '^' {
        *pos += 1;
    }

    let mut last_item: Option<BracketItem> = None;

    // 紧跟在 `[` 或 `[^` 后的 `]` 按 POSIX 规则视为字面字符，不关闭表达式。
    if *pos < chars.len() && chars[*pos] == ']' {
        last_item = Some(BracketItem::Char(']'));
        *pos += 1;
    }

    while *pos < chars.len() {
        let ch = chars[*pos];

        if ch == ']' {
            *pos += 1;
            return true;
        }

        if ch == '[' && matches!(chars.get(*pos + 1), Some(':' | '.' | '=')) {
            if !parse_bracket_special(chars, pos) {
                return false;
            }

            last_item = Some(BracketItem::Class);
            continue;
        }

        if ch == '-' {
            let at_end = chars.get(*pos + 1) == Some(&']');

            if last_item.is_none() || at_end {
                last_item = Some(BracketItem::Char('-'));
                *pos += 1;
                continue;
            }

            let Some(BracketItem::Char(start)) = last_item else {
                return false;
            };

            *pos += 1;

            if *pos >= chars.len() {
                return false;
            }

            // 字符类、排序元素与等价类不能充当范围终点。
            if chars[*pos] == '[' && matches!(chars.get(*pos + 1), Some(':' | '.' | '=')) {
                return false;
            }

            let end = chars[*pos];

            if start > end {
                return false;
            }

            *pos += 1;
            last_item = Some(BracketItem::Range);
            continue;
        }

        last_item = Some(BracketItem::Char(ch));
        *pos += 1;
    }

    false
}

/// 校验方括号内部的 `[:class:]`、`[.x.]` 或 `[=x=]` 构造。
fn parse_bracket_special(chars: &[char], pos: &mut usize) -> bool {
    let delim = chars[*pos + 1];
    let content_start = *pos + 2;
    let mut cursor = content_start;

    while cursor + 1 < chars.len() {
        if chars[cursor] == delim && chars[cursor + 1] == ']' {
            let inner: String = chars[content_start..cursor].iter().collect();

            if inner.is_empty() {
                return false;
            }

            if delim == ':' && !POSIX_CHAR_CLASSES.contains(&inner.as_str()) {
                return false;
            }

            *pos = cursor + 2;
            return true;
        }

        cursor += 1;
    }

    false
}

/// 校验区间量词 `{m}`、`{m,}` 或 `{m,n}`；`escaped_close` 为 `true` 时要求 `\}` 闭合。
fn parse_interval(chars: &[char], pos: &mut usize, escaped_close: bool) -> bool {
    let Some(min_count) = parse_bound_number(chars, pos) else {
        return false;
    };

    if min_count > 255 {
        return false;
    }

    if *pos < chars.len() && chars[*pos] == ',' {
        *pos += 1;

        if consume_interval_close(chars, pos, escaped_close) {
            return true;
        }

        let Some(max_count) = parse_bound_number(chars, pos) else {
            return false;
        };

        if max_count > 255 || min_count > max_count {
            return false;
        }

        return consume_interval_close(chars, pos, escaped_close);
    }

    consume_interval_close(chars, pos, escaped_close)
}

/// 从当前位置解析一段非空十进制无符号整数，溢出时返回 `None`。
fn parse_bound_number(chars: &[char], pos: &mut usize) -> Option<u32> {
    let start = *pos;

    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        *pos += 1;
    }

    if *pos == start {
        return None;
    }

    let digits: String = chars[start..*pos].iter().collect();
    digits.parse::<u32>().ok()
}

/// 消费区间量词的闭合符号（BRE 为 `\}`，ERE 为 `}`）。
fn consume_interval_close(chars: &[char], pos: &mut usize, escaped_close: bool) -> bool {
    if escaped_close {
        if *pos + 1 < chars.len() && chars[*pos] == '\\' && chars[*pos + 1] == '}' {
            *pos += 2;
            return true;
        }

        return false;
    }

    if *pos < chars.len() && chars[*pos] == '}' {
        *pos += 1;
        return true;
    }

    false
}
