//! 用户提交人身份档案的读取、重复校验与跨窗口持久化引擎。

use std::fmt;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use unicode_general_category::{GeneralCategory, get_general_category};

use super::file_persistence::StorageBucket;
use super::ports::{
    ActiveEngineWriteGuard, CoreEngineEvent, DataLoadState, DataUpdateStatus, DecodedLoad,
    EngineEventBus, PendingProfileOp, PersistenceDisposition, PersistencePort, RawDataEntry,
    SettlementObserver, StructuredCollectionOp, StructuredMutationDecision,
};
use super::wire::generate_uuid_v4_upper;

/// 一组可套用到仓库的提交人身份，本机与服务器仓库共用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserProfile {
    /// 档案的稳定标识。
    pub id: String,

    /// 列表与菜单中显示的档案标题。
    pub title: String,

    /// 写入 `user.name` 的姓名。
    pub name: String,

    /// 写入 `user.email` 的邮箱。
    pub email: String,

    /// 写入 `user.signingkey` 的签名密钥；为 `None` 时套用档案不改动签名配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<String>,
}

impl UserProfile {
    /// 使用新生成的随机大写 UUID 创建身份档案。
    pub fn new(
        title: impl Into<String>,
        name: impl Into<String>,
        email: impl Into<String>,
        signing_key: Option<String>,
    ) -> Self {
        Self {
            id: generate_uuid_v4_upper(),
            title: title.into(),
            name: name.into(),
            email: email.into(),
            signing_key,
        }
    }
}

/// 档案与其它已有档案的重复类别；存在重复时阻止保存。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserProfileDuplicate {
    /// 标题与另一个档案相同。
    Title,

    /// 姓名与邮箱同时与另一个档案相同。
    Identity,
}

/// 用户身份档案保存或删除操作的失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserProfileError {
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

impl fmt::Display for UserProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateTitle => formatter.write_str("duplicate profile title"),
            Self::DuplicateIdentity => formatter.write_str("duplicate profile identity"),
            Self::CorruptedData => formatter.write_str("corrupted user profiles data"),
            Self::Conflict => formatter.write_str("user profiles conflict"),
            Self::WriteFailed => formatter.write_str("failed to persist user profiles"),
        }
    }
}

impl std::error::Error for UserProfileError {}

/// 用户身份档案保存成功的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileWriteOutcome {
    /// 保存后的档案（标题已裁剪首尾空白）。
    pub profile: UserProfile,

    /// 本次变更的持久化处置结果。
    pub disposition: PersistenceDisposition,
}

/// 跨窗口共享的用户身份档案存储引擎。
pub struct UserProfilesEngine {
    /// 读写持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 受互斥锁保护的档案列表。
    profiles: Arc<Mutex<Vec<UserProfile>>>,

    /// 持久化分桶结算观察者强引用句柄，引擎销毁时自动失效。
    _settlement_observer: Arc<SettlementObserver>,
}

impl UserProfilesEngine {
    /// 持久化键，值为档案数组的 JSON。
    pub const KEY: &'static str = "userProfiles";

    /// 从持久化端口读取初始档案列表；内容损坏时回退为空列表。
    pub fn new(
        persistence: Arc<dyn PersistencePort>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let loaded = match Self::load_from(persistence.as_ref()) {
            DecodedLoad::Valid(records) => records,
            DecodedLoad::Missing | DecodedLoad::Corrupted => Vec::new(),
        };

        let profiles = Arc::new(Mutex::new(loaded));
        let observer_profiles = Arc::clone(&profiles);
        let observer_persistence = Arc::clone(&persistence);
        let observer_bus = event_bus.clone();
        let observer: Arc<SettlementObserver> = Arc::new(move |settled_buckets| {
            if !settled_buckets.contains(&StorageBucket::UserProfiles)
                || ActiveEngineWriteGuard::is_active(&observer_profiles)
                || observer_persistence.has_pending_conflict(Self::KEY)
            {
                return;
            }

            let next = match Self::load_from(observer_persistence.as_ref()) {
                DecodedLoad::Valid(records) => records,
                DecodedLoad::Missing => Vec::new(),
                DecodedLoad::Corrupted => return,
            };

            let changed = {
                let mut guard = observer_profiles
                    .lock()
                    .expect("user profiles lock poisoned");

                if *guard == next {
                    false
                } else {
                    *guard = next;
                    true
                }
            };

            if changed && let Some(bus) = &observer_bus {
                bus.emit(CoreEngineEvent::UserProfilesChanged);
            }
        });

        persistence.register_settlement_observer(Arc::downgrade(&observer));

        Self {
            persistence,
            event_bus,
            profiles,
            _settlement_observer: observer,
        }
    }

