//! 分支自动归档检查周期、归档候选筛选与远端自动获取时间戳存储引擎。

use std::collections::{HashMap, HashSet};

use crate::navigation::NavRepositoryLocation;
use crate::references::metadata::BranchMetadata;
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};

use super::ports::{DictionaryUpdateStatus, PersistencePort};
use super::settings::EngineSettingsKey;
use super::wire::{EngineRepositoryLocation, windows_path_equivalence_key};

/// 分支自动归档检查与归档建议规则引擎。
pub struct BranchArchivingEngine;

impl BranchArchivingEngine {
    /// 记录各仓库上次检查自动归档的时刻，键为仓库显示路径，值为 Unix 秒。
    pub const LAST_CHECK_KEY: &'static str = "autoArchiveLastCheck";

    /// 自动归档检查周期：一天（86,400 秒）。
    pub const INTERVAL_SECS: f64 = 86_400.0;

    /// 判断指定仓库距上次自动归档检查是否已满一天（无记录时视为已到期）。
    pub fn is_due(
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
        now_unix_secs: f64,
    ) -> bool {
        let Some(checks) = persistence.double_dictionary(Self::LAST_CHECK_KEY) else {
            return true;
        };

        let canonical_key = canonical_repository_storage_key(repository);

        let last = if is_windows_local_location(repository) {
            checks
                .iter()
                .filter(|(entry_key, value)| {
                    value.is_finite()
                        && (entry_key.as_str() == canonical_key.as_str()
                            || matches_canonical_windows_storage_key(entry_key, &canonical_key))
                })
                .map(|(_, value)| *value)
                .reduce(f64::max)
        } else {
            checks
                .get(&canonical_key)
                .copied()
                .filter(|value| value.is_finite())
        };

        let Some(last) = last else {
            return true;
        };

        now_unix_secs - last >= Self::INTERVAL_SECS
    }

    /// 记录指定仓库本次检查自动归档的时刻；在写锁内按单调不倒退语义仅在时间戳更新时写入，
    /// 并在检测到存在历史异形 Windows 路径键时在单次锁内闭包原子合并取最大值写入规范键并移除所有旧键。
    pub fn record_check(
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
        now_unix_secs: f64,
    ) {
        if !now_unix_secs.is_finite() {
            return;
        }

        let canonical_key = canonical_repository_storage_key(repository);

        let has_legacy_keys = is_windows_local_location(repository)
            && persistence
                .double_dictionary(Self::LAST_CHECK_KEY)
                .is_some_and(|checks| {
                    checks.keys().any(|entry_key| {
                        entry_key != &canonical_key
                            && matches_canonical_windows_storage_key(entry_key, &canonical_key)
                    })
                });

        if has_legacy_keys {
            let mut callback_invoked = false;

            let status = persistence.update_double_dictionary_with_status(
                Self::LAST_CHECK_KEY,
                true,
                &mut |mut current| {
                    callback_invoked = true;

                    let legacy_keys: Vec<String> = current
                        .keys()
                        .filter(|entry_key| {
                            entry_key.as_str() != canonical_key.as_str()
                                && matches_canonical_windows_storage_key(entry_key, &canonical_key)
                        })
                        .cloned()
                        .collect();

                    let existing_canonical = current.get(&canonical_key).copied();
                    let mut effective_ts = now_unix_secs;

                    if let Some(canonical_ts) = existing_canonical.filter(|val| val.is_finite()) {
                        effective_ts = effective_ts.max(canonical_ts);
                    }

                    for legacy_key in &legacy_keys {
                        if let Some(legacy_ts) =
                            current.remove(legacy_key).filter(|val| val.is_finite())
                        {
                            effective_ts = effective_ts.max(legacy_ts);
                        }
                    }

                    let canonical_unchanged = existing_canonical
                        .is_some_and(|val| val.is_finite() && val >= effective_ts);

                    if legacy_keys.is_empty() && canonical_unchanged {
                        return None;
                    }

                    current.insert(canonical_key.clone(), effective_ts);
                    Some(current)
                },
            );

            if callback_invoked || status == DictionaryUpdateStatus::Protected {
                return;
            }
        }

        persistence.set_monotonic_max_double_dictionary_entry(
            Self::LAST_CHECK_KEY,
            &canonical_key,
            now_unix_secs,
        );
    }

