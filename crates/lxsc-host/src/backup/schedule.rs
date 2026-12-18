//! 固定北京时间的自动备份时刻计算，不依赖宿主本地时区。

use crate::stats::date::{DAY_MS, day_at, day_start};

pub(super) fn minutes(value: &str) -> Option<u32> {
    if !value.is_ascii() || value.len() != 5 || value.as_bytes()[2] != b':' {
        return None;
    }
    let hour = value[..2].parse::<u32>().ok()?;
    let minute = value[3..].parse::<u32>().ok()?;
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

pub(super) fn scheduled_at(day: i64, time: &str) -> Option<i64> {
    let minutes = i64::from(minutes(time)?);
    Some(day_start(day) + minutes * 60_000)
}

pub(super) fn next_at(now: i64, time: &str) -> Option<i64> {
    let today = day_at(now);
    let today_at = scheduled_at(today, time)?;
    Some(if today_at > now {
        today_at
    } else {
        scheduled_at(today + 1, time)?
    })
}

pub(super) fn latest_due_at(now: i64, time: &str) -> Option<i64> {
    let today = day_at(now);
    let today_at = scheduled_at(today, time)?;
    Some(if today_at <= now {
        today_at
    } else {
        scheduled_at(today - 1, time)?
    })
}

pub(super) fn wait_millis(now: i64, target: i64) -> u64 {
    target.saturating_sub(now).clamp(0, DAY_MS) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 校验北京时间并跨日计算下一次执行() {
        assert_eq!(minutes("04:00"), Some(240));
        for invalid in ["4:00", "24:00", "23:60", "aa:00", "04-00"] {
            assert_eq!(minutes(invalid), None, "{invalid}");
        }

        // 2026-12-15 03:59:59 北京时间。
        let day = crate::stats::date::from_civil(2026, 12, 15);
        let before = day_start(day) + 3 * 3_600_000 + 59 * 60_000 + 59_000;
        assert_eq!(
            next_at(before, "04:00"),
            Some(day_start(day) + 4 * 3_600_000)
        );
        assert_eq!(
            latest_due_at(before, "04:00"),
            Some(day_start(day - 1) + 4 * 3_600_000)
        );

        let after = day_start(day) + 4 * 3_600_000 + 1;
        assert_eq!(
            latest_due_at(after, "04:00"),
            Some(day_start(day) + 4 * 3_600_000)
        );
        assert_eq!(
            next_at(after, "04:00"),
            Some(day_start(day + 1) + 4 * 3_600_000)
        );
    }
}
