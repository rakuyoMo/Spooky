//! 文本区配色主题模型、内置预设资源、冲突改写与外观回退引擎。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::file_persistence::StorageBucket;
use super::file_persistence::wire::with_storage_dir_lock;
use super::ports::{CoreEngineEvent, EngineEventBus, PersistencePort, SettlementObserver};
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

    /// 检测到主题文件已被其它实例并发修改、改名或删除。
    Conflict,

    /// 底层文件系统读写失败。
    Io(String),
}

impl fmt::Display for ThemeStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFile => formatter.write_str("invalid theme file"),
            Self::NameInUse(name) => write!(formatter, "theme name already in use: {name}"),
            Self::FileExists(path) => write!(formatter, "theme file already exists: {path:?}"),
            Self::Conflict => formatter.write_str("theme store conflict"),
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

/// 单个主题路径的元数据指纹，用于目录重扫时跳过未变化文件，同时识别原地同长度覆写与悬空符号链接的新增或移除。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ThemeFileFingerprint {
    /// 目标文件可正常访问的常规文件或有效符号链接。
    Accessible {
        /// 文件字节长度。
        len: u64,

        /// 最近修改时间。
        modified: Option<SystemTime>,

        /// Unix 设备号，用于识别原子替换产生的新 inode。
        #[cfg(unix)]
        dev: u64,

        /// Unix inode 编号，用于识别同秒内原子替换产生的新文件。
        #[cfg(unix)]
        ino: u64,

        /// Unix 元数据变更时间（秒），用于捕捉原地同长度覆写。
        #[cfg(unix)]
        ctime: i64,

        /// Unix 元数据变更时间（纳秒）。
        #[cfg(unix)]
        ctime_nsec: i64,

        /// 若路径为符号链接，附加链接自身元数据 `(dev, ino, ctime, ctime_nsec)` 以识别链接重指向。
        #[cfg(unix)]
        symlink_identity: Option<(u64, u64, i64, i64)>,
    },

    /// 目标不可访问的条目（例如悬空符号链接），记录路径自身元数据以捕捉新增、替换或删除。
    Inaccessible {
        /// Unix 路径自身设备号。
        #[cfg(unix)]
        dev: u64,

        /// Unix 路径自身 inode 编号。
        #[cfg(unix)]
        ino: u64,

        /// Unix 路径自身元数据变更时间（秒）。
        #[cfg(unix)]
        ctime: i64,

        /// Unix 路径自身元数据变更时间（纳秒）。
        #[cfg(unix)]
        ctime_nsec: i64,
    },
}

/// 覆盖导入确认时锁定的原目标基准，严格区分有效主题文件与无法解码的同名无效文件。
#[derive(Debug, Clone, PartialEq)]
pub enum PendingThemeReplaceBaseline {
    /// 目标位置当前是一个有效主题，锁定其标识、名称与补齐预设色后的展示内容基准。
    ValidTheme {
        /// 原目标主题标识。
        id: String,

        /// 原目标主题名称。
        name: String,

        /// 经 `displayed_with_presets` 补齐预设色后的原目标内容基准。
        displayed: TextTheme,
    },

    /// 目标位置当前是一个无法解码的同名无效文件，锁定捕获时刻的原始字节内容。
    InvalidFile {
        /// 捕获时刻读取到的目标文件原始字节。
        raw_bytes: Vec<u8>,
    },
}

/// 两阶段导入的不可变覆盖确认凭证：绑定阶段 1 固定的待导入主题、目标路径与原目标基准。
#[derive(Debug, Clone, PartialEq)]
pub struct PendingThemeReplace {
    /// 阶段 1 读取并固定的待导入主题内容（不受等待确认期间外部源文件被篡改或删除影响）。
    pub incoming: TextTheme,

    /// 目标磁盘文件路径。
    pub destination: PathBuf,

    /// 捕获时刻目标路径的不可变基准。
    pub baseline: PendingThemeReplaceBaseline,
}

/// 两阶段主题导入的阶段 1 返回结果。
#[derive(Debug, Clone, PartialEq)]
pub enum ThemeImportPreparation {
    /// 无同名占用，已在目录锁内以 `create_new = true` 直接落盘。
    Imported(TextTheme),

    /// 检测到同名占用，已释放目录锁并返回绑定目标基准与固定待导入内容的确认凭证。
    NeedsConfirmation(Box<PendingThemeReplace>),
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

    /// 目录内各 `.spookytheme` 路径最近一次扫描时的元数据指纹（含不可访问或悬空条目占位）。
    file_fingerprints: BTreeMap<PathBuf, Option<ThemeFileFingerprint>>,

    /// 是否已完成至少一次目录扫描。
    has_scanned: bool,

    /// 上次目录扫描因未能取得目录锁或写回修复失败而跳过了重复项修复，下次持锁重扫须绕过指纹短路。
    needs_locked_repair: bool,

    /// `import_theme(path, false)` 登记的待确认覆盖凭证，供同路径 `import_theme(path, true)` 消费核对。
    pending_imports: HashMap<PathBuf, PendingThemeReplace>,

