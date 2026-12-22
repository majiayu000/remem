pub(super) fn local_day_start<Tz: chrono::TimeZone>(now: chrono::DateTime<Tz>) -> i64 {
    use chrono::{Duration, NaiveTime, Timelike};

    let zone = now.timezone();
    let midnight = now.date_naive().and_time(NaiveTime::MIN);
    let resolve = |secs| {
        zone.from_local_datetime(&(midnight + Duration::seconds(secs)))
            .earliest()
    };
    if let Some(start) = resolve(0) {
        return start.timestamp();
    }

    // When a clock change skips midnight, find the first valid second that day.
    let mut lo = 0;
    let mut hi = i64::from(now.time().num_seconds_from_midnight());
    let mut start = now.timestamp();
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if let Some(at) = resolve(mid) {
            hi = mid;
            start = at.timestamp();
        } else {
            lo = mid;
        }
    }
    start
}
