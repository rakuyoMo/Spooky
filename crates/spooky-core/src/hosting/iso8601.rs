//! 零依赖 ISO 8601 时间戳解析器与 serde 反序列化辅助模块。

/// 解析 ISO 8601 时间戳为 Unix 纪元秒数（`f64`）；格式或日期分量非法时返回 `None`。
///
/// 支持 `YYYY-MM-DD[T|t]HH:MM:SS`、可选小数秒（最多保留 9 位纳秒精度）及 `Z`/`z` 或 `[+-]HH[:MM]` / `[+-]HHMM` 时区偏移。
pub fn parse_iso8601_epoch_secs(input: &str) -> Option<f64> {
    let bytes = input.as_bytes();

    // 最短合法形式为 `YYYY-MM-DDTHH:MM:SSZ`（20 字节）。
    if bytes.len() < 20 {
        return None;
    }

    if bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't') {
        return None;
    }

    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }

    let year = parse_digits(&bytes[0..4])?;
    let month = parse_digits(&bytes[5..7])?;
    let day = parse_digits(&bytes[8..10])?;
    let hour = parse_digits(&bytes[11..13])?;
    let minute = parse_digits(&bytes[14..16])?;
    let second = parse_digits(&bytes[17..19])?;

    if !(1..=12).contains(&month) {
        return None;
    }

    let max_day = days_in_month(year, month);

    if !(1..=max_day).contains(&day) {
        return None;
    }

    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let mut pos = 19;
    let mut nanos: u64 = 0;

    if pos < bytes.len() && bytes[pos] == b'.' {
        pos += 1;

        let frac_start = pos;

        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }

        // 小数点后至少需要 1 位数字。
        if pos == frac_start {
            return None;
        }

        let frac_bytes = &bytes[frac_start..pos];
        let take = frac_bytes.len().min(9);

        for &b in &frac_bytes[..take] {
            nanos = nanos * 10 + u64::from(b - b'0');
        }

        for _ in take..9 {
            nanos *= 10;
        }
    }

    let tz_offset_secs = parse_timezone(&bytes[pos..])?;
    let days = days_from_civil(year, month, day);

    let whole_secs =
        days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second)
            - tz_offset_secs;

    Some((whole_secs as f64) + (nanos as f64) / 1_000_000_000.0)
}

/// 必填 ISO 8601 时间戳字段的 serde 反序列化模块。
pub mod serde_iso8601 {
    use serde::{Deserialize, Deserializer, de};

    use super::parse_iso8601_epoch_secs;

    /// 将 ISO 8601 字符串反序列化为 Unix 纪元秒数。
    pub fn deserialize<'de, D>(deserializer: D) -> Result<f64, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;

        parse_iso8601_epoch_secs(&raw)
            .ok_or_else(|| de::Error::custom(format!("invalid ISO 8601 timestamp: {raw}")))
    }
}

/// 可选 ISO 8601 时间戳字段的 serde 反序列化模块（支持缺失、`null` 与字符串）。
pub mod serde_opt_iso8601 {
    use serde::{Deserialize, Deserializer, de};

    use super::parse_iso8601_epoch_secs;

    /// 将可选 ISO 8601 字符串反序列化为可选 Unix 纪元秒数。
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Option::<String>::deserialize(deserializer)?;

        match raw {
            None => Ok(None),

            Some(text) => parse_iso8601_epoch_secs(&text)
                .map(Some)
                .ok_or_else(|| de::Error::custom(format!("invalid ISO 8601 timestamp: {text}"))),
        }
    }
}

/// 解析固定长度的全 ASCII 数字切片为 `i32`。
fn parse_digits(slice: &[u8]) -> Option<i32> {
    let mut value = 0_i32;

    for &b in slice {
        if !b.is_ascii_digit() {
            return None;
        }

        value = value * 10 + i32::from(b - b'0');
    }

    Some(value)
}

/// 返回格里高利历下指定年月的天数。
fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,

        2 => {
            let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if is_leap { 29 } else { 28 }
        }

        _ => 0,
    }
}

/// 解析结尾时区后缀（`Z`/`z` 或 `[+-]HH` / `[+-]HHMM` / `[+-]HH:MM`），返回相对 UTC 的偏移秒数。
fn parse_timezone(tail: &[u8]) -> Option<i64> {
    match tail {
        [b'Z'] | [b'z'] => Some(0),

        [sign @ (b'+' | b'-'), rest @ ..] => {
            let sign_factor: i64 = if *sign == b'+' { 1 } else { -1 };

            let (tz_hour, tz_minute) = match rest {
                [h1, h2] => (parse_digits(&[*h1, *h2])?, 0),

                [h1, h2, m1, m2] => (parse_digits(&[*h1, *h2])?, parse_digits(&[*m1, *m2])?),

                [h1, h2, b':', m1, m2] => (parse_digits(&[*h1, *h2])?, parse_digits(&[*m1, *m2])?),

                _ => return None,
            };

            if tz_hour > 23 || tz_minute > 59 {
                return None;
            }

            Some(sign_factor * (i64::from(tz_hour) * 3_600 + i64::from(tz_minute) * 60))
        }

        _ => None,
    }
}