    /// 判断本地分支在 `now_unix_secs` 时是否早于 `stale_months` 个日历月之前；
    /// 基准分支、非正阈值或缺少更新时间的分支不视为陈旧，恰好落在阈值时刻上也不算陈旧。
    pub fn is_branch_stale(
        condition: &BranchCondition,
        stale_months: i64,
        now_unix_secs: f64,
    ) -> bool {
        if condition.is_base || stale_months <= 0 {
            return false;
        }

        let Some(last_updated) = condition.last_updated else {
            return false;
        };

        let Some(threshold) = subtract_calendar_months(now_unix_secs, stale_months) else {
            return false;
        };

        last_updated < threshold
    }

    /// 筛选建议归档的本地分支：已在托管服务合并或陈旧，且非基准、未置顶、未归档及未被自动归档跳过。
    pub fn candidates(
        snapshot: &ReferenceSnapshot,
        conditions: &HashMap<String, BranchCondition>,
        stale_months: i64,
        automatic: bool,
        merged_on_server: &HashSet<String>,
        now_unix_secs: f64,
    ) -> Vec<RepositoryReference> {
        let default_metadata = BranchMetadata::default();

        let mut matched: Vec<RepositoryReference> = snapshot
            .references
            .iter()
            .filter(|reference| {
                if !reference.is_local() {
                    return false;
                }

                let metadata = snapshot
                    .metadata
                    .get(&reference.id)
                    .unwrap_or(&default_metadata);

                if metadata.is_archived
                    || metadata.is_pinned
                    || (automatic && metadata.skips_auto_archive)
                {
                    return false;
                }

                let Some(condition) = conditions.get(&reference.id) else {
                    return false;
                };

                if condition.is_base {
                    return false;
                }

                merged_on_server.contains(&reference.id)
                    || Self::is_branch_stale(condition, stale_months, now_unix_secs)
            })
            .cloned()
            .collect();

        matched.sort_by(|left, right| left.id.cmp(&right.id));
        matched
    }
}

/// 各远端上次获取时间戳存储引擎：按仓库显示路径与远端名保存 Unix 秒。
pub struct RemoteFetchTimesEngine;

impl RemoteFetchTimesEngine {
    /// 持久化键名，值按仓库显示路径再按远端名记录 Unix 秒。
    pub const KEY: &'static str = EngineSettingsKey::REMOTE_LAST_FETCH;

    /// 读取指定仓库下某远端的上次获取时间戳（Unix 秒）；从未记录过时返回 `None`。
    pub fn last_fetch(
        remote: &str,
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
    ) -> Option<f64> {
        let all = persistence.nested_double_dictionary(Self::KEY)?;
        let canonical_key = canonical_repository_storage_key(repository);

        if !is_windows_local_location(repository) {
            return all
                .get(&canonical_key)
                .and_then(|times| times.get(remote))
                .copied()
                .filter(|value| value.is_finite());
        }

        all.iter()
            .filter(|(outer_key, _)| {
                outer_key.as_str() == canonical_key.as_str()
                    || matches_canonical_windows_storage_key(outer_key, &canonical_key)
            })
            .filter_map(|(_, times)| times.get(remote).copied())
            .filter(|value| value.is_finite())
            .reduce(f64::max)
    }

