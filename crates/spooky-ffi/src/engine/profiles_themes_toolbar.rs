//! 用户提交身份档案、文本区主题与工具栏自定义按钮引擎的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use spooky_core::engine::ports::PersistencePort;
use spooky_core::engine::profiles::{
    ProfileWriteOutcome, UserProfile, UserProfileDuplicate, UserProfileError, UserProfilesEngine,
};
use spooky_core::engine::themes::{
    FontStyle, PaletteColor, PendingThemeReplace, PendingThemeReplaceBaseline, TextTheme,
    ThemeEngine, ThemeImportPreparation, ThemeStoreError,
};
use spooky_core::engine::toolbar::{CustomToolbarButton, CustomToolbarButtonEngine};

use super::{
    FfiCopyNameFormatter, FfiPersistenceAdapter, FfiPersistenceDisposition, FfiPersistencePort,
    FfiStorageCollectionError, adapt_copy_name_formatter,
};

/// 提交人身份档案的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiUserProfile {
    /// 档案稳定标识。
    pub id: String,

    /// 显示标题。
    pub title: String,

    /// 提交作者姓名。
    pub name: String,

    /// 提交作者邮箱。
    pub email: String,

    /// 可选 GPG / SSH 签名密钥。
    pub signing_key: Option<String>,
}

impl From<UserProfile> for FfiUserProfile {
    fn from(profile: UserProfile) -> Self {
        Self {
            id: profile.id,
            title: profile.title,
            name: profile.name,
            email: profile.email,
            signing_key: profile.signing_key,
        }
    }
}

impl From<FfiUserProfile> for UserProfile {
    fn from(profile: FfiUserProfile) -> Self {
        Self {
            id: profile.id,
            title: profile.title,
            name: profile.name,
            email: profile.email,
            signing_key: profile.signing_key,
        }
    }
}

/// 用户身份档案重复错误类别的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Error)]
pub enum FfiUserProfileDuplicate {
    /// 标题与另一个档案相同。
    Title,

    /// 姓名与邮箱同时与另一个档案相同。
    Identity,
}

impl fmt::Display for FfiUserProfileDuplicate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Title => formatter.write_str("duplicate profile title"),
            Self::Identity => formatter.write_str("duplicate profile identity"),
        }
    }
}

impl std::error::Error for FfiUserProfileDuplicate {}

impl From<UserProfileDuplicate> for FfiUserProfileDuplicate {
    fn from(value: UserProfileDuplicate) -> Self {
        match value {
            UserProfileDuplicate::Title => Self::Title,
            UserProfileDuplicate::Identity => Self::Identity,
        }
    }
}

/// 用户身份档案保存或删除失败原因的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Error)]
pub enum FfiUserProfileError {
    /// 标题与另一个已有档案重复。
    DuplicateTitle,

    /// 姓名与邮箱同时与另一个已有档案重复。
    DuplicateIdentity,

    /// 档案分桶或 JSON 载荷损坏，已保护原文件且未修改内存状态。
    CorruptedData,

    /// 检测到不可自动合并的并发冲突。
    Conflict,

    /// 持久化写入或序列化失败。
    WriteFailed,
}

impl fmt::Display for FfiUserProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        UserProfileError::from(*self).fmt(formatter)
    }
}

impl std::error::Error for FfiUserProfileError {}

impl From<UserProfileError> for FfiUserProfileError {
    fn from(error: UserProfileError) -> Self {
        match error {
            UserProfileError::DuplicateTitle => Self::DuplicateTitle,
            UserProfileError::DuplicateIdentity => Self::DuplicateIdentity,
            UserProfileError::CorruptedData => Self::CorruptedData,
            UserProfileError::Conflict => Self::Conflict,
            UserProfileError::WriteFailed => Self::WriteFailed,
        }
    }
}

impl From<FfiUserProfileError> for UserProfileError {
    fn from(error: FfiUserProfileError) -> Self {
        match error {
            FfiUserProfileError::DuplicateTitle => Self::DuplicateTitle,
            FfiUserProfileError::DuplicateIdentity => Self::DuplicateIdentity,
            FfiUserProfileError::CorruptedData => Self::CorruptedData,
            FfiUserProfileError::Conflict => Self::Conflict,
            FfiUserProfileError::WriteFailed => Self::WriteFailed,
        }
    }
}

