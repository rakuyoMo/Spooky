//! 文本区配色主题模型、内置预设资源、冲突改写与外观回退引擎。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use super::ports::{CoreEngineEvent, EngineEventBus, PersistencePort};
use super::wire::{atomic_write_file, generate_uuid_v4_upper, natural_cmp};

/// 内置标准主题 JSON 资源（浅色与深色默认主题及其他内置主题）。
const BUILTIN_THEMES_JSON: &str =
    include_str!("../../../../Sources/Spooky/Resources/BuiltinThemes.json");

/// 旧版默认主题 JSON 资源（用于在启动时退役或保留用户改过的旧 Default 主题）。
const LEGACY_BUILTIN_THEMES_JSON: &str =
    include_str!("../../../../Sources/Spooky/Resources/LegacyBuiltinThemes.json");

/// 解析缓存后的内置主题列表。
static BUILTIN_THEMES_CACHE: OnceLock<Vec<TextTheme>> = OnceLock::new();

/// 解析缓存后的旧版默认主题表（按 `"light"` / `"dark"` 分组）。
static LEGACY_THEMES_CACHE: OnceLock<BTreeMap<String, Vec<TextTheme>>> = OnceLock::new();

/// 副本名称格式化回调类型。
pub type CopyNameFormatter = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// 主题文件读写中需要单独提示或处理的失败原因，对齐 Swift `ThemeStoreError`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeStoreError {
    /// 文件不是可用的主题：无法解码，或缺少名称、标识与必需颜色。
    InvalidFile,

    /// 另一个主题已经使用该名称（按文件名不区分大小写比较）。
    NameInUse(String),

    /// 导入的目标位置已有同名主题文件，需要用户确认是否覆盖。
    FileExists(PathBuf),

    /// 底层文件系统读写失败。
    Io(String),
}

impl fmt::Display for ThemeStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFile => formatter.write_str("invalid theme file"),
            Self::NameInUse(name) => write!(formatter, "theme name already in use: {name}"),
            Self::FileExists(path) => write!(formatter, "theme file already exists: {path:?}"),
            Self::Io(message) => write!(formatter, "theme store I/O error: {message}"),
        }
    }
}

impl std::error::Error for ThemeStoreError {}

impl From<std::io::Error> for ThemeStoreError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// RGB 十六进制色值与不透明度，命名色与主题文件共用写法。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaletteColor {
    /// `#` 开头的六位十六进制 RGB 值。
    pub hex: String,

    /// 不透明度（`0.0` 到 `1.0`）。
    pub alpha: f64,
}

impl PaletteColor {
    /// 创建纯色值模型。
    pub fn new(hex: impl Into<String>, alpha: f64) -> Self {
        Self {
            hex: hex.into(),
            alpha,
        }
    }

    /// 解析出归一化的 `(red, green, blue)` 分量（`0.0..=1.0`）。
    pub fn rgb_components(&self) -> (f64, f64, f64) {
        let rgb = self
            .hex
            .strip_prefix('#')
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            .unwrap_or(0);

        (
            ((rgb >> 16) & 255) as f64 / 255.0,
            ((rgb >> 8) & 255) as f64 / 255.0,
            (rgb & 255) as f64 / 255.0,
        )
    }

    /// 校验色值格式是否合法：`#RRGGBB` 且不透明度在 `0..=1` 区间内。
    pub fn is_valid(&self) -> bool {
        let bytes = self.hex.as_bytes();

        bytes.len() == 7
            && bytes[0] == b'#'
            && bytes[1..].iter().all(|byte| byte.is_ascii_hexdigit())
            && self.alpha.is_finite()
            && (0.0..=1.0).contains(&self.alpha)
    }

    /// 红、绿、蓝三个分量都低于 `0.5` 时视为深色，不看不透明度。
    pub fn is_dark(&self) -> bool {
        let (red, green, blue) = self.rgb_components();
        red < 0.5 && green < 0.5 && blue < 0.5
    }

    /// 对红、绿、蓝分量各偏移同一数值并夹紧到 `0..=1`，不透明度保持不变。
    pub fn offset(&self, amount: f64) -> Self {
        let (red, green, blue) = self.rgb_components();
        let to_byte =
            |component: f64| -> u8 { ((component + amount).clamp(0.0, 1.0) * 255.0).round() as u8 };

        let shifted_hex = format!(
            "#{:02X}{:02X}{:02X}",
            to_byte(red),
            to_byte(green),
            to_byte(blue)
        );
        Self {
            hex: shifted_hex,
            alpha: self.alpha,
        }
    }
}

