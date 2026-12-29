//! 分支自动归档检查周期、归档候选筛选与远端自动获取时间戳存储引擎。

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::navigation::NavRepositoryLocation;
use crate::references::metadata::BranchMetadata;
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};

use super::ports::PersistencePort;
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

        let last = checks.get(&canonical_key).copied().or_else(|| {
            if !is_windows_local_location(repository) {
                return None;
            }

            checks
                .iter()
                .filter(|(entry_key, value)| {
                    value.is_finite()
                        && matches_canonical_windows_storage_key(entry_key, &canonical_key)
                })
                .map(|(_, value)| *value)
                .reduce(f64::max)
        });

        let Some(last) = last else {
            return true;
        };

        now_unix_secs - last >= Self::INTERVAL_SECS
    }

    /// 记录指定仓库本次检查自动归档的时刻；在写锁内按单调不倒退语义仅在时间戳更新时写入，
    /// 并在存在历史异形 Windows 路径键时单调合入规范键后清理旧键。
    pub fn record_check(
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
        now_unix_secs: f64,
    ) {
        if !now_unix_secs.is_finite() {
            return;
        }

        let canonical_key = canonical_repository_storage_key(repository);

        if is_windows_local_location(repository)
            && let Some(checks) = persistence.double_dictionary(Self::LAST_CHECK_KEY)
        {
            let mut legacy_keys = Vec::new();
            let mut legacy_max: Option<f64> = None;

            for (entry_key, value) in checks {
                if entry_key != canonical_key
                    && matches_canonical_windows_storage_key(&entry_key, &canonical_key)
                {
                    if value.is_finite() {
                        legacy_max = Some(legacy_max.map_or(value, |current| current.max(value)));
                    }

                    legacy_keys.push(entry_key);
                }
            }

            if !legacy_keys.is_empty() {
                legacy_keys.sort();

                let effective_ts =
                    legacy_max.map_or(now_unix_secs, |existing| existing.max(now_unix_secs));

                // 先落盘规范键再清理历史异形键，防止中途故障丢失时间戳。
                persistence.set_monotonic_max_double_dictionary_entry(
                    Self::LAST_CHECK_KEY,
                    &canonical_key,
                    effective_ts,
                );

                for legacy_key in legacy_keys {
                    persistence.set_double_dictionary_entry(
                        Self::LAST_CHECK_KEY,
                        &legacy_key,
                        None,
                    );
                }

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

        if let Some(timestamp) = all
            .get(&canonical_key)
            .and_then(|times| times.get(remote))
            .copied()
        {
            return Some(timestamp);
        }

        if !is_windows_local_location(repository) {
            return None;
        }

        all.iter()
            .filter(|(outer_key, _)| {
                matches_canonical_windows_storage_key(outer_key, &canonical_key)
            })
            .filter_map(|(_, times)| times.get(remote).copied())
            .filter(|value| value.is_finite())
            .reduce(f64::max)
    }

    /// 记下指定远端开始获取的时间戳（Unix 秒）；在写锁内按单调不倒退语义仅在时间戳更新时写入，
    /// 并在存在历史异形 Windows 路径键时合并保留同仓库全部远端后清理旧键。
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

        if is_windows_local_location(repository)
            && let Some(all) = persistence.nested_double_dictionary(Self::KEY)
        {
            let mut legacy_entries: Vec<(String, Vec<String>)> = Vec::new();
            let mut merged_remotes: BTreeMap<String, f64> = BTreeMap::new();
            merged_remotes.insert(remote.to_owned(), at_unix_secs);

            for (outer_key, inner_map) in all {
                if outer_key != canonical_key
                    && matches_canonical_windows_storage_key(&outer_key, &canonical_key)
                {
                    let mut inner_keys: Vec<String> = inner_map.keys().cloned().collect();
                    inner_keys.sort();

                    for (legacy_remote, ts) in inner_map {
                        if ts.is_finite() {
                            merged_remotes
                                .entry(legacy_remote)
                                .and_modify(|current| *current = current.max(ts))
                                .or_insert(ts);
                        }
                    }

                    legacy_entries.push((outer_key, inner_keys));
                }
            }

            if !legacy_entries.is_empty() {
                legacy_entries.sort_by(|left, right| left.0.cmp(&right.0));

                // 先将本次记录与旧键上的其他远端单调合入规范键，再逐一清理旧键。
                for (remote_name, ts) in merged_remotes {
                    persistence.set_monotonic_max_nested_double_dictionary_entry(
                        Self::KEY,
                        &canonical_key,
                        &remote_name,
                        ts,
                    );
                }

                let mut empty_legacy_outers: Vec<String> = Vec::new();

                for (legacy_outer, inner_keys) in legacy_entries {
                    if inner_keys.is_empty() {
                        empty_legacy_outers.push(legacy_outer);
                        continue;
                    }

                    for inner_key in inner_keys {
                        persistence.set_nested_double_dictionary_entry(
                            Self::KEY,
                            &legacy_outer,
                            &inner_key,
                            None,
                        );
                    }
                }

                if !empty_legacy_outers.is_empty() {
                    persistence.update_nested_double_dictionary(Self::KEY, &mut |mut current| {
                        let mut changed = false;

                        for empty_outer in &empty_legacy_outers {
                            if current.get(empty_outer).is_some_and(HashMap::is_empty) {
                                current.remove(empty_outer);
                                changed = true;
                            }
                        }

                        changed.then_some(current)
                    });
                }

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
                    return all.remove(&canonical_key);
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