/// 用户身份档案保存成功结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiProfileWriteOutcome {
    /// 保存后的档案（标题已裁剪首尾空白）。
    pub profile: FfiUserProfile,

    /// 本次变更的持久化处置结果。
    pub disposition: FfiPersistenceDisposition,
}

impl From<ProfileWriteOutcome> for FfiProfileWriteOutcome {
    fn from(outcome: ProfileWriteOutcome) -> Self {
        Self {
            profile: outcome.profile.into(),
            disposition: outcome.disposition.into(),
        }
    }
}

/// 用户身份档案存储引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiUserProfilesEngine {
    /// 底层用户身份档案引擎。
    inner: Arc<UserProfilesEngine>,
}

impl FfiUserProfilesEngine {
    /// 包装已有身份档案引擎句柄。
    pub(crate) fn from_inner(inner: Arc<UserProfilesEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiUserProfilesEngine {
    /// 独立构造用户身份档案引擎。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(UserProfilesEngine::new(port, None)),
        })
    }

    /// 返回全部身份档案列表拷贝。
    pub fn profiles(&self) -> Vec<FfiUserProfile> {
        self.inner.profiles().into_iter().map(Into::into).collect()
    }

    /// 检查目标档案是否与已有档案冲突。
    pub fn duplicate_of(&self, profile: FfiUserProfile) -> Option<FfiUserProfileDuplicate> {
        self.inner.duplicate_of(&profile.into()).map(Into::into)
    }

    /// 显式新增身份档案并返回规范化结果与持久化处置状态。
    pub fn create(
        &self,
        profile: FfiUserProfile,
    ) -> Result<FfiProfileWriteOutcome, FfiUserProfileError> {
        self.inner
            .create(profile.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 显式编辑既有身份档案（携带打开编辑框时的基准快照），防止过期编辑复活已删记录或覆盖他人更新。
    pub fn update(
        &self,
        expected_base: FfiUserProfile,
        profile: FfiUserProfile,
    ) -> Result<FfiProfileWriteOutcome, FfiUserProfileError> {
        self.inner
            .update(&expected_base.into(), profile.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 保存档案并返回裁剪后的结果与持久化处置状态。
    pub fn save(
        &self,
        profile: FfiUserProfile,
    ) -> Result<FfiProfileWriteOutcome, FfiUserProfileError> {
        self.inner
            .save(profile.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 删除指定标识的身份档案。
    pub fn delete(&self, id: String) -> Result<FfiPersistenceDisposition, FfiUserProfileError> {
        self.inner.delete(&id).map(Into::into).map_err(Into::into)
    }

    /// 基于确认删除时冻结的身份档案快照执行删除，防止并发更新被静默抹除。
    pub fn delete_profile(
        &self,
        expected_base: FfiUserProfile,
    ) -> Result<FfiPersistenceDisposition, FfiUserProfileError> {
        self.inner
            .delete_profile(&expected_base.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 从持久化端口重新加载身份档案列表。
    pub fn reload(&self) -> Vec<FfiUserProfile> {
        self.inner.reload().into_iter().map(Into::into).collect()
    }
}

/// 主题文件读写错误的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiThemeStoreError {
    /// 文件不是可用的主题。
    InvalidFile,

    /// 另一个主题已经使用该名称。
    NameInUse {
        /// 冲突的主题名称。
        name: String,
    },

    /// 导入的目标位置已有同名主题文件。
    FileExists {
        /// 已存在的目标文件路径。
        path: String,
    },

    /// 检测到主题文件已被其它实例并发修改、改名或删除。
    Conflict,

    /// 底层文件系统读写失败。
    Io {
        /// 错误说明。
        message: String,
    },
}

impl fmt::Display for FfiThemeStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFile => ThemeStoreError::InvalidFile.fmt(formatter),
            Self::NameInUse { name } => ThemeStoreError::NameInUse(name.clone()).fmt(formatter),
            Self::FileExists { path } => {
                ThemeStoreError::FileExists(PathBuf::from(path)).fmt(formatter)
            }
            Self::Conflict => ThemeStoreError::Conflict.fmt(formatter),
            Self::Io { message } => ThemeStoreError::Io(message.clone()).fmt(formatter),
        }
    }
}

impl std::error::Error for FfiThemeStoreError {}

impl From<ThemeStoreError> for FfiThemeStoreError {
    fn from(error: ThemeStoreError) -> Self {
        match error {
            ThemeStoreError::InvalidFile => Self::InvalidFile,
            ThemeStoreError::NameInUse(name) => Self::NameInUse { name },
            ThemeStoreError::FileExists(path) => Self::FileExists {
                path: path.to_string_lossy().into_owned(),
            },
            ThemeStoreError::Conflict => Self::Conflict,
            ThemeStoreError::Io(message) => Self::Io { message },
        }
    }
}

/// RGB 十六进制色值与不透明度的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPaletteColor {
    /// `#RRGGBB` 格式色值。
    pub hex: String,

    /// 不透明度（`0.0..=1.0`）。
    pub alpha: f64,
}

impl From<PaletteColor> for FfiPaletteColor {
    fn from(color: PaletteColor) -> Self {
        Self {
            hex: color.hex,
            alpha: color.alpha,
        }
    }
}

impl From<FfiPaletteColor> for PaletteColor {
    fn from(color: FfiPaletteColor) -> Self {
        Self {
            hex: color.hex,
            alpha: color.alpha,
        }
    }
}

/// 语法类别字形的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiFontStyle {
    /// 是否粗体。
    pub bold: bool,

    /// 是否斜体。
    pub italic: bool,
}

impl From<FontStyle> for FfiFontStyle {
    fn from(style: FontStyle) -> Self {
        Self {
            bold: style.bold,
            italic: style.italic,
        }
    }
}

impl From<FfiFontStyle> for FontStyle {
    fn from(style: FfiFontStyle) -> Self {
        Self {
            bold: style.bold,
            italic: style.italic,
        }
    }
}

/// 文本区主题的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiTextTheme {
    /// 主题稳定标识。
    pub id: String,

    /// 主题显示名与文件名基础名。
    pub name: String,

    /// 文本区字体的 PostScript 名称。
    pub font_name: String,

    /// 文本区字号（pt）。
    pub font_size: f64,

    /// 语义配色表。
    pub colors: std::collections::HashMap<String, FfiPaletteColor>,

    /// 各语法类别的字形表。
    pub font_styles: std::collections::HashMap<String, FfiFontStyle>,
}

