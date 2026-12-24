//! TextMate / Sublime 作用域栈分类器与线程局部无锁作用域缓存。

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use syntect::parsing::{Scope, ScopeStack};

use super::scope_rules::SCOPE_RULE_GROUPS;
use super::style::SyntaxStyle;

/// 单个 `syntect::parsing::Scope` 分类结果的紧凑缓存条目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScopeInfo {
    /// 该作用域本身代表的语义动作。
    kind: ScopeKind,

    /// 紧凑位掩码，记录作用域的上下文化属性。
    flags: u16,
}

/// 源码根作用域标记，用于重置 XML / HTML 标签上下文。
const FLAG_SOURCE_ROOT: u16 = 1 << 0;

/// XML / HTML 标签上下文作用域标记。
const FLAG_META_TAG: u16 = 1 << 1;

/// 字符串插值外层作用域标记。
const FLAG_META_INTERPOLATION: u16 = 1 << 2;

/// 嵌入式代码或表达式作用域标记。
const FLAG_META_EMBEDDED_OR_EXPR: u16 = 1 << 3;

/// 字符串上下文作用域标记。
const FLAG_STRING_CONTEXT: u16 = 1 << 4;

/// 变量作用域标记，用于判定前缀标点归属。
const FLAG_VARIABLE: u16 = 1 << 5;

/// 语言内置常量字面量作用域标记。
const FLAG_LITERAL: u16 = 1 << 6;

/// 非法语法节点作用域标记（`invalid.illegal`）。
const FLAG_INVALID_ILLEGAL: u16 = 1 << 7;

/// 单个作用域对当前有效样式的贡献方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    /// 无直接样式，仅提供结构上下文。
    None,

    /// 固定映射为指定语义样式。
    Fixed(SyntaxStyle),

    /// 字符串作用域：直接位于 XML / HTML 标签内时映射为 `AttributeValue`，否则为 `String`。
    StringLiteral,

    /// 继承外层已解析样式（用于引号与转义字符）。
    InheritOuter,

    /// 继承外层 `variable.*` 样式（用于 `$` 等变量前缀标点）。
    InheritVariable,
}

/// 面向 `Scope` 紧凑键值的轻量 FxHash 哈希器，避免默认 SipHash 开销。
#[derive(Default)]
struct ScopeHasher(u64);

impl Hasher for ScopeHasher {
    /// 返回当前累积的 64 位哈希值。
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    /// 逐字节混入 FxHash 状态。
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    /// 直接混入 64 位整数键值。
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    /// 拆分为高低两个 64 位整数混入哈希状态。
    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.write_u64(i as u64);
        self.write_u64((i >> 64) as u64);
    }
}

/// 线程局部 `Scope` 分类结果哈希映射类型别名。
type ScopeCacheMap = HashMap<Scope, ScopeInfo, BuildHasherDefault<ScopeHasher>>;

thread_local! {
    /// 线程局部无锁作用域分类缓存：彻底消除多线程并行着色时的跨核 `RwLock` 缓存行争用。
    static LOCAL_SCOPE_CACHE: RefCell<ScopeCacheMap> = RefCell::new(ScopeCacheMap::default());
}

/// 查询或分类单个 `syntect::parsing::Scope`，命中线程局部缓存时零锁直接返回。
#[inline]
fn scope_info_in(map: &mut ScopeCacheMap, scope: Scope) -> ScopeInfo {
    if let Some(&info) = map.get(&scope) {
        return info;
    }

    let raw = scope.build_string();
    let info = classify_scope_str(&raw);
    map.insert(scope, info);
    info
}

/// 判断单个作用域是否标记为 `invalid.illegal`。
#[inline]
pub(crate) fn scope_is_invalid_illegal(scope: Scope) -> bool {
    LOCAL_SCOPE_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        (scope_info_in(&mut map, scope).flags & FLAG_INVALID_ILLEGAL) != 0
    })
}