    /// 单调递增的状态修订号，供跨 FFI 宿主判断是否需要拉取新快照。
    revision: u64,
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
    state: Arc<Mutex<ThemeState>>,

    /// 持久化分桶结算观察者强引用句柄，引擎销毁时自动失效。
    _settlement_observer: Arc<SettlementObserver>,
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

        let state = Arc::new(Mutex::new(ThemeState {
            themes: Vec::new(),
            invalid_files: Vec::new(),
            light_theme_id,
            dark_theme_id,
            files: HashMap::new(),
            file_fingerprints: BTreeMap::new(),
            has_scanned: false,
            needs_locked_repair: false,
            pending_imports: HashMap::new(),
            revision: 0,
        }));

        let observer_state = Arc::clone(&state);
        let observer_persistence = Arc::clone(&persistence);
        let observer_bus = event_bus.clone();
        let observer: Arc<SettlementObserver> = Arc::new(move |settled_buckets| {
            if !settled_buckets.contains(&StorageBucket::Settings) {
                return;
            }

            let next_light = observer_persistence.string(Self::LIGHT_KEY);
            let next_dark = observer_persistence.string(Self::DARK_KEY);

            let changed = {
                let mut guard = observer_state.lock().expect("theme lock poisoned");

                if guard.light_theme_id == next_light && guard.dark_theme_id == next_dark {
                    false
                } else {
                    guard.light_theme_id = next_light;
                    guard.dark_theme_id = next_dark;
                    guard.revision = guard.revision.wrapping_add(1);
                    true
                }
            };

            if changed && let Some(bus) = &observer_bus {
                bus.emit(CoreEngineEvent::ThemesChanged);
            }
        });

        persistence.register_settlement_observer(Arc::downgrade(&observer));

        let engine = Self {
            directory,
            persistence,
            presets,
            copy_name_format: formatter,
            event_bus,
            state,
            _settlement_observer: observer,
        };

        if engine.directory.is_dir() {
            let scanned = with_storage_dir_lock(&engine.directory, || {
                let mut guard = engine.state.lock().expect("theme lock poisoned");
                engine.reload_locked(&mut guard, true);
            });

            if scanned.is_err() {
                // 未取得主题目录锁时仅执行纯只读扫描，绝不改写任何主题名称、标识或磁盘文件。
                let mut guard = engine.state.lock().expect("theme lock poisoned");
                engine.reload_readonly_unlocked(&mut guard);
            }
        } else {
            let mut guard = engine.state.lock().expect("theme lock poisoned");
            guard.has_scanned = true;
        }

