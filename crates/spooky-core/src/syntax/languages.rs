//! 语言注册表、别名归一化、路径识别与 `#!` 解释器探测。

use std::collections::HashMap;
use std::sync::OnceLock;

use syntect::parsing::{SyntaxReference, SyntaxSet};

use super::aliases::{
    ALIAS_TABLE, BLOCKED_EXTENSION_ALIASES, FILE_NAMES, PRIORITY_EXTENSIONS, UNSUPPORTED_EXTENSIONS,
};
use super::detect;

/// 纯文本语言规范名。
pub const PLAINTEXT_LANGUAGE: &str = "plaintext";

/// 扩展名未知时允许按内容自动识别的最大字符数（按 `char` 计数）。
pub const UNKNOWN_FILE_LIMIT: usize = 20_000;

/// 路径语言识别结果；区分明确纯文本与需要按内容探测的未知类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathLanguage {
    /// 命中已知语法的规范语言名。
    Language(String),

    /// 明确对应纯文本，不再触发内容自动识别。
    Plaintext,

    /// 文件名与扩展名均无法识别。
    Unknown,
}

/// 封装 `two-face` 语法集与大小写无关查找索引的全局只读注册表。
pub(crate) struct LanguageRegistry {
    /// 内置全部 `.sublime-syntax` 语法集合。
    syntax_set: SyntaxSet,

    /// 小写语法规范名到 `syntaxes()` 下标的映射。
    canonical_names: HashMap<String, usize>,

    /// 小写扩展名到 `syntaxes()` 下标的映射。
    extension_map: HashMap<String, usize>,

    /// 小写别名到规范语法名的 O(1) 查找表。
    alias_map: HashMap<&'static str, &'static str>,
}

/// 全局共享语言注册表单例。
static REGISTRY: OnceLock<LanguageRegistry> = OnceLock::new();

impl LanguageRegistry {
    /// 获取或惰性初始化全局语言注册表。
    pub(crate) fn global() -> &'static Self {
        REGISTRY.get_or_init(Self::build)
    }

    /// 访问底层 `SyntaxSet`。
    pub(crate) fn syntax_set(&self) -> &SyntaxSet {
        &self.syntax_set
    }

    /// 按规范名或别名查找对应的 `SyntaxReference`（纯文本返回 `None`）。
    pub(crate) fn syntax_for_language(&self, name: &str) -> Option<&SyntaxReference> {
        let canonical = self.language_named(name)?;

        if canonical == PLAINTEXT_LANGUAGE {
            return None;
        }

        self.syntax_set.find_syntax_by_name(&canonical)
    }

    /// 不区分大小写地查找规范语言名；纯文本统一返回 `"plaintext"`。
    pub(crate) fn language_named(&self, name: &str) -> Option<String> {
        let key = name.trim().to_ascii_lowercase();

        if key.is_empty() {
            return None;
        }

        if matches!(
            key.as_str(),
            "plaintext" | "text" | "txt" | "plain" | "plain text"
        ) {
            return Some(PLAINTEXT_LANGUAGE.to_owned());
        }

        if let Some(&target) = self.alias_map.get(key.as_str()) {
            if target == PLAINTEXT_LANGUAGE {
                return Some(PLAINTEXT_LANGUAGE.to_owned());
            }

            if let Some(&idx) = self.canonical_names.get(&target.to_ascii_lowercase()) {
                return Some(self.syntax_set.syntaxes()[idx].name.clone());
            }
        }

        if let Some(&idx) = self.canonical_names.get(&key) {
            return Some(self.syntax_set.syntaxes()[idx].name.clone());
        }

        if !BLOCKED_EXTENSION_ALIASES.contains(&key.as_str())
            && let Some(&idx) = self.extension_map.get(&key)
        {
            return Some(self.syntax_set.syntaxes()[idx].name.clone());
        }

        None
    }

    /// 从 `two_face::syntax::extra_no_newlines()` 构建快速查找表。
    fn build() -> Self {
        let syntax_set = two_face::syntax::extra_no_newlines();
        let mut canonical_names = HashMap::new();
        let mut extension_map = HashMap::new();

        for (idx, syntax) in syntax_set.syntaxes().iter().enumerate() {
            if syntax.hidden {
                continue;
            }

            canonical_names
                .entry(syntax.name.to_ascii_lowercase())
                .or_insert(idx);

            for ext in &syntax.file_extensions {
                let lower = ext.to_ascii_lowercase();

                if !lower.is_empty() {
                    extension_map.entry(lower).or_insert(idx);
                }
            }
        }

        let alias_map: HashMap<&'static str, &'static str> = ALIAS_TABLE.iter().copied().collect();

        Self {
            syntax_set,
            canonical_names,
            extension_map,
            alias_map,
        }
    }
}

