use lr_core::Timestamp;
pub(crate) use lr_core::{civil, rfc3339, Civil};

pub(crate) fn from_civil(c: &Civil) -> Option<Timestamp> {
    if !(1..=12).contains(&c.month)
        || !(1..=31).contains(&c.day)
        || c.hour > 23
        || c.minute > 59
        || c.second > 59
        || c.millis > 999
        || c.year < 1970
    {
        return None;
    }
    let y = if c.month <= 2 { c.year - 1 } else { c.year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(c.month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(c.day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs =
        days * 86_400 + i64::from(c.hour) * 3600 + i64::from(c.minute) * 60 + i64::from(c.second);
    let ms = u64::try_from(secs).ok()?.checked_mul(1000)? + u64::from(c.millis);
    let back = civil(Timestamp(ms));
    (back.day == c.day && back.month == c.month).then_some(Timestamp(ms))
}
