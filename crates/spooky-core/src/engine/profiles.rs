//! 用户提交人身份档案的读取、重复校验与跨窗口持久化引擎。

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use unicode_general_category::{GeneralCategory, get_general_category};

use super::ports::{
    CoreEngineEvent, DataLoadState, DataMutationDecision, DataUpdateStatus, DecodedLoad,
    EngineEventBus, PersistencePort, RawDataEntry,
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

/// 跨窗口共享的用户身份档案存储引擎。
pub struct UserProfilesEngine {
    /// 读写持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 受互斥锁保护的档案列表。
    profiles: Mutex<Vec<UserProfile>>,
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

        Self {
            persistence,
            event_bus,
            profiles: Mutex::new(loaded),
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

    /// 保存档案：在存储写锁内基于最新持久化列表校验重复后裁剪标题首尾空白，同 `id` 原位替换，否则追加末尾并广播事件；损坏载荷受保护不覆盖。
    pub fn save(&self, mut profile: UserProfile) -> Result<UserProfile, UserProfileDuplicate> {
        let mut outcome: Result<UserProfile, UserProfileDuplicate> =
            Err(UserProfileDuplicate::Title);

        let status = {
            let mut guard = self.profiles.lock().expect("user profiles lock poisoned");

            self.persistence
                .try_update_data(Self::KEY, false, &mut |entry| {
                    let mut latest = match entry {
                        RawDataEntry::Missing => Vec::new(),

                        RawDataEntry::Bytes(raw) => {
                            match serde_json::from_slice::<Vec<UserProfile>>(raw) {
                                Ok(decoded) => decoded,
                                Err(_) => return DataMutationDecision::ProtectCorrupted,
                            }
                        }

                        RawDataEntry::Unusable => return DataMutationDecision::ProtectCorrupted,
                    };

                    if let Some(duplicate) = Self::find_duplicate(&profile, &latest) {
                        *guard = latest;
                        outcome = Err(duplicate);
                        return DataMutationDecision::Unchanged;
                    }

                    profile.title = trim_whitespaces(&profile.title).to_owned();

                    if let Some(existing) = latest
                        .iter_mut()
                        .find(|item| item.id.eq_ignore_ascii_case(&profile.id))
                    {
                        *existing = profile.clone();
                    } else {
                        latest.push(profile.clone());
                    }

                    let Ok(encoded) = serde_json::to_vec(&latest) else {
                        return DataMutationDecision::Unchanged;
                    };

                    *guard = latest;
                    outcome = Ok(profile.clone());
                    DataMutationDecision::Write(encoded)
                })
        };

        if status == DataUpdateStatus::Protected {
            return Err(UserProfileDuplicate::Title);
        }

        let saved = outcome?;
        self.emit_changed();
        Ok(saved)
    }

    /// 删除指定标识的身份档案；在存储写锁内基于最新列表移除，仅影响档案列表，不改仓库配置；损坏载荷受保护不覆盖。
    pub fn delete(&self, id: &str) {
        let mut removed = false;

        {
            let mut guard = self.profiles.lock().expect("user profiles lock poisoned");

            let _ = self
                .persistence
                .try_update_data(Self::KEY, false, &mut |entry| {
                    let mut latest = match entry {
                        RawDataEntry::Missing => {
                            *guard = Vec::new();
                            return DataMutationDecision::Unchanged;
                        }

                        RawDataEntry::Bytes(raw) => {
                            match serde_json::from_slice::<Vec<UserProfile>>(raw) {
                                Ok(decoded) => decoded,
                                Err(_) => return DataMutationDecision::ProtectCorrupted,
                            }
                        }

                        RawDataEntry::Unusable => return DataMutationDecision::ProtectCorrupted,
                    };

                    let before = latest.len();
                    latest.retain(|item| !item.id.eq_ignore_ascii_case(id));
                    *guard = latest.clone();

                    if latest.len() == before {
                        DataMutationDecision::Unchanged
                    } else if let Ok(encoded) = serde_json::to_vec(&latest) {
                        removed = true;
                        DataMutationDecision::Write(encoded)
                    } else {
                        DataMutationDecision::Unchanged
                    }
                });
        }

        if removed {
            self.emit_changed();
        }
    }

    /// 从持久化端口重新加载身份档案列表；损坏或不可用时保持现有列表不变，内容变化时广播变更事件。
    pub fn reload(&self) -> Vec<UserProfile> {
        let loaded = Self::load_from(self.persistence.as_ref());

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
    fn find_duplicate(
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