/// 一种语法类别的字形：粗体与斜体可同时开启，全关时为常规字形。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct FontStyle {
    /// 是否粗体。
    pub bold: bool,

    /// 是否斜体。
    pub italic: bool,
}

impl FontStyle {
    /// 常规字形常量。
    pub const REGULAR: Self = Self {
        bold: false,
        italic: false,
    };

    /// 创建字形配置。
    pub const fn new(bold: bool, italic: bool) -> Self {
        Self { bold, italic }
    }
}

/// 文本区主题纯值模型，字段按字典序排列以保证漂亮 JSON 键序稳定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextTheme {
    /// 语义配色表，键与 `BuiltinThemes.json` 一致。
    pub colors: BTreeMap<String, PaletteColor>,

    /// 文本区字体的 PostScript 名称。
    #[serde(rename = "fontName")]
    pub font_name: String,

    /// 文本区字号（pt）。
    #[serde(rename = "fontSize")]
    pub font_size: f64,

    /// 各语法类别的字形；未列出的类别使用常规字形。
    #[serde(rename = "fontStyles", default)]
    pub font_styles: BTreeMap<String, FontStyle>,

    /// 主题稳定标识；外层 JSON 键名为 `"identifier"`。
    #[serde(rename = "identifier")]
    pub id: String,

    /// 列表显示并用作文件名的主题名称。
    pub name: String,
}

impl TextTheme {
    /// 主题文件扩展名。
    pub const FILE_EXTENSION: &'static str = "spookytheme";

    /// 每个主题文件都必须写出的 24 种基础颜色键。
    pub const REQUIRED_COLORS: [&'static str; 24] = [
        "text",
        "background",
        "selection",
        "invisible",
        "added",
        "deleted",
        "keyword",
        "identifier",
        "function",
        "number",
        "string",
        "symbol",
        "comment",
        "preprocessor",
        "xmlTag",
        "attributeName",
        "attributeValue",
        "cssSelector",
        "heading",
        "codeBlock",
        "delimiter",
        "emphasized",
        "stronglyEmphasized",
        "url",
    ];

    /// 后来新增语法色缺失时的 15 项回退映射。
    pub const COLOR_FALLBACKS: [(&'static str, &'static str); 15] = [
        ("type", "keyword"),
        ("builtIn", "keyword"),
        ("literal", "keyword"),
        ("parameter", "identifier"),
        ("className", "identifier"),
        ("interpolation", "string"),
        ("regexp", "text"),
        ("operator", "symbol"),
        ("punctuation", "symbol"),
        ("docTag", "comment"),
        ("tagName", "xmlTag"),
        ("cssTagSelector", "cssSelector"),
        ("quote", "text"),
        ("addition", "text"),
        ("deletion", "text"),
    ];

    /// 行内增删高亮与修改组底色缺失时改用的 3 项命名色键。
    pub const NAMED_COLOR_FALLBACKS: [(&'static str, &'static str); 3] = [
        ("inlineAdded", "diff_inline_added_highlight_color"),
        ("inlineDeleted", "diff_inline_deleted_highlight_color"),
        ("modified", "diff_modified_background_color"),
    ];