    /// 记下指定远端开始获取的时间戳（Unix 秒）；在写锁内按单调不倒退语义仅在时间戳更新时写入，
    /// 并在检测到存在历史异形 Windows 路径键时在单次锁内闭包原子合并全部远端并移除所有旧键。
    pub fn record(
        remote: &str,
        repository: &EngineRepositoryLocation,
        at_unix_secs: f64,
        persistence: &dyn PersistencePort,
    ) {
        if !at_unix_secs.is_finite() {
            return;
        }

        let canonical_key = canonical_repository_storage_key(repository);

        let has_legacy_outers = is_windows_local_location(repository)
            && persistence
                .nested_double_dictionary(Self::KEY)
                .is_some_and(|all| {
                    all.keys().any(|outer_key| {
                        outer_key != &canonical_key
                            && matches_canonical_windows_storage_key(outer_key, &canonical_key)
                    })
                });

        if has_legacy_outers {
            let mut callback_invoked = false;

            let status = persistence.update_nested_double_dictionary_with_status(
                Self::KEY,
                true,
                &mut |mut current| {
                    callback_invoked = true;

                    let legacy_outers: Vec<String> = current
                        .keys()
                        .filter(|outer_key| {
                            outer_key.as_str() != canonical_key.as_str()
                                && matches_canonical_windows_storage_key(outer_key, &canonical_key)
                        })
                        .cloned()
                        .collect();

                    let previous_canonical = current.get(&canonical_key).cloned();
                    let mut merged_inner: HashMap<String, f64> = previous_canonical
                        .as_ref()
                        .map(|inner| {
                            inner
                                .iter()
                                .filter(|(_, value)| value.is_finite())
                                .map(|(name, value)| (name.clone(), *value))
                                .collect()
                        })
                        .unwrap_or_default();

                    for legacy_outer in &legacy_outers {
                        if let Some(legacy_inner) = current.remove(legacy_outer) {
                            for (legacy_remote, ts) in legacy_inner {
                                if ts.is_finite() {
                                    merged_inner
                                        .entry(legacy_remote)
                                        .and_modify(|existing| *existing = existing.max(ts))
                                        .or_insert(ts);
                                }
                            }
                        }
                    }

                    merged_inner
                        .entry(remote.to_owned())
                        .and_modify(|existing| *existing = existing.max(at_unix_secs))
                        .or_insert(at_unix_secs);

                    let canonical_unchanged = previous_canonical.as_ref() == Some(&merged_inner);

                    if legacy_outers.is_empty() && canonical_unchanged {
                        return None;
                    }

                    current.insert(canonical_key.clone(), merged_inner);
                    Some(current)
                },
            );

            if callback_invoked || status == DictionaryUpdateStatus::Protected {
                return;
            }
        }

        persistence.set_monotonic_max_nested_double_dictionary_entry(
            Self::KEY,
            &canonical_key,
            remote,
            at_unix_secs,
        );
    }

    /// 筛选本次检查已到期的远端名单；`ignore_interval` 为真时原样返回全部远端。
    pub fn due_remotes(
        remotes: &[String],
        repository: &EngineRepositoryLocation,
        now_unix_secs: f64,
        interval_secs: i64,
        ignore_interval: bool,
        persistence: &dyn PersistencePort,
    ) -> Vec<String> {
        if ignore_interval {
            return remotes.to_vec();
        }

        let canonical_key = canonical_repository_storage_key(repository);
        let is_windows_local = is_windows_local_location(repository);

        let times = persistence
            .nested_double_dictionary(Self::KEY)
            .and_then(|mut all| {
                if !is_windows_local {
                    let filtered: HashMap<String, f64> = all
                        .remove(&canonical_key)?
                        .into_iter()
                        .filter(|(_, ts)| ts.is_finite())
                        .collect();

                    return (!filtered.is_empty()).then_some(filtered);
                }

                let mut merged: HashMap<String, f64> = HashMap::new();

                for (outer_key, inner_map) in all {
                    if outer_key == canonical_key
                        || matches_canonical_windows_storage_key(&outer_key, &canonical_key)
                    {
                        for (remote_name, ts) in inner_map {
                            if ts.is_finite() {
                                merged
                                    .entry(remote_name)
                                    .and_modify(|current| *current = current.max(ts))
                                    .or_insert(ts);
                            }
                        }
                    }
                }

                (!merged.is_empty()).then_some(merged)
            });

        remotes
            .iter()
            .filter(|remote| {
                let Some(last) = times.as_ref().and_then(|map| map.get(remote.as_str())) else {
                    return true;
                };

                now_unix_secs - *last >= interval_secs as f64
            })
            .cloned()
            .collect()
    }
}