impl From<TextTheme> for FfiTextTheme {
    fn from(theme: TextTheme) -> Self {
        Self {
            id: theme.id,
            name: theme.name,
            font_name: theme.font_name,
            font_size: theme.font_size,
            colors: theme
                .colors
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
            font_styles: theme
                .font_styles
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
        }
    }
}

impl From<FfiTextTheme> for TextTheme {
    fn from(theme: FfiTextTheme) -> Self {
        Self {
            id: theme.id,
            name: theme.name,
            font_name: theme.font_name,
            font_size: theme.font_size,
            colors: theme
                .colors
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect::<BTreeMap<_, _>>(),
            font_styles: theme
                .font_styles
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect::<BTreeMap<_, _>>(),
        }
    }
}

/// 覆盖导入确认时锁定的原目标基准的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiPendingThemeReplaceBaseline {
    /// 目标位置当前是有效主题，锁定其标识、名称与展示内容基准。
    ValidTheme {
        /// 原目标主题标识。
        id: String,

        /// 原目标主题名称。
        name: String,

        /// 补齐预设色后的原目标展示内容基准。
        displayed: FfiTextTheme,
    },

    /// 目标位置当前是无法解码的同名无效文件，锁定原始字节。
    InvalidFile {
        /// 捕获时刻读取到的目标文件原始字节。
        raw_bytes: Vec<u8>,
    },
}

impl From<PendingThemeReplaceBaseline> for FfiPendingThemeReplaceBaseline {
    fn from(value: PendingThemeReplaceBaseline) -> Self {
        match value {
            PendingThemeReplaceBaseline::ValidTheme {
                id,
                name,
                displayed,
            } => Self::ValidTheme {
                id,
                name,
                displayed: displayed.into(),
            },

            PendingThemeReplaceBaseline::InvalidFile { raw_bytes } => {
                Self::InvalidFile { raw_bytes }
            }
        }
    }
}

impl From<FfiPendingThemeReplaceBaseline> for PendingThemeReplaceBaseline {
    fn from(value: FfiPendingThemeReplaceBaseline) -> Self {
        match value {
            FfiPendingThemeReplaceBaseline::ValidTheme {
                id,
                name,
                displayed,
            } => Self::ValidTheme {
                id,
                name,
                displayed: displayed.into(),
            },

            FfiPendingThemeReplaceBaseline::InvalidFile { raw_bytes } => {
                Self::InvalidFile { raw_bytes }
            }
        }
    }
}