    /// 构造文本区主题。
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        font_name: impl Into<String>,
        font_size: f64,
        colors: BTreeMap<String, PaletteColor>,
        font_styles: BTreeMap<String, FontStyle>,
    ) -> Self {
        Self {
            colors,
            font_name: font_name.into(),
            font_size,
            font_styles,
            id: id.into(),
            name: name.into(),
        }
    }

    /// 返回内嵌资源中的内置主题列表（第 0 项为浅色默认，第 1 项为深色默认）。
    pub fn builtin() -> &'static [Self] {
        BUILTIN_THEMES_CACHE.get_or_init(|| {
            serde_json::from_str::<Vec<Self>>(BUILTIN_THEMES_JSON)
                .expect("BuiltinThemes.json must be valid")
        })
    }

    /// 返回内嵌资源中的旧版默认主题历史版本表（按 `"light"` / `"dark"` 分组）。
    pub fn legacy_defaults() -> &'static BTreeMap<String, Vec<Self>> {
        LEGACY_THEMES_CACHE.get_or_init(|| {
            serde_json::from_str::<BTreeMap<String, Vec<Self>>>(LEGACY_BUILTIN_THEMES_JSON)
                .expect("LegacyBuiltinThemes.json must be valid")
        })
    }

    /// 解码并校验主题 JSON：要求标识与名称非空、字号为有限正数、色值全部合法且覆盖必需键。
    pub fn decode(data: &[u8], required_colors: &[&str]) -> Result<Self, ThemeStoreError> {
        let theme =
            serde_json::from_slice::<Self>(data).map_err(|_| ThemeStoreError::InvalidFile)?;

        let valid = !theme.id.is_empty()
            && !theme.name.trim().is_empty()
            && theme.font_size.is_finite()
            && theme.font_size > 0.0
            && required_colors
                .iter()
                .all(|key| theme.colors.contains_key(*key))
            && theme.colors.values().all(PaletteColor::is_valid);

        if !valid {
            return Err(ThemeStoreError::InvalidFile);
        }

        Ok(theme)
    }

    /// 按标准 24 项必需色键解码主题文件。
    pub fn decode_standard(data: &[u8]) -> Result<Self, ThemeStoreError> {
        Self::decode(data, &Self::REQUIRED_COLORS)
    }

    /// 计算主题名称对应的文件名；将 `/` 与 `:` 替换为 `-`。
    pub fn file_name(name: &str) -> String {
        let safe = name.replace(['/', ':'], "-");
        format!("{safe}.{}", Self::FILE_EXTENSION)
    }

    /// 取一种颜色；缺失时沿 `COLOR_FALLBACKS` 依次回退。
    pub fn color(&self, key: &str) -> Option<&PaletteColor> {
        let mut current = key;

        loop {
            if let Some(found) = self.colors.get(current) {
                return Some(found);
            }

            let (_, fallback) = Self::COLOR_FALLBACKS
                .iter()
                .find(|(candidate, _)| *candidate == current)?;

            current = fallback;
        }
    }

    /// 取指定语法类别的字形；未列出的类别返回常规字形。
    pub fn font_style(&self, key: &str) -> FontStyle {
        self.font_styles
            .get(key)
            .copied()
            .unwrap_or(FontStyle::REGULAR)
    }

    /// 序列化为缩进排版、键名有序且不转义 `/` 的 JSON 字节。
    pub fn encoded(&self) -> Result<Vec<u8>, ThemeStoreError> {
        serde_json::to_vec_pretty(self).map_err(|error| ThemeStoreError::Io(error.to_string()))
    }
}

/// 主题引擎内部受互斥锁保护的状态。
struct ThemeState {
    /// 按名称自然排序的全部有效主题。
    themes: Vec<TextTheme>,

    /// 无法解码或写回冲突失败的主题文件路径清单。
    invalid_files: Vec<PathBuf>,

    /// 浅色外观当前选中的主题标识。
    light_theme_id: Option<String>,

    /// 深色外观当前选中的主题标识。
    dark_theme_id: Option<String>,

    /// 主题标识到磁盘文件路径的映射。
    files: HashMap<String, PathBuf>,
}

/// 跨窗口共享的无头文本区主题引擎：管理主题目录、预设安装、冲突重写、旧默认退役与外观回退。
pub struct ThemeEngine {
    /// 主题目录路径。
    directory: PathBuf,

    /// 外观选择持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 受保护的预设列表（内置主题 + 宿主注入预设）。
    presets: Vec<TextTheme>,

    /// 生成副本名称的本地化格式函数。
    copy_name_format: CopyNameFormatter,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 受互斥锁保护的主题集合与文件索引。
    state: Mutex<ThemeState>,
}

impl ThemeEngine {
    /// 浅色外观所选主题的持久化键。
    pub const LIGHT_KEY: &'static str = "lightTheme";

    /// 深色外观所选主题的持久化键。
    pub const DARK_KEY: &'static str = "darkTheme";

    /// 构造主题引擎并完成首次目录扫描（不广播初始构建事件）。
    pub fn new(
        directory: PathBuf,
        persistence: Arc<dyn PersistencePort>,
        additional_presets: Vec<TextTheme>,
        copy_name_format: Option<CopyNameFormatter>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let mut presets = TextTheme::builtin().to_vec();
        presets.extend(additional_presets);

        let formatter = copy_name_format.unwrap_or_else(|| Arc::new(|name| format!("{name} Copy")));

        let light_theme_id = persistence.string(Self::LIGHT_KEY);
        let dark_theme_id = persistence.string(Self::DARK_KEY);

        let engine = Self {
            directory,
            persistence,
            presets,
            copy_name_format: formatter,
            event_bus,
            state: Mutex::new(ThemeState {
                themes: Vec::new(),
                invalid_files: Vec::new(),
                light_theme_id,
                dark_theme_id,
                files: HashMap::new(),
            }),
        };

        {
            let mut guard = engine.state.lock().expect("theme lock poisoned");
            engine.reload_locked(&mut guard);
        }

        engine
    }

