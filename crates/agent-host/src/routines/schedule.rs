//! When a routine starts: once, at an interval or at a time of some days. The days and the times are those of this computer.

use std::{
    fmt::{self, Display, Formatter},
    str::FromStr,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use jiff::{
    Timestamp, ToSpan, ZonedDateTime,
    civil::{Date, Time},
};
use serde::{Deserialize, Serialize};

const DAYS_OF_WEEK: i8 = 7;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum When {
    Once {
        date: Date,
        time: Clock,
    },
    Every {
        count: u32,
        unit: Unit,
    },
    /// 0 is Sunday.
    Days {
        days: Vec<i8>,
        time: Clock,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    Minutes,
    Hours,
}

/// Hours and minutes, such as `08:30`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Clock(Time);

impl When {
    pub fn check(&self, now: &ZonedDateTime) -> Result<()> {
        match self {
            Self::Once { .. } if self.next(now, None)?.is_none() => bail!("This time is over. Choose a later one"),
            Self::Every { count: 0, .. } => bail!("The interval must be at least one minute"),
            Self::Days { days, .. } if days.is_empty() => bail!("Choose at least one day"),
            Self::Days { days, .. } if days.iter().any(|day| !(0..DAYS_OF_WEEK).contains(day)) => {
                bail!("A day is a number from 0, Sunday, to 6, Saturday")
            }
            _ => Ok(()),
        }
    }

    /// The first start after `now`, or nothing if there is none. `last` is the start before. An interval that passed
    /// meanwhile, such as in the sleep of the computer, begins again now.
    pub fn next(&self, now: &ZonedDateTime, last: Option<Timestamp>) -> Result<Option<Timestamp>> {
        match self {
            Self::Once { date, time } => {
                let at = date.to_datetime(time.0).to_zoned_datetime(now.time_zone().clone())?.timestamp();
                Ok((at > now.timestamp()).then_some(at))
            }
            Self::Every { count, unit } => {
                let step = unit.length().checked_mul(*count).context("The interval is too long")?;
                let now = now.timestamp();
                let from_last = last.map(|last| last.checked_add(step)).transpose()?.filter(|at| *at > now);
                Ok(Some(from_last.map_or_else(|| now.checked_add(step), Ok)?))
            }
            Self::Days { days, time } => {
                // Today can be over already, so the same day of the next week counts too.
                for ahead in 0..=DAYS_OF_WEEK {
                    let date = now.date().checked_add(i32::from(ahead).days())?;
                    let at = date.to_datetime(time.0).to_zoned_datetime(now.time_zone().clone())?.timestamp();
                    if days.contains(&date.weekday().to_sunday_zero_offset()) && at > now.timestamp() {
                        return Ok(Some(at));
                    }
                }
                Ok(None)
            }
        }
    }
}

impl Unit {
    fn length(self) -> Duration {
        Duration::from_secs(match self {
            Self::Minutes => 60,
            Self::Hours => 60 * 60,
        })
    }
}

impl FromStr for Clock {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let time = Time::strptime("%H:%M", text).with_context(|| format!("{text} is no time such as 08:30"))?;
        Ok(Self(time))
    }
}

impl TryFrom<String> for Clock {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse().map_err(|error| format!("{error:#}"))
    }
}

impl From<Clock> for String {
    fn from(clock: Clock) -> Self {
        clock.to_string()
    }
}

impl Display for Clock {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        write!(formatter, "{}", self.0.strftime("%H:%M"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A Wednesday.
    const NOON: &str = "2026-12-30T12:00:00+01:00[Europe/Berlin]";

    fn next(when: serde_json::Value, now: &str, last: Option<&str>) -> Option<String> {
        let when: When = serde_json::from_value(when).unwrap();
        let now: ZonedDateTime = now.parse().unwrap();
        let next = when.next(&now, last.map(|last| last.parse().unwrap())).unwrap();
        next.map(|at| at.to_zoned_datetime(now.time_zone().clone()).strftime("%a %F %H:%M").to_string())
    }

    #[test]
    fn a_calendar_time_comes_on_its_next_day() {
        let weekdays = |time| json!({ "kind": "days", "days": [1, 2, 3, 4, 5], "time": time });
        assert_eq!(next(weekdays("18:00"), NOON, None).unwrap(), "Wed 2026-12-30 18:00");
        assert_eq!(next(weekdays("08:00"), NOON, None).unwrap(), "Thu 2026-12-31 08:00");
        let friday = "2027-01-01T08:00:00+01:00[Europe/Berlin]";
        assert_eq!(next(weekdays("08:00"), friday, None).unwrap(), "Mon 2027-01-04 08:00");
        let only = json!({ "kind": "days", "days": [3], "time": "12:00" });
        assert_eq!(next(only, NOON, None).unwrap(), "Wed 2027-01-06 12:00");
    }

    #[test]
    fn a_calendar_time_keeps_its_hour_when_the_clocks_change() {
        let daily = json!({ "kind": "days", "days": [0, 1, 2, 3, 4, 5, 6], "time": "08:00" });
        let before = "2026-03-28T09:00:00+01:00[Europe/Berlin]";
        assert_eq!(next(daily, before, None).unwrap(), "Sun 2026-03-29 08:00");
    }

    #[test]
    fn an_interval_goes_on_from_the_last_start_and_never_catches_up() {
        let hours = json!({ "kind": "every", "count": 2, "unit": "hours" });
        assert_eq!(next(hours.clone(), NOON, None).unwrap(), "Wed 2026-12-30 14:00");
        assert_eq!(next(hours.clone(), NOON, Some("2026-12-30T11:30:00+01:00")).unwrap(), "Wed 2026-12-30 13:30");
        assert_eq!(next(hours, NOON, Some("2026-12-29T11:30:00+01:00")).unwrap(), "Wed 2026-12-30 14:00");
    }

    #[test]
    fn a_single_time_comes_only_once() {
        let once = |date| json!({ "kind": "once", "date": date, "time": "09:00" });
        assert_eq!(next(once("2027-01-05"), NOON, None).unwrap(), "Tue 2027-01-05 09:00");
        assert_eq!(next(once("2026-12-30"), NOON, None), None);
    }

    #[test]
    fn a_schedule_without_a_start_is_refused() {
        let now: ZonedDateTime = NOON.parse().unwrap();
        for wrong in [
            json!({ "kind": "once", "date": "2026-12-30", "time": "09:00" }),
            json!({ "kind": "every", "count": 0, "unit": "hours" }),
            json!({ "kind": "days", "days": [], "time": "09:00" }),
            json!({ "kind": "days", "days": [7], "time": "09:00" }),
        ] {
            let when: When = serde_json::from_value(wrong.clone()).unwrap();
            assert!(when.check(&now).is_err(), "{wrong}");
        }
        assert!(serde_json::from_value::<When>(json!({ "kind": "days", "days": [1], "time": "25:00" })).is_err());
    }
}