/// 自外向内解析 `ScopeStack`，返回该栈顶 token 的最终语义样式。
pub(crate) fn classify_scope_stack(stack: &ScopeStack) -> Option<SyntaxStyle> {
    LOCAL_SCOPE_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        let mut current: Option<SyntaxStyle> = None;
        let mut in_xml_tag_context = false;
        let mut in_string = false;
        let mut in_interpolation = false;
        let mut in_variable = false;
        let mut in_literal = false;

        for &scope in &stack.scopes {
            let info = scope_info_in(&mut map, scope);
            let flags = info.flags;

            if (flags & FLAG_SOURCE_ROOT) != 0 {
                in_xml_tag_context = false;
            }

            if (flags & FLAG_META_TAG) != 0 {
                in_xml_tag_context = true;
            }

            if (flags & FLAG_STRING_CONTEXT) != 0 {
                in_string = true;
            }

            if (flags & FLAG_VARIABLE) != 0 {
                in_variable = true;
            }

            if (flags & FLAG_LITERAL) != 0 {
                in_literal = true;
            }

            if (flags & FLAG_META_INTERPOLATION) != 0
                || (in_string && (flags & FLAG_META_EMBEDDED_OR_EXPR) != 0)
            {
                in_interpolation = true;
                current = Some(SyntaxStyle::Interpolation);
                continue;
            }

            match info.kind {
                ScopeKind::None => {}
                ScopeKind::InheritOuter => {
                    if current.is_none() && in_string {
                        current = Some(if in_xml_tag_context {
                            SyntaxStyle::AttributeValue
                        } else {
                            SyntaxStyle::String
                        });
                    }
                }
                ScopeKind::InheritVariable => {
                    if !in_variable && current.is_none() {
                        current = Some(SyntaxStyle::Identifier);
                    }
                }
                ScopeKind::StringLiteral => {
                    current = Some(if in_xml_tag_context {
                        SyntaxStyle::AttributeValue
                    } else {
                        SyntaxStyle::String
                    });
                }
                ScopeKind::Fixed(style) => {
                    let resolved = if style == SyntaxStyle::Keyword
                        && (in_literal || current == Some(SyntaxStyle::Literal))
                    {
                        SyntaxStyle::Literal
                    } else if style == SyntaxStyle::Identifier && in_interpolation {
                        SyntaxStyle::Interpolation
                    } else {
                        style
                    };

                    current = Some(resolved);
                }
            }
        }

        current
    })
}

/// 将点分隔的作用域字符串分类为 `ScopeInfo`。
fn classify_scope_str(raw: &str) -> ScopeInfo {
    let lower = raw.to_ascii_lowercase();
    let s = lower.as_str();
    let mut flags = 0u16;

    if starts_with_scope(s, "source") {
        flags |= FLAG_SOURCE_ROOT;
    }

    if starts_with_scope(s, "meta.tag")
        && !starts_with_scope(s, "meta.tag.jsdoc")
        && !starts_with_scope(s, "meta.tag.section")
    {
        flags |= FLAG_META_TAG;
    }

    if starts_with_scope(s, "meta.interpolation") {
        flags |= FLAG_META_INTERPOLATION;
    }

    if starts_with_scope(s, "meta.embedded") || starts_with_scope(s, "meta.expression") {
        flags |= FLAG_META_EMBEDDED_OR_EXPR;
    }

    if starts_with_scope(s, "string")
        || starts_with_scope(s, "meta.string")
        || starts_with_scope(s, "meta.literal.string")
    {
        flags |= FLAG_STRING_CONTEXT;
    }

    if starts_with_scope(s, "variable") {
        flags |= FLAG_VARIABLE;
    }

    if starts_with_scope(s, "constant.language") {
        flags |= FLAG_LITERAL;
    }

    if starts_with_scope(s, "invalid.illegal") {
        flags |= FLAG_INVALID_ILLEGAL;
    }

    let kind = classify_scope_kind(s);
    ScopeInfo { kind, flags }
}

/// 根据单个小写作用域字符串决定其样式贡献规则。
fn classify_scope_kind(s: &str) -> ScopeKind {
    if matches_any(
        s,
        &["punctuation.definition.string", "constant.character.escape"],
    ) {
        return ScopeKind::InheritOuter;
    }

    if starts_with_scope(s, "punctuation.definition.variable") {
        return ScopeKind::InheritVariable;
    }

    for &group in SCOPE_RULE_GROUPS {
        for &(prefixes, style) in group {
            if matches_any(s, prefixes) {
                return ScopeKind::Fixed(style);
            }
        }
    }

    if starts_with_scope(s, "string") {
        return ScopeKind::StringLiteral;
    }

    ScopeKind::None
}

/// 判断作用域 `scope` 是否精确等于或前缀匹配 `prefix`（按 `.` 边界对齐）。
#[inline]
fn starts_with_scope(scope: &str, prefix: &str) -> bool {
    scope == prefix
        || (scope.len() > prefix.len()
            && scope.starts_with(prefix)
            && scope.as_bytes()[prefix.len()] == b'.')
}

/// 判断字符串是否以表内任意一个作用域前缀开头。
#[inline]
fn matches_any(scope: &str, prefixes: &[&str]) -> bool {
    prefixes
        .iter()
        .any(|prefix| starts_with_scope(scope, prefix))
}