/// 两阶段主题导入不可变覆盖确认凭证的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPendingThemeReplace {
    /// 阶段 1 固定的待导入主题内容。
    pub incoming: FfiTextTheme,

    /// 目标磁盘文件路径。
    pub destination: String,

    /// 捕获时刻目标路径的不可变基准。
    pub baseline: FfiPendingThemeReplaceBaseline,
}

impl From<PendingThemeReplace> for FfiPendingThemeReplace {
    fn from(value: PendingThemeReplace) -> Self {
        Self {
            incoming: value.incoming.into(),
            destination: value.destination.to_string_lossy().into_owned(),
            baseline: value.baseline.into(),
        }
    }
}

impl From<FfiPendingThemeReplace> for PendingThemeReplace {
    fn from(value: FfiPendingThemeReplace) -> Self {
        Self {
            incoming: value.incoming.into(),
            destination: PathBuf::from(value.destination),
            baseline: value.baseline.into(),
        }
    }
}

/// 两阶段主题导入阶段 1 返回结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
#[allow(clippy::large_enum_variant)]
pub enum FfiThemeImportPreparation {
    /// 无同名占用，已直接落盘。
    Imported {
        /// 导入成功的主题。
        theme: FfiTextTheme,
    },

    /// 存在同名占用，需用户确认覆盖。
    NeedsConfirmation {
        /// 绑定目标路径、原基准与固定待导入内容的确认凭证。
        pending: FfiPendingThemeReplace,
    },
}

impl From<ThemeImportPreparation> for FfiThemeImportPreparation {
    fn from(value: ThemeImportPreparation) -> Self {
        match value {
            ThemeImportPreparation::Imported(theme) => Self::Imported {
                theme: theme.into(),
            },

            ThemeImportPreparation::NeedsConfirmation(pending) => Self::NeedsConfirmation {
                pending: (*pending).into(),
            },
        }
    }
}

/// 文本区主题引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiThemeEngine {
    /// 底层文本区主题引擎。
    inner: Arc<ThemeEngine>,
}