    /// 主题目录路径。
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// 返回按名称自然排序后的全部主题列表。
    pub fn themes(&self) -> Vec<TextTheme> {
        self.state
            .lock()
            .expect("theme lock poisoned")
            .themes
            .clone()
    }

    /// 返回无法加载或写回失败的文件路径列表。
    pub fn invalid_files(&self) -> Vec<PathBuf> {
        self.state
            .lock()
            .expect("theme lock poisoned")
            .invalid_files
            .clone()
    }

    /// 返回浅色外观当前选中的主题标识。
    pub fn light_theme_id(&self) -> Option<String> {
        self.state
            .lock()
            .expect("theme lock poisoned")
            .light_theme_id
            .clone()
    }

    /// 返回深色外观当前选中的主题标识。
    pub fn dark_theme_id(&self) -> Option<String> {
        self.state
            .lock()
            .expect("theme lock poisoned")
            .dark_theme_id
            .clone()
    }

    /// 判断主题是否为受保护的预设（可编辑颜色字体，不可改名和删除）。
    pub fn is_preset(&self, theme: &TextTheme) -> bool {
        let key = Self::name_key(&theme.name);
        self.presets
            .iter()
            .any(|preset| Self::name_key(&preset.name) == key)
    }

    /// 重新扫描主题目录并同步浅深色外观选中项，为外部放入的同名或同标识主题独立重写名称和标识。
    pub fn reload(&self) {
        let light_theme_id = self.persistence.string(Self::LIGHT_KEY);
        let dark_theme_id = self.persistence.string(Self::DARK_KEY);

        let changed = {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let files_changed = self.reload_locked(&mut guard);
            let selection_changed =
                guard.light_theme_id != light_theme_id || guard.dark_theme_id != dark_theme_id;

            guard.light_theme_id = light_theme_id;
            guard.dark_theme_id = dark_theme_id;

            files_changed || selection_changed
        };

        if changed {
            self.emit_changed();
        }
    }

    /// 退役较早版本写入的 Default / Default (Dark)，并将缺失或损坏的预设安装进主题目录。
    pub fn install_default_themes(&self) -> Result<(), ThemeStoreError> {
        let changed =
            {
                let mut guard = self.state.lock().expect("theme lock poisoned");
                let mut changed = self.retire_legacy_defaults_locked(&mut guard)?;

                for mut theme in self.presets.clone() {
                    if guard.themes.iter().any(|existing| {
                        Self::name_key(&existing.name) == Self::name_key(&theme.name)
                    }) {
                        continue;
                    }

                    let standard = self.directory.join(TextTheme::file_name(&theme.name));
                    let target = guard
                        .invalid_files
                        .iter()
                        .find(|path| Self::same_file(path, &standard))
                        .cloned()
                        .unwrap_or(standard);

                    let already_loadable = fs::read(&target)
                        .ok()
                        .and_then(|bytes| TextTheme::decode_standard(&bytes).ok())
                        .is_some();

                    if already_loadable {
                        continue;
                    }

                    if guard.themes.iter().any(|existing| existing.id == theme.id) {
                        theme.id = generate_uuid_v4_upper();
                    }

                    self.write_locked(&mut guard, theme, &target, false)?;
                    changed = true;
                }

                changed
            };

        if changed {
            self.emit_changed();
        }

        Ok(())
    }

    /// 将指定标识的主题设为指定外观（浅色或深色）的选中主题。
    pub fn select(&self, identifier: &str, dark: bool) {
        {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            self.select_locked(&mut guard, identifier, dark);
        }

        self.emit_changed();
    }