/// 使用 Howard Hinnant 民用日历公式计算自 `1970-01-01` 起的天数偏移。
fn days_from_civil(year: i32, month: i32, day: i32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;

    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::{parse_iso8601_epoch_secs, serde_iso8601, serde_opt_iso8601};

    #[derive(Deserialize)]
    struct Sample {
        #[serde(with = "serde_iso8601")]
        created_at: f64,

        #[serde(default, with = "serde_opt_iso8601")]
        updated_at: Option<f64>,
    }

    #[test]
    fn parses_valid_timestamps_and_fractional_seconds() {
        assert_eq!(parse_iso8601_epoch_secs("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(
            parse_iso8601_epoch_secs("2026-10-01t00:00:00z"),
            Some(1_790_812_800.0)
        );

        let with_frac = parse_iso8601_epoch_secs("2026-11-01T12:00:03.250Z").expect("frac");
        let base = parse_iso8601_epoch_secs("2026-11-01T12:00:00Z").expect("base");
        assert!((with_frac - base - 3.25).abs() < 1e-9);

        // 超过 9 位小数截断到纳秒精度，不报错。
        let long_frac =
            parse_iso8601_epoch_secs("2026-11-01T12:00:00.5000000009Z").expect("long frac");
        assert!((long_frac - base - 0.5).abs() < 1e-9);
    }

    #[test]
    fn parses_timezone_offsets_and_leap_years() {
        let utc = parse_iso8601_epoch_secs("2026-10-01T08:00:00Z").expect("utc");
        assert_eq!(
            parse_iso8601_epoch_secs("2026-10-01T16:00:00+08:00"),
            Some(utc)
        );
        assert_eq!(
            parse_iso8601_epoch_secs("2026-10-01T03:00:00-0500"),
            Some(utc)
        );
        assert_eq!(
            parse_iso8601_epoch_secs("2026-10-01T10:00:00+02"),
            Some(utc)
        );

        // 闰年校验：2024 与 2000 有 2 月 29 日，2023 与 1900 没有。
        assert!(parse_iso8601_epoch_secs("2024-02-29T00:00:00Z").is_some());
        assert!(parse_iso8601_epoch_secs("2000-02-29T00:00:00Z").is_some());
        assert!(parse_iso8601_epoch_secs("2023-02-29T00:00:00Z").is_none());
        assert!(parse_iso8601_epoch_secs("1900-02-29T00:00:00Z").is_none());

        // 闰秒 60 允许。
        assert!(parse_iso8601_epoch_secs("2016-12-31T23:59:60Z").is_some());
    }

    #[test]
    fn rejects_malformed_timestamps() {
        for bad in [
            "",
            "2026-10-01",
            "2026-10-01T00:00:00",
            "2026-13-01T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-10-01T24:00:00Z",
            "2026-10-01T00:60:00Z",
            "2026-10-01T00:00:61Z",
            "2026-10-01T00:00:00.Z",
            "2026-10-01T00:00:00+24:00",
            "2026-10-01T00:00:00+00:60",
            "2026-10-01T00:00:00Zextra",
            "not-a-date",
        ] {
            assert_eq!(parse_iso8601_epoch_secs(bad), None, "case {bad}");
        }
    }

    #[test]
    fn serde_helpers_handle_required_null_and_missing_fields() {
        let missing: Sample =
            serde_json::from_str(r#"{"created_at":"1970-01-01T00:00:00Z"}"#).expect("missing");
        assert_eq!(missing.created_at, 0.0);
        assert_eq!(missing.updated_at, None);

        let null_opt: Sample =
            serde_json::from_str(r#"{"created_at":"1970-01-01T00:00:01Z","updated_at":null}"#)
                .expect("null");
        assert_eq!(null_opt.created_at, 1.0);
        assert_eq!(null_opt.updated_at, None);

        let both: Sample = serde_json::from_str(
            r#"{"created_at":"1970-01-01T00:00:01Z","updated_at":"1970-01-01T00:00:05Z"}"#,
        )
        .expect("both");
        assert_eq!(both.updated_at, Some(5.0));

        assert!(serde_json::from_str::<Sample>(r#"{"created_at":"bad"}"#).is_err());
        assert!(
            serde_json::from_str::<Sample>(
                r#"{"created_at":"1970-01-01T00:00:00Z","updated_at":"bad"}"#
            )
            .is_err()
        );
    }
}