impl FfiThemeEngine {
    /// 包装已有主题引擎句柄。
    pub(crate) fn from_inner(inner: Arc<ThemeEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiThemeEngine {
    /// 独立构造文本区主题引擎。
    #[uniffi::constructor]
    pub fn new(
        directory: String,
        persistence: Box<dyn FfiPersistencePort>,
        additional_presets: Vec<FfiTextTheme>,
        copy_name_formatter: Option<Box<dyn FfiCopyNameFormatter>>,
    ) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(ThemeEngine::new(
                PathBuf::from(directory),
                port,
                additional_presets.into_iter().map(Into::into).collect(),
                copy_name_formatter.map(adapt_copy_name_formatter),
                None,
            )),
        })
    }

    /// 主题目录路径。
    pub fn directory(&self) -> String {
        self.inner.directory().to_string_lossy().into_owned()
    }

    /// 返回按名称自然排序后的全部主题列表。
    pub fn themes(&self) -> Vec<FfiTextTheme> {
        self.inner.themes().into_iter().map(Into::into).collect()
    }

    /// 返回无法加载或写回失败的文件路径列表。
    pub fn invalid_files(&self) -> Vec<String> {
        self.inner
            .invalid_files()
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    /// 返回浅色外观当前选中的主题标识。
    pub fn light_theme_id(&self) -> Option<String> {
        self.inner.light_theme_id()
    }

    /// 返回深色外观当前选中的主题标识。
    pub fn dark_theme_id(&self) -> Option<String> {
        self.inner.dark_theme_id()
    }

    /// 判断主题是否为受保护的预设。
    pub fn is_preset(&self, theme: FfiTextTheme) -> bool {
        self.inner.is_preset(&theme.into())
    }

    /// 返回当前状态的单调修订号。
    pub fn revision(&self) -> u64 {
        self.inner.revision()
    }

    /// 重新扫描主题目录，返回可见状态是否发生变化。
    pub fn reload(&self) -> bool {
        self.inner.reload()
    }

    /// 退役旧版默认主题并安装缺失或损坏的预设主题。
    pub fn install_default_themes(&self) -> Result<(), FfiThemeStoreError> {
        self.inner.install_default_themes().map_err(Into::into)
    }

    /// 将指定主题设为浅色或深色外观选中项。
    pub fn select(&self, identifier: String, dark: bool) {
        self.inner.select(&identifier, dark);
    }

    /// 基于内置对应外观主题新建主题并选中。
    pub fn create(
        &self,
        base_name: String,
        dark: bool,
    ) -> Result<FfiTextTheme, FfiThemeStoreError> {
        self.inner
            .create(&base_name, dark)
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 复制指定主题并选中副本。
    pub fn duplicate(
        &self,
        identifier: String,
        dark: bool,
    ) -> Result<Option<FfiTextTheme>, FfiThemeStoreError> {
        self.inner
            .duplicate(&identifier, dark)
            .map(|opt| opt.map(Into::into))
            .map_err(Into::into)
    }

    /// 返回指定主题标识对应的磁盘文件路径。
    pub fn file_path(&self, identifier: String) -> Option<String> {
        self.inner
            .file_path(&identifier)
            .map(|path| path.to_string_lossy().into_owned())
    }

    /// 更新指定主题的字体与配色属性并写回磁盘。
    pub fn update_theme(&self, theme: FfiTextTheme) -> Result<(), FfiThemeStoreError> {
        let converted: TextTheme = theme.into();
        let identifier = converted.id.clone();

        self.inner
            .update(&identifier, move |target| {
                target.font_name = converted.font_name;
                target.font_size = converted.font_size;
                target.colors = converted.colors;
                target.font_styles = converted.font_styles;
            })
            .map_err(Into::into)
    }

    /// 基于显式观察基准更新主题的字体与配色属性并写回磁盘。
    pub fn update_theme_based_on(
        &self,
        expected_base: FfiTextTheme,
        theme: FfiTextTheme,
    ) -> Result<(), FfiThemeStoreError> {
        let base: TextTheme = expected_base.into();
        let converted: TextTheme = theme.into();

        self.inner
            .update_based_on(&base, move |target| {
                target.font_name = converted.font_name;
                target.font_size = converted.font_size;
                target.colors = converted.colors;
                target.font_styles = converted.font_styles;
            })
            .map_err(Into::into)
    }

    /// 重命名主题并移动磁盘文件。
    pub fn rename(&self, identifier: String, new_name: String) -> Result<(), FfiThemeStoreError> {
        self.inner
            .rename(&identifier, &new_name)
            .map_err(Into::into)
    }

    /// 基于显式观察基准重命名主题并移动磁盘文件。
    pub fn rename_from(
        &self,
        expected_base: FfiTextTheme,
        new_name: String,
    ) -> Result<(), FfiThemeStoreError> {
        self.inner
            .rename_from(&expected_base.into(), &new_name)
            .map_err(Into::into)
    }

    /// 删除指定主题文件。
    pub fn delete(&self, identifier: String) -> Result<(), FfiThemeStoreError> {
        self.inner.delete(&identifier).map_err(Into::into)
    }

    /// 基于确认删除时冻结的主题快照删除主题文件。
    pub fn delete_theme(&self, expected_base: FfiTextTheme) -> Result<(), FfiThemeStoreError> {
        self.inner
            .delete_theme(&expected_base.into())
            .map_err(Into::into)
    }

    /// 导入外部主题文件到主题目录。
    pub fn import_theme(
        &self,
        path: String,
        replacing: bool,
    ) -> Result<FfiTextTheme, FfiThemeStoreError> {
        self.inner
            .import_theme(Path::new(&path), replacing)
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 两阶段主题导入阶段 1：读取并固定待导入主题，无冲突直接落盘，存在重名占用时返回确认凭证。
    pub fn prepare_import(
        &self,
        path: String,
    ) -> Result<FfiThemeImportPreparation, FfiThemeStoreError> {
        self.inner
            .prepare_import(Path::new(&path))
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 两阶段主题导入阶段 2：核对原目标路径与基准未发生并发变更后写入阶段 1 固定的待导入主题。
    pub fn confirm_import(
        &self,
        pending: FfiPendingThemeReplace,
    ) -> Result<FfiTextTheme, FfiThemeStoreError> {
        self.inner
            .confirm_import(&pending.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 在内存中补齐预设主题缺失的 `modified` 色并返回展示用主题。
    pub fn displayed(&self, theme: FfiTextTheme) -> FfiTextTheme {
        self.inner.displayed(&theme.into()).into()
    }

    /// 按外观取当前有效主题。
    pub fn current(&self, dark: bool) -> FfiTextTheme {
        self.inner.current(dark).into()
    }
}

/// 返回内置标准主题列表。
#[uniffi::export]
pub fn ffi_text_theme_builtin() -> Vec<FfiTextTheme> {
    TextTheme::builtin()
        .iter()
        .cloned()
        .map(Into::into)
        .collect()
}

/// 计算主题名称对应的文件名。
#[uniffi::export]
pub fn ffi_text_theme_file_name(name: String) -> String {
    TextTheme::file_name(&name)
}

/// 计算调色板颜色沿 RGB 分量等量偏移后的新色值。
#[uniffi::export]
pub fn ffi_palette_color_offset(color: FfiPaletteColor, amount: f64) -> FfiPaletteColor {
    PaletteColor::from(color).offset(amount).into()
}

/// 判断调色板颜色是否为深色（不看透明通道）。
#[uniffi::export]
pub fn ffi_palette_color_is_dark(color: FfiPaletteColor) -> bool {
    PaletteColor::from(color).is_dark()
}

/// 工具栏自定义按钮的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCustomToolbarButton {
    /// 按钮稳定标识。
    pub id: String,

    /// 系统符号名。
    pub symbol: String,

    /// 按钮名称。
    pub name: String,

    /// 点击时在本机执行的脚本。
    pub script: String,
}

impl From<CustomToolbarButton> for FfiCustomToolbarButton {
    fn from(button: CustomToolbarButton) -> Self {
        Self {
            id: button.id,
            symbol: button.symbol,
            name: button.name,
            script: button.script,
        }
    }
}

impl From<FfiCustomToolbarButton> for CustomToolbarButton {
    fn from(button: FfiCustomToolbarButton) -> Self {
        Self {
            id: button.id,
            symbol: button.symbol,
            name: button.name,
            script: button.script,
        }
    }
}

/// 工具栏自定义按钮引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiCustomToolbarButtonEngine {
    /// 底层工具栏自定义按钮引擎。
    inner: Arc<CustomToolbarButtonEngine>,
}

impl FfiCustomToolbarButtonEngine {
    /// 包装已有按钮引擎句柄。
    pub(crate) fn from_inner(inner: Arc<CustomToolbarButtonEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiCustomToolbarButtonEngine {
    /// 独立构造自定义按钮引擎。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(CustomToolbarButtonEngine::new(port, None)),
        })
    }

    /// 返回全部自定义按钮拷贝。
    pub fn buttons(&self) -> Vec<FfiCustomToolbarButton> {
        self.inner.buttons().into_iter().map(Into::into).collect()
    }

    /// 按标识查找自定义按钮。
    pub fn button(&self, id: String) -> Option<FfiCustomToolbarButton> {
        self.inner.button(&id).map(Into::into)
    }

    /// 显式新增自定义工具栏按钮。
    pub fn create(
        &self,
        button: FfiCustomToolbarButton,
    ) -> Result<FfiPersistenceDisposition, FfiStorageCollectionError> {
        self.inner
            .create(button.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 显式编辑既有自定义工具栏按钮（携带打开编辑框时的基准快照），防止过期编辑复活已删记录或覆盖他人更新。
    pub fn update(
        &self,
        expected_base: FfiCustomToolbarButton,
        button: FfiCustomToolbarButton,
    ) -> Result<FfiPersistenceDisposition, FfiStorageCollectionError> {
        self.inner
            .update(&expected_base.into(), button.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 保存按钮（按当前内存快照推断新增或编辑基准）。
    pub fn save(
        &self,
        button: FfiCustomToolbarButton,
    ) -> Result<FfiPersistenceDisposition, FfiStorageCollectionError> {
        self.inner
            .save(button.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 移除指定标识的按钮。
    pub fn remove(
        &self,
        id: String,
    ) -> Result<FfiPersistenceDisposition, FfiStorageCollectionError> {
        self.inner.remove(&id).map(Into::into).map_err(Into::into)
    }

    /// 基于确认删除时冻结的按钮快照执行删除，防止并发更新被静默抹除。
    pub fn remove_button(
        &self,
        expected_base: FfiCustomToolbarButton,
    ) -> Result<FfiPersistenceDisposition, FfiStorageCollectionError> {
        self.inner
            .remove_button(&expected_base.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 从持久化端口重新加载按钮列表。
    pub fn reload(&self) -> Vec<FfiCustomToolbarButton> {
        self.inner.reload().into_iter().map(Into::into).collect()
    }
}