        engine
    }

    /// 主题目录路径。
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// 返回当前状态的单调修订号，每次主题列表、无效文件或外观选择变化时递增。
    pub fn revision(&self) -> u64 {
        self.state.lock().expect("theme lock poisoned").revision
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

    /// 重新扫描主题目录并同步浅深色外观选中项，为外部放入的同名或同标识主题独立重写名称和标识；返回可见状态是否发生变化。
    pub fn reload(&self) -> bool {
        let light_theme_id = self.persistence.string(Self::LIGHT_KEY);
        let dark_theme_id = self.persistence.string(Self::DARK_KEY);

        let files_changed = match fs::metadata(&self.directory) {
            Ok(meta) if meta.is_dir() => match with_storage_dir_lock(&self.directory, || {
                let mut guard = self.state.lock().expect("theme lock poisoned");
                self.reload_locked(&mut guard, false)
            }) {
                Ok(changed) => changed,

                Err(_) => {
                    let mut guard = self.state.lock().expect("theme lock poisoned");
                    guard.needs_locked_repair = true;

                    // 已有内存快照时在取锁失败期间直接保留原快照，避免无锁改写磁盘或制造短暂漂移。
                    if guard.has_scanned {
                        false
                    } else {
                        self.reload_readonly_unlocked(&mut guard)
                    }
                }
            },

            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut guard = self.state.lock().expect("theme lock poisoned");
                let changed = !guard.themes.is_empty() || !guard.invalid_files.is_empty();
                guard.themes.clear();
                guard.invalid_files.clear();
                guard.files.clear();
                guard.file_fingerprints.clear();
                guard.has_scanned = true;
                guard.needs_locked_repair = false;

                if changed {
                    guard.revision = guard.revision.wrapping_add(1);
                }

                changed
            }

            // 权限不足、非目录或暂时性 I/O 错误时保留既有内存主题，不误清空用户列表。
            Ok(_) | Err(_) => false,
        };

        let selection_changed = {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let changed =
                guard.light_theme_id != light_theme_id || guard.dark_theme_id != dark_theme_id;
            guard.light_theme_id = light_theme_id;
            guard.dark_theme_id = dark_theme_id;

            if changed {
                guard.revision = guard.revision.wrapping_add(1);
            }

            changed
        };

        let changed = files_changed || selection_changed;

        if changed {
            self.emit_changed();
        }

        changed
    }

    /// 退役较早版本写入的 Default / Default (Dark)，并将缺失或损坏的预设安装进主题目录。
    pub fn install_default_themes(&self) -> Result<(), ThemeStoreError> {
        let (changed, pending_selections) =
            self.with_directory_lock(|| {
                let mut guard = self.state.lock().expect("theme lock poisoned");
                let mut changed = self.reload_locked(&mut guard, false);
                let mut pending_selections: Vec<(String, bool)> = Vec::new();

                if self.retire_legacy_defaults_locked(&mut guard, &mut pending_selections)? {
                    changed = true;
                }

                for mut theme in self.presets.clone() {
                    if guard.themes.iter().any(|existing| {
                        Self::name_key(&existing.name) == Self::name_key(&theme.name)
                    }) {
                        continue;
                    }

                    let standard = self.directory.join(TextTheme::file_name(&theme.name));
                    let invalid_match = guard
                        .invalid_files
                        .iter()
                        .find(|path| Self::same_file(path, &standard))
                        .cloned();
                    let is_replacing_invalid = invalid_match.is_some();
                    let target = invalid_match.unwrap_or(standard);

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

                    self.write_locked(&mut guard, theme, &target, !is_replacing_invalid)?;
                    changed = true;
                }

                Ok((changed, pending_selections))
            })?;

        for (identifier, dark) in pending_selections {
            self.persist_selection(&identifier, dark);
        }

        if changed {
            self.emit_changed();
        }

        Ok(())
    }

    /// 将指定标识的主题设为指定外观（浅色或深色）的选中主题。
    pub fn select(&self, identifier: &str, dark: bool) {
        self.persist_selection(identifier, dark);
        self.emit_changed();
    }

    /// 以内置对应外观主题为底新建主题，并立即选中该主题。
    pub fn create(&self, base_name: &str, dark: bool) -> Result<TextTheme, ThemeStoreError> {
        let builtin = TextTheme::builtin();
        let mut theme = builtin[if dark { 1 } else { 0 }].clone();

        let created = self.with_directory_lock(|| {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let _ = self.reload_locked(&mut guard, false);

            theme.id = generate_uuid_v4_upper();
            theme.name =
                Self::unique_name(base_name, |name| Self::is_name_in_use(&guard, name, None));

            let path = self.directory.join(TextTheme::file_name(&theme.name));
            self.write_locked(&mut guard, theme.clone(), &path, true)?;
            Ok(theme)
        })?;

        self.persist_selection(&created.id, dark);
        self.emit_changed();
        Ok(created)
    }

    /// 复制源主题的字体、颜色与字形，为当前外观创建并选中独立副本（不覆盖既有文件）。
    pub fn duplicate(
        &self,
        identifier: &str,
        dark: bool,
    ) -> Result<Option<TextTheme>, ThemeStoreError> {
        let expected_source = {
            let guard = self.state.lock().expect("theme lock poisoned");
            guard
                .themes
                .iter()
                .find(|item| item.id == identifier)
                .cloned()
        };

        let Some(expected_source) = expected_source else {
            return Ok(None);
        };

        let outcome = self.with_directory_lock(|| {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let _ = self.reload_locked(&mut guard, false);

            let Some(source) = guard
                .themes
                .iter()
                .find(|item| item.id == expected_source.id)
                .cloned()
            else {
                let _ = self.reload_locked(&mut guard, true);
                return Ok(Err(ThemeStoreError::Conflict));
            };

            // 副本不是预设：把显示时补上的 modified 色一并固化进副本。
            let mut theme = self.displayed_with_presets(&source);
            let base_name = (self.copy_name_format)(&theme.name);

            theme.id = generate_uuid_v4_upper();
            theme.name =
                Self::unique_name(&base_name, |name| Self::is_name_in_use(&guard, name, None));

            let path = self.directory.join(TextTheme::file_name(&theme.name));
            self.write_locked(&mut guard, theme.clone(), &path, true)?;
            Ok(Ok(theme))
        })?;

        match outcome {
            Ok(created) => {
                self.persist_selection(&created.id, dark);
                self.emit_changed();
                Ok(Some(created))
            }

            Err(ThemeStoreError::Conflict) => {
                self.sync_selection_from_persistence();
                self.emit_changed();
                Err(ThemeStoreError::Conflict)
            }

            Err(error) => Err(error),
        }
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

    /// 修改指定主题的字体或配色并写回磁盘；入锁前捕获本实例内存基准，磁盘已删除、同名重建或并发修改时刷新内存并返回 `Conflict`。
    pub fn update(
        &self,
        identifier: &str,
        change: impl FnOnce(&mut TextTheme),
    ) -> Result<(), ThemeStoreError> {
        let observed = {
            let guard = self.state.lock().expect("theme lock poisoned");
            let base = guard
                .themes
                .iter()
                .find(|item| item.id == identifier)
                .cloned();
            let path = guard.files.get(identifier).cloned();
            base.zip(path)
        };

        let Some((expected_base, expected_path)) = observed else {
            return Ok(());
        };

        self.update_based_on_internal(&expected_base, Some(expected_path), change)
    }

    /// 基于显式观察基准修改主题并写回磁盘；磁盘文件缺失、标识变化或内容偏离基准时同步刷新内存与外观选择并返回 `Conflict`。
    pub fn update_based_on(
        &self,
        expected_base: &TextTheme,
        change: impl FnOnce(&mut TextTheme),
    ) -> Result<(), ThemeStoreError> {
        self.update_based_on_internal(expected_base, None, change)
    }

    /// 在目录排他锁内核对磁盘身份与内容基准后执行主题更新写入。
    fn update_based_on_internal(
        &self,
        expected_base: &TextTheme,
        expected_path: Option<PathBuf>,
        change: impl FnOnce(&mut TextTheme),
    ) -> Result<(), ThemeStoreError> {
        let is_preset = self.is_preset(expected_base);
        let expected_displayed = self.displayed_with_presets(expected_base);

        let outcome = self.with_directory_lock(|| {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let path = expected_path
                .or_else(|| guard.files.get(&expected_base.id).cloned())
                .unwrap_or_else(|| {
                    self.directory
                        .join(TextTheme::file_name(&expected_base.name))
                });

            match fs::read(&path) {
                Ok(bytes) => {
                    let matches =
                        TextTheme::decode_standard(&bytes)
                            .ok()
                            .is_some_and(|disk_theme| {
                                disk_theme.id == expected_base.id
                                    && self.displayed_with_presets(&disk_theme)
                                        == expected_displayed
                            });

                    if !matches {
                        let _ = self.reload_locked(&mut guard, true);
                        return Ok(Err(ThemeStoreError::Conflict));
                    }
                }

                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    if !is_preset {
                        let _ = self.reload_locked(&mut guard, true);
                        return Ok(Err(ThemeStoreError::Conflict));
                    }
                }

                Err(err) => return Err(ThemeStoreError::from(err)),
            }

            let mut theme = expected_base.clone();
            change(&mut theme);
            self.write_locked(&mut guard, theme, &path, false)?;
            Ok(Ok(()))
        })?;

        match outcome {
            Ok(()) => {
                self.emit_changed();
                Ok(())
            }

            Err(ThemeStoreError::Conflict) => {
                self.sync_selection_from_persistence();
                self.emit_changed();
                Err(ThemeStoreError::Conflict)
            }

            Err(error) => Err(error),
        }
    }

    /// 将指定主题改名并移到对应新文件名；入锁前捕获本实例内存基准，在目录锁内核对磁盘身份、内容与最新目标重名占用。
    pub fn rename(&self, identifier: &str, new_name: &str) -> Result<(), ThemeStoreError> {
        let trimmed = new_name.trim().to_owned();

        if trimmed.is_empty() {
            return Ok(());
        }

        let observed = {
            let guard = self.state.lock().expect("theme lock poisoned");
            let base = guard
                .themes
                .iter()
                .find(|item| item.id == identifier)
                .cloned();
            let path = guard.files.get(identifier).cloned();
            base.zip(path)
        };

        let Some((expected_base, expected_path)) = observed else {
            return Ok(());
        };

        if self.is_preset(&expected_base) || trimmed == expected_base.name {
            return Ok(());
        }

        self.rename_from_internal(&expected_base, Some(expected_path), &trimmed)
    }

    /// 基于显式观察基准重命名主题并移动磁盘文件，防止过期改名覆盖同名新主题或他例并发编辑。
    pub fn rename_from(
        &self,
        expected_base: &TextTheme,
        new_name: &str,
    ) -> Result<(), ThemeStoreError> {
        let trimmed = new_name.trim().to_owned();

        if trimmed.is_empty() || self.is_preset(expected_base) || trimmed == expected_base.name {
            return Ok(());
        }

        self.rename_from_internal(expected_base, None, &trimmed)
    }

    /// 在目录排他锁内核对源主题身份 / 内容基准与最新磁盘目录重名占用，并安全完成大小写或跨文件重命名。
    fn rename_from_internal(
        &self,
        expected_base: &TextTheme,
        expected_path: Option<PathBuf>,
        trimmed: &str,
    ) -> Result<(), ThemeStoreError> {
        let expected_displayed = self.displayed_with_presets(expected_base);

        let (result, should_emit, sync_selection) = self.with_directory_lock(|| {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let path = expected_path
                .or_else(|| guard.files.get(&expected_base.id).cloned())
                .unwrap_or_else(|| {
                    self.directory
                        .join(TextTheme::file_name(&expected_base.name))
                });

            let source_matches = fs::read(&path)
                .ok()
                .and_then(|bytes| TextTheme::decode_standard(&bytes).ok())
                .is_some_and(|disk_theme| {
                    disk_theme.id == expected_base.id
                        && disk_theme.name == expected_base.name
                        && self.displayed_with_presets(&disk_theme) == expected_displayed
                });

            if !source_matches {
                let _ = self.reload_locked(&mut guard, true);
                return Ok((Err(ThemeStoreError::Conflict), true, true));
            }

            // 基于最新磁盘目录核对目标名称与目标文件名占用，防止覆盖并发新建主题。
            let reloaded = self.reload_locked(&mut guard, false);

            let still_matches = guard
                .themes
                .iter()
                .find(|item| item.id == expected_base.id)
                .is_some_and(|item| {
                    item.name == expected_base.name
                        && self.displayed_with_presets(item) == expected_displayed
                })
                && guard
                    .files
                    .get(&expected_base.id)
                    .is_some_and(|current_path| current_path == &path);

            if !still_matches {
                return Ok((Err(ThemeStoreError::Conflict), true, true));
            }

            if Self::is_name_in_use(&guard, trimmed, Some(&expected_base.id)) {
                return Ok((
                    Err(ThemeStoreError::NameInUse(trimmed.to_owned())),
                    reloaded,
                    false,
                ));
            }

            let mut updated = expected_base.clone();
            updated.name = trimmed.to_owned();
            let bytes = updated.encoded()?;
            let destination = self.directory.join(TextTheme::file_name(trimmed));

            if Self::same_file(&path, &destination) {
                atomic_write_file(&path, &bytes, false)?;

                if destination.file_name() != path.file_name() {
                    fs::rename(&path, &destination)?;
                }
            } else {
                // 目标为不同文件名时强制 `create_new = true` 写盘，写成功后才删除旧文件。
                atomic_write_file(&destination, &bytes, true)?;
                fs::remove_file(&path)?;
            }

            guard.file_fingerprints.remove(&path);

            let dest_fp = Self::file_fingerprint(&destination);

            if dest_fp.is_some() {
                guard.file_fingerprints.insert(destination.clone(), dest_fp);
            } else {
                guard.has_scanned = false;
            }

            guard.files.insert(updated.id.clone(), destination.clone());
            guard.themes.retain(|item| item.id != updated.id);
            guard.themes.push(updated);
            Self::sort_themes(&mut guard.themes);
            guard
                .invalid_files
                .retain(|invalid| !Self::same_file(invalid, &destination));
            guard.revision = guard.revision.wrapping_add(1);

            Ok((Ok(()), true, false))
        })?;

        if sync_selection {
            self.sync_selection_from_persistence();
        }

        if should_emit {
            self.emit_changed();
        }

        result
    }

    /// 删除指定主题文件；入锁前捕获本实例内存基准，若磁盘文件已被并发替换或修改则刷新内存并返回 `Conflict`。
    pub fn delete(&self, identifier: &str) -> Result<(), ThemeStoreError> {
        let observed = {
            let guard = self.state.lock().expect("theme lock poisoned");
            guard
                .themes
                .iter()
                .find(|item| item.id == identifier)
                .cloned()
        };

        if let Some(expected_base) = observed {
            return self.delete_theme(&expected_base);
        }

        if !self.directory.is_dir() {
            return Ok(());
        }

        let (found_unseen, reloaded) = self.with_directory_lock(|| {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let reloaded = self.reload_locked(&mut guard, false);
            let found = guard.themes.iter().any(|item| item.id == identifier);
            Ok((found, reloaded))
        })?;

        if found_unseen {
            self.sync_selection_from_persistence();
            self.emit_changed();
            return Err(ThemeStoreError::Conflict);
        }

        if reloaded {
            self.sync_selection_from_persistence();
            self.emit_changed();
        }

        Ok(())
    }

    /// 基于确认删除时冻结的主题快照删除文件；磁盘身份或内容已偏离基准时刷新内存与外观选择并返回 `Conflict`。
    pub fn delete_theme(&self, expected_base: &TextTheme) -> Result<(), ThemeStoreError> {
        if self.is_preset(expected_base) {
            return Ok(());
        }

        let expected_displayed = self.displayed_with_presets(expected_base);

        let outcome = self.with_directory_lock(|| {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let path = guard
                .files
                .get(&expected_base.id)
                .cloned()
                .unwrap_or_else(|| {
                    self.directory
                        .join(TextTheme::file_name(&expected_base.name))
                });

            let disk_matches = fs::read(&path)
                .ok()
                .and_then(|bytes| TextTheme::decode_standard(&bytes).ok())
                .is_some_and(|disk_theme| {
                    disk_theme.id == expected_base.id
                        && self.displayed_with_presets(&disk_theme) == expected_displayed
                });

            if !disk_matches {
                let _ = self.reload_locked(&mut guard, true);
                return Ok(Err(ThemeStoreError::Conflict));
            }

            fs::remove_file(&path)?;
            guard.files.remove(&expected_base.id);
            guard.themes.retain(|item| item.id != expected_base.id);
            guard.file_fingerprints.remove(&path);
            guard.revision = guard.revision.wrapping_add(1);
            Ok(Ok(()))
        })?;

        match outcome {
            Ok(()) => {
                // 仅当持久化端口中仍指向被删主题标识时才清理对应外观选择，避免误清他例新选主题。
                if self.persistence.string(Self::LIGHT_KEY).as_deref()
                    == Some(expected_base.id.as_str())
                {
                    self.persistence.remove_object(Self::LIGHT_KEY);
                }

                if self.persistence.string(Self::DARK_KEY).as_deref()
                    == Some(expected_base.id.as_str())
                {
                    self.persistence.remove_object(Self::DARK_KEY);
                }

                self.sync_selection_from_persistence();
                self.emit_changed();
                Ok(())
            }

            Err(ThemeStoreError::Conflict) => {
                self.sync_selection_from_persistence();
                self.emit_changed();
                Err(ThemeStoreError::Conflict)
            }

            Err(error) => Err(error),
        }
    }

    /// 两阶段主题导入阶段 1：读取并固定外部主题内容，在目录锁内刷新状态并判重；
    /// 无冲突时直接以 `create_new = true` 落盘，存在重名占用时返回绑定目标路径与原基准的确认凭证。
    pub fn prepare_import(&self, path: &Path) -> Result<ThemeImportPreparation, ThemeStoreError> {
        let bytes = fs::read(path).map_err(|_| ThemeStoreError::InvalidFile)?;
        let mut incoming = TextTheme::decode_standard(&bytes)?;
        incoming.name = incoming.name.trim().to_owned();

        let (result, should_emit) = self.with_directory_lock(|| {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            let reloaded = self.reload_locked(&mut guard, false);

            let existing = guard
                .themes
                .iter()
                .find(|item| Self::name_key(&item.name) == Self::name_key(&incoming.name))
                .cloned();
            let standard = self.directory.join(TextTheme::file_name(&incoming.name));

            if let Some(found) = existing {
                let destination = guard.files.get(&found.id).cloned().unwrap_or(standard);
                let baseline = PendingThemeReplaceBaseline::ValidTheme {
                    id: found.id.clone(),
                    name: found.name.clone(),
                    displayed: self.displayed_with_presets(&found),
                };

                return Ok((
                    Ok(ThemeImportPreparation::NeedsConfirmation(Box::new(
                        PendingThemeReplace {
                            incoming,
                            destination,
                            baseline,
                        },
                    ))),
                    reloaded,
                ));
            }

            if let Some(invalid_dest) = guard
                .invalid_files
                .iter()
                .find(|invalid_path| Self::same_file(invalid_path, &standard))
                .cloned()
            {
                let raw_bytes = fs::read(&invalid_dest)?;
                let baseline = PendingThemeReplaceBaseline::InvalidFile { raw_bytes };

                return Ok((
                    Ok(ThemeImportPreparation::NeedsConfirmation(Box::new(
                        PendingThemeReplace {
                            incoming,
                            destination: invalid_dest,
                            baseline,
                        },
                    ))),
                    reloaded,
                ));
            }

            let destination = if guard
                .files
                .values()
                .any(|existing_path| Self::same_file(existing_path, &standard))
            {
                let unique = Self::unique_name(&incoming.name, |name| {
                    Self::is_name_in_use(&guard, name, None)
                });
                self.directory.join(TextTheme::file_name(&unique))
            } else {
                standard
            };

            if guard.themes.iter().any(|item| item.id == incoming.id) {
                incoming.id = generate_uuid_v4_upper();
            }

            self.write_locked(&mut guard, incoming.clone(), &destination, true)?;
            Ok((Ok(ThemeImportPreparation::Imported(incoming)), true))
        })?;

        if should_emit {
            self.emit_changed();
        }

        result
    }

    /// 两阶段主题导入阶段 2：在目录排他锁内重读并核对原目标路径与基准未发生并发变更后，
    /// 写入阶段 1 固定的待导入主题内容；目标已删、改名或内容偏离基准时刷新状态并返回 `Conflict`。
    pub fn confirm_import(
        &self,
        pending: &PendingThemeReplace,
    ) -> Result<TextTheme, ThemeStoreError> {
        let (result, should_emit, sync_selection) = self.with_directory_lock(|| {
            let mut guard = self.state.lock().expect("theme lock poisoned");

            let current_bytes = match fs::read(&pending.destination) {
                Ok(bytes) => bytes,

                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    let _ = self.reload_locked(&mut guard, true);
                    return Ok((Err(ThemeStoreError::Conflict), true, true));
                }

                Err(err) => return Err(ThemeStoreError::from(err)),
            };

            let _ = self.reload_locked(&mut guard, false);
            let incoming_name_key = Self::name_key(&pending.incoming.name);

            match &pending.baseline {
                PendingThemeReplaceBaseline::ValidTheme {
                    id,
                    name,
                    displayed,
                } => {
                    let matches_disk =
                        TextTheme::decode_standard(&current_bytes)
                            .ok()
                            .is_some_and(|disk_theme| {
                                disk_theme.id == *id
                                    && disk_theme.name == *name
                                    && self.displayed_with_presets(&disk_theme) == *displayed
                            });
                    let still_mapped = guard
                        .files
                        .get(id)
                        .is_some_and(|mapped| mapped == &pending.destination);
                    let other_occupies_name = guard.themes.iter().any(|item| {
                        item.id != *id && Self::name_key(&item.name) == incoming_name_key
                    });

                    if !matches_disk || !still_mapped || other_occupies_name {
                        let _ = self.reload_locked(&mut guard, true);
                        return Ok((Err(ThemeStoreError::Conflict), true, true));
                    }

                    let mut theme = pending.incoming.clone();
                    theme.id = id.clone();
                    self.write_locked(&mut guard, theme.clone(), &pending.destination, false)?;
                    Ok((Ok(theme), true, false))
                }

                PendingThemeReplaceBaseline::InvalidFile { raw_bytes } => {
                    let bytes_match = current_bytes == *raw_bytes;
                    let occupied_by_valid_theme = guard
                        .themes
                        .iter()
                        .any(|item| Self::name_key(&item.name) == incoming_name_key)
                        || guard
                            .files
                            .values()
                            .any(|mapped| Self::same_file(mapped, &pending.destination));

                    if !bytes_match || occupied_by_valid_theme {
                        let _ = self.reload_locked(&mut guard, true);
                        return Ok((Err(ThemeStoreError::Conflict), true, true));
                    }

                    let mut theme = pending.incoming.clone();

                    if guard.themes.iter().any(|item| item.id == theme.id) {
                        theme.id = generate_uuid_v4_upper();
                    }

                    self.write_locked(&mut guard, theme.clone(), &pending.destination, false)?;
                    Ok((Ok(theme), true, false))
                }
            }
        })?;

        if sync_selection {
            self.sync_selection_from_persistence();
        }

        if should_emit {
            self.emit_changed();
        }

        result
    }

    /// 导入外部主题文件到主题目录；`replacing = false` 遇重名时登记覆盖基准并返回 `FileExists`，
    /// `replacing = true` 必须消费并校验此前登记的基准，无基准或目标已变更时刷新状态并返回 `Conflict`。
    pub fn import_theme(&self, path: &Path, replacing: bool) -> Result<TextTheme, ThemeStoreError> {
        if !replacing {
            return match self.prepare_import(path)? {
                ThemeImportPreparation::Imported(theme) => Ok(theme),

                ThemeImportPreparation::NeedsConfirmation(pending) => {
                    let destination = pending.destination.clone();
                    let mut guard = self.state.lock().expect("theme lock poisoned");
                    guard.pending_imports.insert(path.to_path_buf(), *pending);
                    Err(ThemeStoreError::FileExists(destination))
                }
            };
        }

        let pending = {
            let mut guard = self.state.lock().expect("theme lock poisoned");
            guard.pending_imports.remove(path)
        };

        let Some(pending) = pending else {
            let _ = self.reload();
            return Err(ThemeStoreError::Conflict);
        };

        self.confirm_import(&pending)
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

    /// 在主题目录排他锁下执行写操作临界区，按需创建缺失目录并将系统锁错误映射为 `ThemeStoreError::Io`。
    fn with_directory_lock<T>(
        &self,
        action: impl FnOnce() -> Result<T, ThemeStoreError>,
    ) -> Result<T, ThemeStoreError> {
        with_storage_dir_lock(&self.directory, action)?
    }

    /// 在持锁状态下扫描目录并处理同名与同标识冲突；非强制模式下若全部文件元数据指纹未变化则直接跳过文件读取与 JSON 解析。
    fn reload_locked(&self, guard: &mut ThemeState, force: bool) -> bool {
        let mut urls = Vec::new();
        let mut current_fingerprints = BTreeMap::new();

        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,

            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let changed = !guard.themes.is_empty() || !guard.invalid_files.is_empty();
                guard.themes.clear();
                guard.invalid_files.clear();
                guard.files.clear();
                guard.file_fingerprints.clear();
                guard.has_scanned = true;
                guard.needs_locked_repair = false;

                if changed {
                    guard.revision = guard.revision.wrapping_add(1);
                }

                return changed;
            }

            // 读取目录遇到权限不足或暂时性 I/O 错误时保留既有内存状态，避免误清空主题列表。
            Err(_) => return false,
        };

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
                current_fingerprints.insert(path.clone(), Self::file_fingerprint(&path));
                urls.push(path);
            }
        }

        if !force
            && !guard.needs_locked_repair
            && guard.has_scanned
            && guard.file_fingerprints == current_fingerprints
        {
            return false;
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
        let mut all_repairs_succeeded = true;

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
                    all_repairs_succeeded = false;
                    invalid.push(path);
                    continue;
                }

                current_fingerprints.insert(path.clone(), Self::file_fingerprint(&path));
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
        guard.file_fingerprints = current_fingerprints;
        guard.has_scanned = true;
        guard.needs_locked_repair = !all_repairs_succeeded;

        if changed {
            guard.revision = guard.revision.wrapping_add(1);
        }

        changed
    }

    /// 主题目录取锁失败时的纯只读扫描：解码现有文件填充初始内存快照，绝不改写名称、标识或任何磁盘文件。
    fn reload_readonly_unlocked(&self, guard: &mut ThemeState) -> bool {
        let mut urls = Vec::new();
        let mut current_fingerprints = BTreeMap::new();

        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(_) => {
                guard.needs_locked_repair = true;
                return false;
            }
        };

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
                current_fingerprints.insert(path.clone(), Self::file_fingerprint(&path));
                urls.push(path);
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

        let mut loaded_files: HashMap<String, PathBuf> = HashMap::new();
        let mut loaded: Vec<TextTheme> = Vec::new();

        // 同 ID 候选仅按优先级保留首项避免 `files` 索引碰撞，既不伪造新 ID 也不改写任何磁盘文件。
        for (path, theme) in candidates {
            if loaded_files.contains_key(&theme.id) {
                continue;
            }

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
        guard.file_fingerprints = current_fingerprints;
        guard.has_scanned = true;
        guard.needs_locked_repair = true;

        if changed {
            guard.revision = guard.revision.wrapping_add(1);
        }

        changed
    }

    /// 退役较早版本的 Default / Default (Dark)：未修改则删除，已修改则保留并在未选主题时登记外观选中更新。
    fn retire_legacy_defaults_locked(
        &self,
        guard: &mut ThemeState,
        pending_selections: &mut Vec<(String, bool)>,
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
                    if dark {
                        guard.dark_theme_id = Some(theme.id.clone());
                    } else {
                        guard.light_theme_id = Some(theme.id.clone());
                    }

                    pending_selections.push((theme.id.clone(), dark));
                    changed = true;
                }

                continue;
            }

            fs::remove_file(&path)?;
            guard.files.remove(&theme.id);
            guard.themes.retain(|item| item.id != theme.id);
            guard.file_fingerprints.remove(&path);
            guard.revision = guard.revision.wrapping_add(1);
            changed = true;
        }

        Ok(changed)
    }

    /// 持锁写回单个主题文件并更新内存索引、列表与文件指纹缓存。
    fn write_locked(
        &self,
        guard: &mut ThemeState,
        theme: TextTheme,
        path: &Path,
        create_new: bool,
    ) -> Result<(), ThemeStoreError> {
        let bytes = theme.encoded()?;
        atomic_write_file(path, &bytes, create_new)?;

        let fp = Self::file_fingerprint(path);

        if fp.is_some() {
            guard.file_fingerprints.insert(path.to_path_buf(), fp);
        } else {
            guard.has_scanned = false;
        }

        guard.files.insert(theme.id.clone(), path.to_path_buf());
        guard.themes.retain(|item| item.id != theme.id);
        guard.themes.push(theme);
        Self::sort_themes(&mut guard.themes);

        guard
            .invalid_files
            .retain(|invalid| !Self::same_file(invalid, path));
        guard.revision = guard.revision.wrapping_add(1);
        Ok(())
    }

    /// 在目录锁外更新指定外观选中的主题标识并写入持久化端口，避免持有主题目录锁期间反向获取持久化存储锁。
    fn persist_selection(&self, identifier: &str, dark: bool) {
        if dark {
            self.persistence
                .set_string(Self::DARK_KEY, identifier.to_owned());
        } else {
            self.persistence
                .set_string(Self::LIGHT_KEY, identifier.to_owned());
        }

        let mut guard = self.state.lock().expect("theme lock poisoned");

        if dark {
            if guard.dark_theme_id.as_deref() != Some(identifier) {
                guard.dark_theme_id = Some(identifier.to_owned());
                guard.revision = guard.revision.wrapping_add(1);
            }
        } else if guard.light_theme_id.as_deref() != Some(identifier) {
            guard.light_theme_id = Some(identifier.to_owned());
            guard.revision = guard.revision.wrapping_add(1);
        }
    }

    /// 从持久化端口同步浅色与深色外观当前选中的主题标识到内存状态。
    fn sync_selection_from_persistence(&self) {
        let light = self.persistence.string(Self::LIGHT_KEY);
        let dark = self.persistence.string(Self::DARK_KEY);

        let mut guard = self.state.lock().expect("theme lock poisoned");

        if guard.light_theme_id != light || guard.dark_theme_id != dark {
            guard.light_theme_id = light;
            guard.dark_theme_id = dark;
            guard.revision = guard.revision.wrapping_add(1);
        }
    }

    /// 读取单个主题路径的元数据指纹，结合 `symlink_metadata` 与 `metadata` 同时覆盖常规文件、符号链接与悬空链接。
    fn file_fingerprint(path: &Path) -> Option<ThemeFileFingerprint> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;

            let symlink_meta = fs::symlink_metadata(path).ok()?;

            let symlink_identity = if symlink_meta.file_type().is_symlink() {
                Some((
                    symlink_meta.dev(),
                    symlink_meta.ino(),
                    symlink_meta.ctime(),
                    symlink_meta.ctime_nsec(),
                ))
            } else {
                None
            };

            if let Ok(metadata) = fs::metadata(path) {
                Some(ThemeFileFingerprint::Accessible {
                    len: metadata.len(),
                    modified: metadata.modified().ok(),
                    dev: metadata.dev(),
                    ino: metadata.ino(),
                    ctime: metadata.ctime(),
                    ctime_nsec: metadata.ctime_nsec(),
                    symlink_identity,
                })
            } else {
                Some(ThemeFileFingerprint::Inaccessible {
                    dev: symlink_meta.dev(),
                    ino: symlink_meta.ino(),
                    ctime: symlink_meta.ctime(),
                    ctime_nsec: symlink_meta.ctime_nsec(),
                })
            }
        }

        #[cfg(not(unix))]
        {
            fs::symlink_metadata(path).ok()?;

            if let Ok(metadata) = fs::metadata(path) {
                Some(ThemeFileFingerprint::Accessible {
                    len: metadata.len(),
                    modified: metadata.modified().ok(),
                })
            } else {
                Some(ThemeFileFingerprint::Inaccessible {})
            }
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