    /// 以内置对应外观主题为底新建主题，并立即选中该主题。
    pub fn create(&self, base_name: &str, dark: bool) -> Result<TextTheme, ThemeStoreError> {
        let builtin = TextTheme::builtin();
        let mut theme = builtin[if dark { 1 } else { 0 }].clone();

        {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            theme.id = generate_uuid_v4_upper();
            theme.name =
                Self::unique_name(base_name, |name| Self::is_name_in_use(&guard, name, None));

            let path = self.directory.join(TextTheme::file_name(&theme.name));
            self.write_locked(&mut guard, theme.clone(), &path, false)?;
            self.select_locked(&mut guard, &theme.id, dark);
        }

        self.emit_changed();
        Ok(theme)
    }

    /// 复制源主题的字体、颜色与字形，为当前外观创建并选中独立副本（不覆盖既有文件）。
    pub fn duplicate(
        &self,
        identifier: &str,
        dark: bool,
    ) -> Result<Option<TextTheme>, ThemeStoreError> {
        let result = {
            let mut guard = self.state.lock().expect("theme lock poisoned");

            let Some(source) = guard.themes.iter().find(|item| item.id == identifier) else {
                return Ok(None);
            };

            // 副本不是预设：把显示时补上的 modified 色一并固化进副本。
            let mut theme = self.displayed_with_presets(source);
            let base_name = (self.copy_name_format)(&theme.name);

            theme.id = generate_uuid_v4_upper();
            theme.name =
                Self::unique_name(&base_name, |name| Self::is_name_in_use(&guard, name, None));

            let path = self.directory.join(TextTheme::file_name(&theme.name));
            self.write_locked(&mut guard, theme.clone(), &path, true)?;
            self.select_locked(&mut guard, &theme.id, dark);
            theme
        };

        self.emit_changed();
        Ok(Some(result))
    }

    /// 返回指定主题标识对应的实际磁盘文件路径。
    pub fn file_path(&self, identifier: &str) -> Option<PathBuf> {
        self.state
            .lock()
            .expect("theme lock poisoned")
            .files
            .get(identifier)
            .cloned()
    }

    /// 修改指定主题的字体或配色并写回磁盘；非内置自定义主题文件若已被外部删除则同步刷新内存并返回错误，绝不复活已删主题。
    pub fn update(
        &self,
        identifier: &str,
        change: impl FnOnce(&mut TextTheme),
    ) -> Result<(), ThemeStoreError> {
        let (result, should_emit) = {
            let mut guard = self.state.lock().expect("theme lock poisoned");

            let Some(index) = guard.themes.iter().position(|item| item.id == identifier) else {
                return Ok(());
            };

            let Some(path) = guard.files.get(identifier).cloned() else {
                return Ok(());
            };

            if !self.is_preset(&guard.themes[index]) && !path.is_file() {
                let reloaded = self.reload_locked(&mut guard);
                (
                    Err(ThemeStoreError::Io(
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "theme file no longer exists",
                        )
                        .to_string(),
                    )),
                    reloaded,
                )
            } else {
                let mut theme = guard.themes[index].clone();
                change(&mut theme);
                let write_result = self.write_locked(&mut guard, theme, &path, false);
                (write_result, true)
            }
        };

        if should_emit {
            self.emit_changed();
        }

