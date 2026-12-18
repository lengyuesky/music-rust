//! 统计统一按北京时间归日；纯整数公历换算，不依赖宿主/浏览器时区或原生时间库。

pub(crate) const DAY_MS: i64 = 86_400_000;
const ZONE_MS: i64 = 8 * 3_600_000;

pub(crate) fn day_at(at: i64) -> i64 {
    (at + ZONE_MS).div_euclid(DAY_MS)
}
pub(crate) fn day_start(day: i64) -> i64 {
    day * DAY_MS - ZONE_MS
}

pub(crate) fn civil(day: i64) -> (i64, i64, i64) {
    // 以 400 年周期分解公历，3 月作为年首避开闰日分支。
    let day = day + 719_468;
    let era = day.div_euclid(146_097);
    let doe = day - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let date = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, date)
}
pub(crate) fn from_civil(year: i64, month: i64, date: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + date - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
pub(crate) fn label(day: i64) -> String {
    let (year, month, date) = civil(day);
    format!("{year:04}-{month:02}-{date:02}")
}
pub(crate) fn parse(label: &str) -> Option<i64> {
    if label.len() != 10
        || !label.bytes().enumerate().all(|(index, byte)| {
            if index == 4 || index == 7 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        return None;
    }
    let year: i64 = label[..4].parse().ok()?;
    let month: i64 = label[5..7].parse().ok()?;
    let date: i64 = label[8..].parse().ok()?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&date) {
        return None;
    }
    let day = from_civil(year, month, date);
    (civil(day) == (year, month, date)).then_some(day)
}

pub(crate) fn split(start: i64, milliseconds: u64) -> Vec<(i64, u64)> {
    if milliseconds == 0 {
        return vec![(day_at(start), 0)];
    }
    let end = start + milliseconds as i64;
    let mut at = start;
    let mut days = Vec::new();
    while at < end {
        let day = day_at(at);
        let until = end.min(day_start(day + 1));
        days.push((day, (until - at) as u64));
        at = until;
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 日期往返与闰日校验() {
        for day in 0..36_600 {
            assert_eq!(parse(&label(day)), Some(day));
        }
        assert_eq!(parse("2024-02-29"), Some(from_civil(2024, 2, 29)));
        assert_eq!(parse("2025-02-29"), None);
        assert_eq!(parse("2024-2-29"), None);
        assert_eq!(parse("2024-+2-29"), None);
        assert_eq!(parse("2024-02-+1"), None);
        assert_eq!(day_at(0), 0);
        assert_eq!(day_start(0), -28_800_000);
    }
}