    /// 返回当前全部身份档案列表拷贝。
    pub fn profiles(&self) -> Vec<UserProfile> {
        self.profiles
            .lock()
            .expect("user profiles lock poisoned")
            .clone()
    }

    /// 检查目标档案与其它已有档案是否重复：排除同 `id` 自身后，先按裁剪后标题判重，再按姓名与邮箱判重。
    pub fn duplicate_of(&self, profile: &UserProfile) -> Option<UserProfileDuplicate> {
        let guard = self.profiles.lock().expect("user profiles lock poisoned");
        Self::find_duplicate(profile, &guard)
    }

    /// 显式新增身份档案（基准为 `None`）：若同 `id` 已被并发写入不同内容则返回冲突，绝不静默覆盖。
    pub fn create(&self, profile: UserProfile) -> Result<ProfileWriteOutcome, UserProfileError> {
        self.save_with_base(None, profile)
    }

    /// 显式编辑既有身份档案（携带打开编辑框时的基准快照）：若编辑期间已被删除或并发修改则返回冲突，绝不复活已删记录或覆盖他人更新。
    pub fn update(
        &self,
        expected_base: &UserProfile,
        profile: UserProfile,
    ) -> Result<ProfileWriteOutcome, UserProfileError> {
        self.save_with_base(Some(expected_base.clone()), profile)
    }

    /// 保存档案：按当前内存快照推断新增或编辑基准，并在存储写锁内基于最新持久化列表执行一致的基准校验与判重；
    /// 损坏载荷严格返回 `Err(UserProfileError::CorruptedData)`，不修改内存也不广播事件。
    pub fn save(&self, profile: UserProfile) -> Result<ProfileWriteOutcome, UserProfileError> {
        let expected_base = {
            let guard = self.profiles.lock().expect("user profiles lock poisoned");
            guard
                .iter()
                .find(|item| item.id.eq_ignore_ascii_case(&profile.id))
                .cloned()
        };

        self.save_with_base(expected_base, profile)
    }

