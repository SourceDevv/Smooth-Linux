//! Civil dates and how they are written. Ported in part from Smooth (crates/core/src/date.rs),
//! by fursonek, GPL-3.0: https://github.com/fursonek/smooth

pub const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
pub const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    pub y: i32,
    pub m: u8,
    pub d: u8,
}

impl Date {
    pub fn new(y: i32, m: u8, d: u8) -> Self {
        Self { y, m, d }
    }

    /// Days since 1970-01-01.
    pub fn days(&self) -> i64 {
        let y = i64::from(self.y) - i64::from(self.m <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = (i64::from(self.m) + 9) % 12;
        let doy = (153 * mp + 2) / 5 + i64::from(self.d) - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    }

    pub fn from_days(z: i64) -> Self {
        let z = z + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
        Self { y: (yoe + era * 400 + i64::from(m <= 2)) as i32, m, d }
    }

    pub fn add(&self, days: i64) -> Self {
        Self::from_days(self.days() + days)
    }

    /// 0 is Monday, 6 is Sunday.
    pub fn weekday(&self) -> usize {
        (self.days() + 3).rem_euclid(7) as usize
    }

    pub fn month_len(&self) -> u8 {
        match self.m {
            2 => 28 + u8::from((self.y % 4 == 0 && self.y % 100 != 0) || self.y % 400 == 0),
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        }
    }

    pub fn add_months(&self, n: i32) -> Self {
        let t = self.y * 12 + i32::from(self.m) - 1 + n;
        let mut r = Self { y: t.div_euclid(12), m: (t.rem_euclid(12) + 1) as u8, d: 1 };
        r.d = self.d.min(r.month_len());
        r
    }

    /// The first day of this date's week, for weeks that begin on weekday `first` (0 is Monday).
    pub fn week_start(&self, first: usize) -> Self {
        self.add(-(((self.weekday() + 7 - first) % 7) as i64))
    }

    /// `2026-12-28`
    pub fn key(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.y, self.m, self.d)
    }

    pub fn parse(s: &str) -> Option<Self> {
        let mut p = s.splitn(3, '-');
        let d = Self { y: p.next()?.parse().ok()?, m: p.next()?.parse().ok()?, d: p.next()?.parse().ok()? };
        ((1..=12).contains(&d.m) && d.d >= 1 && d.d <= d.month_len()).then_some(d)
    }

    pub fn weekday_name(&self) -> &'static str {
        WEEKDAYS[self.weekday()]
    }

    pub fn month_name(&self) -> &'static str {
        MONTHS[usize::from(self.m.clamp(1, 12)) - 1]
    }

    /// `Monday - December 28 - 2026`
    pub fn long(&self) -> String {
        format!("{} - {} {:02} - {}", self.weekday_name(), self.month_name(), self.d, self.y)
    }
}

/// `4:29 P.M.`, from minutes after midnight.
pub fn clock(minutes: u32) -> String {
    let (h, m) = (minutes / 60 % 24, minutes % 60);
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    format!("{h12}:{m:02} {}", if h < 12 { "A.M." } else { "P.M." })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_maths() {
        for z in (-200_000..200_000).step_by(7) {
            assert_eq!(Date::from_days(z).days(), z);
        }
        assert_eq!(Date::new(2026, 12, 28).weekday(), 0);
        assert_eq!([Date::new(2024, 2, 1), Date::new(2026, 2, 1), Date::new(2000, 2, 1), Date::new(2100, 2, 1)].map(|d| d.month_len()), [29, 28, 29, 28]);
        assert_eq!(Date::new(2026, 12, 31).add(1), Date::new(2027, 1, 1));
        assert_eq!(Date::new(2026, 1, 31).add_months(1), Date::new(2026, 2, 28));
        assert_eq!(Date::new(2026, 1, 15).add_months(-1), Date::new(2025, 12, 15));
        assert_eq!(Date::new(2026, 12, 31).week_start(0), Date::new(2026, 12, 28));
        assert_eq!(Date::new(2026, 12, 31).week_start(6), Date::new(2026, 12, 27), "weeks from Sunday");
        assert_eq!(Date::parse("2024-02-29"), Some(Date::new(2024, 2, 29)));
        assert_eq!(Date::parse("2026-02-29"), None);
        assert_eq!(Date::parse(&Date::new(2026, 3, 5).key()), Some(Date::new(2026, 3, 5)));
    }

    #[test]
    fn the_pill_writes_time_and_date_as_asked() {
        assert_eq!(clock(0), "12:00 A.M.");
        assert_eq!(clock(12 * 60), "12:00 P.M.");
        assert_eq!(clock(23 * 60 + 59), "11:59 P.M.");
        assert_eq!(clock(16 * 60 + 29), "4:29 P.M.");
        assert_eq!(Date::new(2026, 12, 28).long(), "Monday - December 28 - 2026");
        assert_eq!(Date::new(2026, 3, 5).long(), "Thursday - March 05 - 2026");
    }
}