/// 不区分大小写地将语言名或别名归一化为规范语言名。
pub fn language_named(name: &str) -> Option<String> {
    LanguageRegistry::global().language_named(name)
}

/// 解析首行 `#!` 解释器并返回规范语言名。
pub fn interpreter_language(content: &str) -> Option<String> {
    detect::interpreter_language(LanguageRegistry::global(), content)
}

/// 依据文本内容自动识别语言；无明显语法特征时返回 `None`。
pub fn detect_language(content: &str) -> Option<String> {
    detect::detect_language_with_registry(LanguageRegistry::global(), content)
}

/// 依次按完整文件名、`.h` 头文件标记、优先扩展名表与注册表别名识别路径语言。
pub fn path_language(path: &str, content: Option<&str>) -> PathLanguage {
    let registry = LanguageRegistry::global();
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);

    if let Some(&(_, alias)) = FILE_NAMES.iter().find(|&&(file, _)| file == name)
        && let Some(lang) = registry.language_named(alias)
    {
        return PathLanguage::Language(lang);
    }

    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();

    // `.h` 文件中的 Objective-C 标记不受未知文件长度上限限制
    if ext == "h" {
        let markers = [
            "#import",
            "@class",
            "@interface",
            "@protocol",
            "@import",
            "@\"",
        ];
        let is_objc = content.is_some_and(|text| markers.iter().any(|m| text.contains(m)));
        let target = if is_objc { "objectivec" } else { "cpp" };

        if let Some(lang) = registry.language_named(target) {
            return PathLanguage::Language(lang);
        }
    }

    if ext.is_empty() || UNSUPPORTED_EXTENSIONS.contains(&ext.as_str()) {
        return PathLanguage::Unknown;
    }

    if let Some(&(_, alias)) = PRIORITY_EXTENSIONS.iter().find(|&&(e, _)| e == ext)
        && let Some(lang) = registry.language_named(alias)
    {
        return if lang == PLAINTEXT_LANGUAGE {
            PathLanguage::Plaintext
        } else {
            PathLanguage::Language(lang)
        };
    }

    match registry.language_named(&ext) {
        Some(lang) if lang == PLAINTEXT_LANGUAGE => PathLanguage::Plaintext,
        Some(lang) => PathLanguage::Language(lang),
        None => PathLanguage::Unknown,
    }
}

/// 综合路径与可选内容识别文件语言；纯文本或无法识别时返回 `None`。
pub fn language_for_path(path: &str, content: Option<&str>) -> Option<String> {
    match path_language(path, content) {
        PathLanguage::Language(lang) => Some(lang),
        PathLanguage::Plaintext => None,
        PathLanguage::Unknown => {
            let text = content?;

            if text.chars().count() > UNKNOWN_FILE_LIMIT {
                return None;
            }

            detect_language(text)
        }
    }
}

/// 判断给定 Diff 的两侧路径在非二进制前提下是否值得着色。
pub fn may_color_diff(is_binary: bool, old_path: &str, new_path: &str) -> bool {
    if is_binary {
        return false;
    }

    path_language(new_path, None) != PathLanguage::Plaintext
        || path_language(old_path, None) != PathLanguage::Plaintext
}