    /// 在写锁内按与离线重放完全一致的基准判定矩阵执行新增或编辑提交。
    fn save_with_base(
        &self,
        expected_base: Option<UserProfile>,
        mut profile: UserProfile,
    ) -> Result<ProfileWriteOutcome, UserProfileError> {
        profile.title = trim_whitespaces(&profile.title).to_owned();

        let mut validation_error: Option<UserProfileError> = None;
        let mut base_conflict = false;
        let mut next_snapshot: Option<Vec<UserProfile>> = None;
        let mut saved_profile: Option<UserProfile> = None;

        let (status, snapshot_changed) = {
            let mut guard = self.profiles.lock().expect("user profiles lock poisoned");
            let _write_guard = ActiveEngineWriteGuard::enter(&self.profiles);

            let status = self
                .persistence
                .try_update_structured_data(Self::KEY, &mut |entry| {
                    let mut latest = match entry {
                        RawDataEntry::Missing => Vec::new(),

                        RawDataEntry::Bytes(raw) => {
                            match serde_json::from_slice::<Vec<UserProfile>>(raw) {
                                Ok(decoded) => decoded,
                                Err(_) => return StructuredMutationDecision::ProtectCorrupted,
                            }
                        }

                        RawDataEntry::Unusable => {
                            return StructuredMutationDecision::ProtectCorrupted;
                        }
                    };

                    let existing_pos = latest
                        .iter()
                        .position(|item| item.id.eq_ignore_ascii_case(&profile.id));

                    let op_base = match (&expected_base, existing_pos) {
                        (None, None) => {
                            if let Some(duplicate) = Self::find_duplicate(&profile, &latest) {
                                validation_error = Some(match duplicate {
                                    UserProfileDuplicate::Title => UserProfileError::DuplicateTitle,
                                    UserProfileDuplicate::Identity => {
                                        UserProfileError::DuplicateIdentity
                                    }
                                });
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            latest.push(profile.clone());
                            None
                        }

                        (None, Some(pos)) => {
                            if latest[pos] == profile {
                                saved_profile = Some(profile.clone());
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            base_conflict = true;
                            next_snapshot = Some(latest);
                            return StructuredMutationDecision::Unchanged;
                        }

                        (Some(_), None) => {
                            // 编辑期间目标记录已被其他实例删除：同步最新磁盘快照并返回冲突，绝不复活已删记录。
                            base_conflict = true;
                            next_snapshot = Some(latest);
                            return StructuredMutationDecision::Unchanged;
                        }

                        (Some(base), Some(pos)) => {
                            if latest[pos] == profile {
                                saved_profile = Some(profile.clone());
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            if latest[pos] != *base {
                                base_conflict = true;
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            if let Some(duplicate) = Self::find_duplicate(&profile, &latest) {
                                validation_error = Some(match duplicate {
                                    UserProfileDuplicate::Title => UserProfileError::DuplicateTitle,
                                    UserProfileDuplicate::Identity => {
                                        UserProfileError::DuplicateIdentity
                                    }
                                });
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            latest[pos] = profile.clone();
                            Some(base.clone())
                        }
                    };

                    let Ok(encoded) = serde_json::to_vec(&latest) else {
                        validation_error = Some(UserProfileError::WriteFailed);
                        return StructuredMutationDecision::Unchanged;
                    };

                    saved_profile = Some(profile.clone());
                    next_snapshot = Some(latest);

                    StructuredMutationDecision::Write {
                        bytes: encoded,
                        ops: vec![StructuredCollectionOp::UserProfile(
                            PendingProfileOp::Save {
                                base: op_base,
                                next: profile.clone(),
                            },
                        )],
                    }
                });

            if status == DataUpdateStatus::Conflict {
                next_snapshot = match Self::load_from(self.persistence.as_ref()) {
                    DecodedLoad::Valid(records) => Some(records),
                    DecodedLoad::Missing => Some(Vec::new()),
                    DecodedLoad::Corrupted => None,
                };
            }

            let changed = if status != DataUpdateStatus::Protected
                && let Some(snapshot) = next_snapshot
                && *guard != snapshot
            {
                *guard = snapshot;
                true
            } else {
                false
            };

            (status, changed)
        };

        if status == DataUpdateStatus::Protected {
            return Err(UserProfileError::CorruptedData);
        }

        if status == DataUpdateStatus::Conflict || base_conflict {
            if snapshot_changed {
                self.emit_changed();
            }

            return Err(UserProfileError::Conflict);
        }

        if let Some(err) = validation_error {
            if snapshot_changed {
                self.emit_changed();
            }

            return Err(err);
        }

        let disposition = match status {
            DataUpdateStatus::Persisted => PersistenceDisposition::Persisted,
            DataUpdateStatus::WriteFailed => PersistenceDisposition::QueuedPending,
            DataUpdateStatus::Unchanged => PersistenceDisposition::Unchanged,
            DataUpdateStatus::Protected => return Err(UserProfileError::CorruptedData),
            DataUpdateStatus::Conflict => return Err(UserProfileError::Conflict),
        };

        let saved = saved_profile.unwrap_or(profile);

        if snapshot_changed || disposition != PersistenceDisposition::Unchanged {
            self.emit_changed();
        }

        Ok(ProfileWriteOutcome {
            profile: saved,
            disposition,
        })
    }

    /// 基于确认删除时冻结的身份档案快照执行删除；磁盘记录已被修改或移除时同步最新列表并返回 `Err(UserProfileError::Conflict)`。
    pub fn delete_profile(
        &self,
        expected_base: &UserProfile,
    ) -> Result<PersistenceDisposition, UserProfileError> {
        self.delete_with_base(&expected_base.id, Some(expected_base.clone()))
    }

    /// 删除指定标识的身份档案；入锁前捕获本实例内存观察基准，在存储写锁内核对最新持久化列表后移除，
    /// 若磁盘已被并发修改、删除或存在未见同 ID 记录则同步内存并返回 `Err(UserProfileError::Conflict)`。
    pub fn delete(&self, id: &str) -> Result<PersistenceDisposition, UserProfileError> {
        let expected_base = {
            let guard = self.profiles.lock().expect("user profiles lock poisoned");
            guard
                .iter()
                .find(|item| item.id.eq_ignore_ascii_case(id))
                .cloned()
        };

        self.delete_with_base(id, expected_base)
    }

    /// 在写锁内按观察基准核对并删除身份档案，保证直接删除与离线重放语义完全一致。
    fn delete_with_base(
        &self,
        id: &str,
        expected_base: Option<UserProfile>,
    ) -> Result<PersistenceDisposition, UserProfileError> {
        let mut next_snapshot: Option<Vec<UserProfile>> = None;
        let mut serialization_failed = false;
        let mut base_conflict = false;

        let (status, snapshot_changed) = {
            let mut guard = self.profiles.lock().expect("user profiles lock poisoned");
            let _write_guard = ActiveEngineWriteGuard::enter(&self.profiles);

            let status = self
                .persistence
                .try_update_structured_data(Self::KEY, &mut |entry| {
                    let mut latest = match entry {
                        RawDataEntry::Missing => Vec::new(),

                        RawDataEntry::Bytes(raw) => {
                            match serde_json::from_slice::<Vec<UserProfile>>(raw) {
                                Ok(decoded) => decoded,
                                Err(_) => return StructuredMutationDecision::ProtectCorrupted,
                            }
                        }

                        RawDataEntry::Unusable => {
                            return StructuredMutationDecision::ProtectCorrupted;
                        }
                    };

                    let existing_pos = latest
                        .iter()
                        .position(|item| item.id.eq_ignore_ascii_case(id));

                    let removed = match (&expected_base, existing_pos) {
                        (Some(base), Some(pos)) => {
                            if latest[pos] != *base {
                                base_conflict = true;
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            latest.remove(pos)
                        }

                        (Some(_), None) | (None, Some(_)) => {
                            base_conflict = true;
                            next_snapshot = Some(latest);
                            return StructuredMutationDecision::Unchanged;
                        }

                        (None, None) => {
                            next_snapshot = Some(latest);
                            return StructuredMutationDecision::Unchanged;
                        }
                    };

                    let Ok(encoded) = serde_json::to_vec(&latest) else {
                        serialization_failed = true;
                        return StructuredMutationDecision::Unchanged;
                    };

                    next_snapshot = Some(latest);

                    StructuredMutationDecision::Write {
                        bytes: encoded,
                        ops: vec![StructuredCollectionOp::UserProfile(
                            PendingProfileOp::Delete {
                                id: removed.id.clone(),
                                base: removed,
                            },
                        )],
                    }
                });

            if status == DataUpdateStatus::Conflict {
                next_snapshot = match Self::load_from(self.persistence.as_ref()) {
                    DecodedLoad::Valid(records) => Some(records),
                    DecodedLoad::Missing => Some(Vec::new()),
                    DecodedLoad::Corrupted => None,
                };
            }

            let changed = if status != DataUpdateStatus::Protected
                && !serialization_failed
                && let Some(snapshot) = next_snapshot
                && *guard != snapshot
            {
                *guard = snapshot;
                true
            } else {
                false
            };

            (status, changed)
        };

        if status == DataUpdateStatus::Protected {
            return Err(UserProfileError::CorruptedData);
        }

        if status == DataUpdateStatus::Conflict || base_conflict {
            if snapshot_changed {
                self.emit_changed();
            }

            return Err(UserProfileError::Conflict);
        }

        if serialization_failed {
            return Err(UserProfileError::WriteFailed);
        }

        let disposition = match status {
            DataUpdateStatus::Persisted => PersistenceDisposition::Persisted,
            DataUpdateStatus::WriteFailed => PersistenceDisposition::QueuedPending,
            DataUpdateStatus::Unchanged => PersistenceDisposition::Unchanged,
            DataUpdateStatus::Protected => return Err(UserProfileError::CorruptedData),
            DataUpdateStatus::Conflict => return Err(UserProfileError::Conflict),
        };

        if snapshot_changed || disposition != PersistenceDisposition::Unchanged {
            self.emit_changed();
        }

        Ok(disposition)
    }

    /// 从持久化端口重新加载身份档案列表；磁盘载荷完好时同步解除已上报的挂起冲突，损坏或不可用时保持现有列表不变，内容变化时广播变更事件。
    pub fn reload(&self) -> Vec<UserProfile> {
        let loaded = Self::load_from(self.persistence.as_ref());

        if !matches!(loaded, DecodedLoad::Corrupted)
            && self.persistence.has_pending_conflict(Self::KEY)
        {
            self.persistence.clear_pending_for_key(Self::KEY);
        }

        let (changed, snapshot) = {
            let mut guard = self.profiles.lock().expect("user profiles lock poisoned");

            let next = match loaded {
                DecodedLoad::Valid(records) => records,
                DecodedLoad::Missing => Vec::new(),
                DecodedLoad::Corrupted => return guard.clone(),
            };

            if *guard == next {
                (false, guard.clone())
            } else {
                *guard = next.clone();
                (true, next)
            }
        };

        if changed {
            self.emit_changed();
        }

        snapshot
    }

    /// 在给定列表内查找重复项，对齐 Swift `UserProfiles.duplicate(of:in:)`。
    pub(crate) fn find_duplicate(
        profile: &UserProfile,
        existing: &[UserProfile],
    ) -> Option<UserProfileDuplicate> {
        let trimmed_title = trim_whitespaces(&profile.title);

        let others = existing
            .iter()
            .filter(|other| !other.id.eq_ignore_ascii_case(&profile.id));

        if others.clone().any(|other| other.title == trimmed_title) {
            return Some(UserProfileDuplicate::Title);
        }

        if others
            .clone()
            .any(|other| other.name == profile.name && other.email == profile.email)
        {
            return Some(UserProfileDuplicate::Identity);
        }

        None
    }

    /// 从持久化端口按三态规则加载身份档案数组。
    fn load_from(persistence: &dyn PersistencePort) -> DecodedLoad<Vec<UserProfile>> {
        match persistence.data_load_state(Self::KEY) {
            DataLoadState::Missing => DecodedLoad::Missing,

            DataLoadState::Bytes(raw) => match serde_json::from_slice::<Vec<UserProfile>>(&raw) {
                Ok(decoded) => DecodedLoad::Valid(decoded),
                Err(_) => DecodedLoad::Corrupted,
            },

            DataLoadState::Unusable => DecodedLoad::Corrupted,
        }
    }

    /// 向事件总线广播档案变更事件。
    fn emit_changed(&self) {
        if let Some(bus) = &self.event_bus {
            bus.emit(CoreEngineEvent::UserProfilesChanged);
        }
    }
}

/// 裁剪对齐 Foundation `CharacterSet.whitespaces` 的首尾水平空白（空格、制表符与 Unicode `Zs`）。
fn trim_whitespaces(text: &str) -> &str {
    text.trim_matches(|ch: char| {
        ch == '\t' || get_general_category(ch) == GeneralCategory::SpaceSeparator
    })
}