/// 判断本机路径字符串是否属于 Windows 路径形态（盘符、UNC、逐字前缀或非 POSIX 含反斜杠路径）。
pub(crate) fn is_windows_repository_path(path: &str) -> bool {
    if NavRepositoryLocation::has_drive_root(path) || NavRepositoryLocation::is_unc_path(path) {
        return true;
    }

    if path.starts_with("//")
        && path
            .as_bytes()
            .get(2)
            .is_some_and(|byte| !matches!(byte, b'/' | b'\\'))
    {
        return true;
    }

    !path.starts_with('/') && path.contains('\\')
}

/// 判断仓库位置是否为 Windows 路径形态的本机仓库。
pub(crate) fn is_windows_local_location(repository: &EngineRepositoryLocation) -> bool {
    matches!(
        repository,
        EngineRepositoryLocation::Local { path } if is_windows_repository_path(path)
    )
}

/// 返回持久化字典与基准归档使用的规范仓库关联键：
/// POSIX 本机路径与远端仓库保持与 `display_path()` 完全一致的字符串；
/// Windows 本机路径形态统一使用 `windows_path_equivalence_key` 消除盘符大小写、斜杠与逐字前缀分裂。
pub(crate) fn canonical_repository_storage_key(repository: &EngineRepositoryLocation) -> String {
    match repository {
        EngineRepositoryLocation::Local { path } if is_windows_repository_path(path) => {
            windows_path_equivalence_key(path)
        }

        _ => repository.display_path(),
    }
}

/// 判断字典中的原始存储键是否为映射到同一 Windows 规范键的条目。
pub(crate) fn matches_canonical_windows_storage_key(entry_key: &str, canonical_key: &str) -> bool {
    is_windows_repository_path(entry_key)
        && windows_path_equivalence_key(entry_key) == canonical_key
}

/// 按持久化规范键语义比较两个仓库位置是否指向同一仓库：
/// Windows 本机路径跨平台统一按等价键判等；POSIX 本机与远端仓库沿用原有规则。
pub(crate) fn repositories_match_for_storage(
    left: &EngineRepositoryLocation,
    right: &EngineRepositoryLocation,
) -> bool {
    if is_windows_local_location(left) || is_windows_local_location(right) {
        is_windows_local_location(left)
            && is_windows_local_location(right)
            && canonical_repository_storage_key(left) == canonical_repository_storage_key(right)
    } else {
        left == right
    }
}

/// 从 Unix 秒时间戳减去指定日历月数（UTC 公历，日期超出目标月天数时夹紧到月末）。
fn subtract_calendar_months(unix_secs: f64, months: i64) -> Option<f64> {
    if !unix_secs.is_finite() || months <= 0 {
        return None;
    }

    let whole_secs = unix_secs.floor() as i64;
    let frac = unix_secs - whole_secs as f64;
    let days = whole_secs.div_euclid(86_400);
    let sec_of_day = whole_secs.rem_euclid(86_400);

    let (year, month, day) = civil_from_days(days);
    let total_months = year
        .checked_mul(12)?
        .checked_add(month - 1)?
        .checked_sub(months)?;
    let target_year = total_months.div_euclid(12);
    let target_month = total_months.rem_euclid(12) + 1;
    let target_day = day.min(days_in_month(target_year, target_month));

    let threshold_days = days_from_civil(target_year, target_month, target_day);
    let threshold_secs = threshold_days
        .checked_mul(86_400)?
        .checked_add(sec_of_day)? as f64
        + frac;

    Some(threshold_secs)
}

/// Howard Hinnant 算法：将自 1970-01-01 起的整数天数转为公历 `(year, month, day)`。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(month <= 2);

    (year, month, day)
}

/// Howard Hinnant 算法：将公历 `(year, month, day)` 转为自 1970-01-01 起的整数天数。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = year - i64::from(month <= 2);
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let yoe = adjusted_year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;

    era * 146_097 + doe - 719_468
}

/// 返回公历指定年月的天数。
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,

        2 => {
            let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if is_leap { 29 } else { 28 }
        }

        _ => 30,
    }
}