        result
    }

    /// 将指定主题改名并移到对应新文件名；预设、空名或未改名时不做改动；自定义主题文件若已被外部删除则同步刷新内存并返回错误。
    pub fn rename(&self, identifier: &str, new_name: &str) -> Result<(), ThemeStoreError> {
        let trimmed = new_name.trim().to_owned();

        if trimmed.is_empty() {
            return Ok(());
        }

        let (result, should_emit) = {
            let mut guard = self.state.lock().expect("theme lock poisoned");

            let Some(index) = guard.themes.iter().position(|item| item.id == identifier) else {
                return Ok(());
            };

            let Some(path) = guard.files.get(identifier).cloned() else {
                return Ok(());
            };

            if self.is_preset(&guard.themes[index]) || trimmed == guard.themes[index].name {
                return Ok(());
            }

            if !path.is_file() {
                let reloaded = self.reload_locked(&mut guard);
                (
                    Err(ThemeStoreError::Io(
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "theme file no longer exists",
                        )
                        .to_string(),
                    )),
                    reloaded,
                )
            } else if Self::is_name_in_use(&guard, &trimmed, Some(identifier)) {
                (Err(ThemeStoreError::NameInUse(trimmed)), false)
            } else {
                let mut theme = guard.themes[index].clone();
                theme.name = trimmed.clone();

                // 先在原路径写回新名称，再重命名文件，保证仅大小写变更时不会误删自身。
                let outcome = self
                    .write_locked(&mut guard, theme, &path, false)
                    .and_then(|()| {
                        let destination = self.directory.join(TextTheme::file_name(&trimmed));

                        if destination.file_name() != path.file_name() {
                            fs::rename(&path, &destination)?;
                            guard.files.insert(identifier.to_owned(), destination);
                        }

                        Ok(())
                    });

                let emitted = outcome.is_ok();
                (outcome, emitted)
            }
        };

        if should_emit {
            self.emit_changed();
        }

        result
    }

    /// 删除指定主题文件；若被某个外观选中，则清理对应外观选择以便回到默认预设。
    pub fn delete(&self, identifier: &str) -> Result<(), ThemeStoreError> {
        let deleted = {
            let mut guard = self.state.lock().expect("theme lock poisoned");

            let Some(path) = guard.files.get(identifier).cloned() else {
                return Ok(());
            };

            let Some(theme) = guard.themes.iter().find(|item| item.id == identifier) else {
                return Ok(());
            };

            if self.is_preset(theme) {
                return Ok(());
            }

            fs::remove_file(&path)?;
            guard.files.remove(identifier);
            guard.themes.retain(|item| item.id != identifier);

            if guard.light_theme_id.as_deref() == Some(identifier) {
                guard.light_theme_id = None;
                self.persistence.remove_object(Self::LIGHT_KEY);
            }

            if guard.dark_theme_id.as_deref() == Some(identifier) {
                guard.dark_theme_id = None;
                self.persistence.remove_object(Self::DARK_KEY);
            }

            true
        };

        if deleted {
            self.emit_changed();
        }

        Ok(())
    }

    /// 导入外部主题文件到主题目录；同名或占用文件名且未确认覆盖时返回 `FileExists`。
    pub fn import_theme(&self, path: &Path, replacing: bool) -> Result<TextTheme, ThemeStoreError> {
        let bytes = fs::read(path).map_err(|_| ThemeStoreError::InvalidFile)?;
        let mut theme = TextTheme::decode_standard(&bytes)?;
        theme.name = theme.name.trim().to_owned();

        {
            let mut guard = self.state.lock().expect("theme lock poisoned");

            let existing = guard
                .themes
                .iter()
                .find(|item| Self::name_key(&item.name) == Self::name_key(&theme.name))
                .cloned();
            let standard = self.directory.join(TextTheme::file_name(&theme.name));

            let destination = if let Some(ref found) = existing
                && let Some(existing_path) = guard.files.get(&found.id)
            {
                existing_path.clone()
            } else if guard
                .files
                .values()
                .any(|existing_path| Self::same_file(existing_path, &standard))
            {
                let unique =
                    Self::unique_name(&theme.name, |name| Self::is_name_in_use(&guard, name, None));
                self.directory.join(TextTheme::file_name(&unique))
            } else {
                standard
            };

            let occupied = existing.is_some()
                || guard
                    .invalid_files
                    .iter()
                    .any(|invalid_path| Self::same_file(invalid_path, &destination));

            if occupied && !replacing {
                return Err(ThemeStoreError::FileExists(destination));
            }

            if let Some(found) = existing {
                theme.id = found.id;
            } else if guard.themes.iter().any(|item| item.id == theme.id) {
                theme.id = generate_uuid_v4_upper();
            }

            self.write_locked(&mut guard, theme.clone(), &destination, false)?;
        }

        self.emit_changed();
        Ok(theme)
    }

    /// 仅在内存中为缺少 `modified` 色的预设主题补齐当前预设值，不写回磁盘文件。
    pub fn displayed(&self, theme: &TextTheme) -> TextTheme {
        self.displayed_with_presets(theme)
    }

    /// 按外观取当前有效主题：选中标识 → 同外观默认预设名 → 内置资源兜底，并经 `displayed` 补齐 `modified`。
    pub fn current(&self, dark: bool) -> TextTheme {
        let builtin = TextTheme::builtin();
        let fallback = &builtin[if dark { 1 } else { 0 }];

        let selected_theme = {
            let guard = self.state.lock().expect("theme lock poisoned");
            let selected_id = if dark {
                guard.dark_theme_id.as_deref()
            } else {
                guard.light_theme_id.as_deref()
            };

            selected_id
                .and_then(|id| guard.themes.iter().find(|item| item.id == id))
                .or_else(|| guard.themes.iter().find(|item| item.name == fallback.name))
                .cloned()
        };

        let resolved = selected_theme.unwrap_or_else(|| fallback.clone());
        self.displayed_with_presets(&resolved)
    }

    /// 在持锁状态下扫描目录并处理同名与同标识冲突；返回列表或无效文件清单是否变化。
    fn reload_locked(&self, guard: &mut ThemeState) -> bool {
        let mut urls = Vec::new();

        if let Ok(entries) = fs::read_dir(&self.directory) {
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let name_str = file_name.to_string_lossy();

                if name_str.starts_with('.') {
                    continue;
                }

                let path = entry.path();

                if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(TextTheme::FILE_EXTENSION))
                {
                    urls.push(path);
                }
            }
        }

        urls.sort_by(|left, right| {
            natural_cmp(&Self::file_name_str(left), &Self::file_name_str(right))
        });

        let mut invalid = Vec::new();
        let mut candidates = Vec::new();

        for path in urls {
            let decoded = fs::read(&path)
                .ok()
                .and_then(|bytes| TextTheme::decode_standard(&bytes).ok());

            if let Some(theme) = decoded {
                candidates.push((path, theme));
            } else {
                invalid.push(path);
            }
        }

        candidates.sort_by_key(|(path, theme)| Self::reload_priority(guard, theme, path));

        let mut occupied_names: HashSet<String> = candidates
            .iter()
            .map(|(_, theme)| Self::name_key(&theme.name))
            .collect();
        let mut loaded_names: HashSet<String> = HashSet::new();
        let mut loaded_files: HashMap<String, PathBuf> = HashMap::new();
        let mut loaded: Vec<TextTheme> = Vec::new();

        for (path, original) in candidates {
            let mut theme = original.clone();

            if loaded_names.contains(&Self::name_key(&theme.name)) {
                let base_name = (self.copy_name_format)(&theme.name);
                theme.name = Self::unique_name(&base_name, |candidate| {
                    occupied_names.contains(&Self::name_key(candidate))
                });
                occupied_names.insert(Self::name_key(&theme.name));
            }

            if loaded_files.contains_key(&theme.id) {
                theme.id = generate_uuid_v4_upper();
            }

            if theme != original {
                let write_ok = theme
                    .encoded()
                    .and_then(|bytes| {
                        atomic_write_file(&path, &bytes, false).map_err(ThemeStoreError::from)
                    })
                    .is_ok();

                if !write_ok {
                    invalid.push(path);
                    continue;
                }
            }

            loaded_names.insert(Self::name_key(&theme.name));
            loaded_files.insert(theme.id.clone(), path);
            loaded.push(theme);
        }

        Self::sort_themes(&mut loaded);
        invalid.sort_by(|left, right| {
            natural_cmp(&Self::file_name_str(left), &Self::file_name_str(right))
        });

        let changed = guard.themes != loaded || guard.invalid_files != invalid;
        guard.files = loaded_files;
        guard.themes = loaded;
        guard.invalid_files = invalid;
        changed
    }

    /// 退役较早版本的 Default / Default (Dark)：未修改则删除，已修改则保留并在未选主题时自动选中。
    fn retire_legacy_defaults_locked(
        &self,
        guard: &mut ThemeState,
    ) -> Result<bool, ThemeStoreError> {
        let mut changed = false;

        for (appearance, versions) in TextTheme::legacy_defaults() {
            let Some(name) = versions.first().map(|item| item.name.as_str()) else {
                continue;
            };

            let target_key = Self::name_key(name);
            let Some(theme) = guard
                .themes
                .iter()
                .find(|item| Self::name_key(&item.name) == target_key)
                .cloned()
            else {
                continue;
            };

            let Some(path) = guard.files.get(&theme.id).cloned() else {
                continue;
            };

            let dark = appearance == "dark";
            let untouched = versions.iter().any(|version| {
                version.font_name == theme.font_name
                    && version.font_size == theme.font_size
                    && version.colors == theme.colors
                    && theme.font_styles.is_empty()
            });

            if !untouched {
                let current_selection = if dark {
                    guard.dark_theme_id.as_ref()
                } else {
                    guard.light_theme_id.as_ref()
                };

                if current_selection.is_none() {
                    self.select_locked(guard, &theme.id, dark);
                    changed = true;
                }

                continue;
            }

            fs::remove_file(&path)?;
            guard.files.remove(&theme.id);
            guard.themes.retain(|item| item.id != theme.id);
            changed = true;
        }

        Ok(changed)
    }

    /// 持锁写回单个主题文件并更新内存索引与列表。
    fn write_locked(
        &self,
        guard: &mut ThemeState,
        theme: TextTheme,
        path: &Path,
        create_new: bool,
    ) -> Result<(), ThemeStoreError> {
        let bytes = theme.encoded()?;
        atomic_write_file(path, &bytes, create_new)?;

        guard.files.insert(theme.id.clone(), path.to_path_buf());
        guard.themes.retain(|item| item.id != theme.id);
        guard.themes.push(theme);
        Self::sort_themes(&mut guard.themes);

        guard
            .invalid_files
            .retain(|invalid| !Self::same_file(invalid, path));
        Ok(())
    }

    /// 持锁更新指定外观选中的主题标识并写入持久化端口。
    fn select_locked(&self, guard: &mut ThemeState, identifier: &str, dark: bool) {
        if dark {
            guard.dark_theme_id = Some(identifier.to_owned());
            self.persistence
                .set_string(Self::DARK_KEY, identifier.to_owned());
        } else {
            guard.light_theme_id = Some(identifier.to_owned());
            self.persistence
                .set_string(Self::LIGHT_KEY, identifier.to_owned());
        }
    }

    /// 在内存中为缺失 `modified` 色的预设主题补齐当前预设值。
    fn displayed_with_presets(&self, theme: &TextTheme) -> TextTheme {
        if theme.colors.contains_key("modified") {
            return theme.clone();
        }

        let target_key = Self::name_key(&theme.name);

        let Some(modified_color) = self
            .presets
            .iter()
            .find(|preset| Self::name_key(&preset.name) == target_key)
            .and_then(|preset| preset.colors.get("modified"))
            .cloned()
        else {
            return theme.clone();
        };

        let mut copy = theme.clone();
        copy.colors.insert("modified".to_owned(), modified_color);
        copy
    }

    /// 计算重扫优先级：原同路径标识优先（0），文件名与主题名一致次之（1），其余为 2。
    fn reload_priority(guard: &ThemeState, theme: &TextTheme, path: &Path) -> u8 {
        if let Some(previous) = guard.files.get(&theme.id)
            && Self::same_file(previous, path)
        {
            return 0;
        }

        if Self::file_name_str(path).to_lowercase() == Self::name_key(&theme.name) {
            1
        } else {
            2
        }
    }

    /// 判断主题名或对应文件名是否已被其它主题或无法加载的文件占用。
    fn is_name_in_use(guard: &ThemeState, name: &str, except_id: Option<&str>) -> bool {
        let key = Self::name_key(name);

        let used_by_theme = guard
            .themes
            .iter()
            .any(|item| except_id != Some(item.id.as_str()) && Self::name_key(&item.name) == key);

        let used_by_file = guard.files.iter().any(|(id, path)| {
            except_id != Some(id.as_str()) && Self::file_name_str(path).to_lowercase() == key
        }) || guard
            .invalid_files
            .iter()
            .any(|path| Self::file_name_str(path).to_lowercase() == key);

        used_by_theme || used_by_file
    }

    /// 在基础名称后依次追加 `2`、`3`……直到找到未被占用的名称。
    fn unique_name(base: &str, is_taken: impl Fn(&str) -> bool) -> String {
        if !is_taken(base) {
            return base.to_owned();
        }

        let mut number = 2usize;

        loop {
            let candidate = format!("{base} {number}");

            if !is_taken(&candidate) {
                return candidate;
            }

            number += 1;
        }
    }

    /// 按主题名称自然排序。
    fn sort_themes(themes: &mut [TextTheme]) {
        themes.sort_by(|left, right| natural_cmp(&left.name, &right.name));
    }

    /// 构造不区分大小写的文件名对比键，对齐 APFS 默认大小写规则。
    fn name_key(name: &str) -> String {
        TextTheme::file_name(name.trim()).to_lowercase()
    }

    /// 比较两个路径的文件名部分是否不区分大小写相等。
    fn same_file(left: &Path, right: &Path) -> bool {
        Self::file_name_str(left).to_lowercase() == Self::file_name_str(right).to_lowercase()
    }

    /// 提取路径末段文件名字符串。
    fn file_name_str(path: &Path) -> String {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// 向事件总线广播主题变更通知。
    fn emit_changed(&self) {
        if let Some(bus) = &self.event_bus {
            bus.emit(CoreEngineEvent::ThemesChanged);
        }
    }
}
