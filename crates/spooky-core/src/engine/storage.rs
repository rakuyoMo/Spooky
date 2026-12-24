//! 分支自动归档检查周期、归档候选筛选与远端自动获取时间戳存储引擎。

use std::collections::{HashMap, HashSet};

use crate::references::metadata::BranchMetadata;
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};

use super::ports::PersistencePort;
use super::settings::EngineSettingsKey;
use super::wire::EngineRepositoryLocation;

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

        let Some(last) = checks.get(&repository.display_path()) else {
            return true;
        };

        now_unix_secs - *last >= Self::INTERVAL_SECS
    }

    /// 记录指定仓库本次检查自动归档的时刻。
    pub fn record_check(
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
        now_unix_secs: f64,
    ) {
        let mut checks = persistence
            .double_dictionary(Self::LAST_CHECK_KEY)
            .unwrap_or_default();

        checks.insert(repository.display_path(), now_unix_secs);
        persistence.set_double_dictionary(Self::LAST_CHECK_KEY, checks);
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
        let times = all.get(&repository.display_path())?;
        times.get(remote).copied()
    }

    /// 记下指定远端开始获取的时间戳（Unix 秒）。
    pub fn record(
        remote: &str,
        repository: &EngineRepositoryLocation,
        at_unix_secs: f64,
        persistence: &dyn PersistencePort,
    ) {
        let mut all = persistence
            .nested_double_dictionary(Self::KEY)
            .unwrap_or_default();
        let display_path = repository.display_path();
        let times = all.entry(display_path).or_default();

        times.insert(remote.to_owned(), at_unix_secs);
        persistence.set_nested_double_dictionary(Self::KEY, all);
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

        let times = persistence
            .nested_double_dictionary(Self::KEY)
            .and_then(|mut all| all.remove(&repository.display_path()));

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
