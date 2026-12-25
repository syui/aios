#![allow(dead_code)] // aios、journalctl、dmesg で使うものがそれぞれちがう
// 人と AI が書く時刻 (aios log、journalctl、dmesg の --since と --until)

/// "90s"、"2 hours"、"1h 30min" を秒に
fn span(s: &str) -> Option<u64> {
    let mut rest = s.trim();
    let mut sum = 0u64;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let n = rest.find(|c: char| !c.is_ascii_digit())?;
        let num: u64 = rest[..n].parse().ok()?;
        rest = rest[n..].trim_start();
        let n = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
        let secs = match &rest[..n] {
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hour" | "hours" => 3600,
            "d" | "day" | "days" => 86400,
            "w" | "week" | "weeks" => 7 * 86400,
            _ => return None,
        };
        sum = sum.checked_add(num.checked_mul(secs)?)?;
        rest = rest[n..].trim_start();
    }
    Some(sum)
}

/// 時刻を、その土地の時刻で (strftime の書きかた)
pub fn show(t: u64, form: &str) -> String {
    let (t, mut tm) = (t as _, unsafe { std::mem::zeroed::<libc::tm>() });
    let form = std::ffi::CString::new(form).unwrap_or_default();
    let mut b = [0u8; 128];
    let n = unsafe {
        libc::localtime_r(&t, &mut tm);
        libc::strftime(b.as_mut_ptr().cast(), b.len(), form.as_ptr(), &tm)
    };
    String::from_utf8_lossy(&b[..n]).into_owned()
}

/// 書いた時刻を秒に。end なら、日だけのものはその日の終わり。時刻だけで、まだ来ていないなら、きのうの
pub fn when(w: &str, now: u64, boot: u64, end: bool) -> Option<u64> {
    let at = when_in(w, now, boot, end)?;
    Some(if w.contains(':') && !w.contains(['-', ' ', 'T']) && at > now { at.saturating_sub(86400) } else { at })
}

/// systemd (journalctl --since と --until) と同じ読みかたで
pub fn like_systemd(w: &str, now: u64, boot: u64) -> Option<u64> {
    when_in(w, now, boot, false)
}

fn when_in(w: &str, now: u64, boot: u64, end: bool) -> Option<u64> {
    let w = w.trim();
    match w {
        "boot" => return Some(boot),
        "now" => return Some(now),
        _ => {}
    }
    if let Some(n) = w.strip_prefix('@') {
        return n.parse().ok();
    }
    let ago = w.strip_prefix('-').unwrap_or(w);
    if let Some(n) = span(ago.strip_suffix("ago").unwrap_or(ago)) {
        return Some(now.saturating_sub(n));
    }
    // 2026-12-25T12:30:00Z と +09:00 (date -Is の出すもの)、" UTC"
    let (w, zone) = match w.strip_suffix('Z').or(w.strip_suffix(" UTC")) {
        Some(x) => (x, Some(0)),
        None => match w.rfind(['+', '-']).filter(|&i| i > 10 && w[..i].contains(':')) {
            Some(i) => {
                let z: String = w[i + 1..].chars().filter(|c| *c != ':').collect();
                let z = z.parse::<i64>().ok().filter(|_| z.len() == 4)?;
                let secs = (z / 100 * 60 + z % 100) * 60;
                (&w[..i], Some(if w[i..].starts_with('+') { secs } else { -secs }))
            }
            None => (w, None),
        },
    };
    let num = |x: &str| x.parse::<i32>().ok();
    // 秒がなければ、その分の頭 (end なら終わり)
    let clock = |x: &str| -> Option<(i32, i32, i32)> {
        let p: Vec<i32> = x.split(':').map(num).collect::<Option<_>>()?;
        let (h, m, s) = match p[..] {
            [h, m] => (h, m, if end { 59 } else { 0 }),
            [h, m, s] => (h, m, s),
            _ => return None,
        };
        ((0..24).contains(&h) && (0..60).contains(&m) && (0..61).contains(&s)).then_some((h, m, s))
    };
    let (here, mut tm) = (now as _, unsafe { std::mem::zeroed::<libc::tm>() });
    unsafe { libc::localtime_r(&here, &mut tm) };
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    let (day, hm) = match w.split_once(['T', ' ']) {
        Some((d, c)) => (Some(d), Some(clock(c)?)),
        None if w.contains(':') => (None, Some(clock(w)?)),
        None => (Some(w), None),
    };
    if day == Some("yesterday") {
        // (0 日めは mktime が前の月の終わりにする)
        tm.tm_mday -= 1;
    } else if let Some(d) = day.filter(|d| *d != "today") {
        let mut p = d.split('-');
        let (y, m, d) = (num(p.next()?)?, num(p.next()?)?, num(p.next()?)?);
        if p.next().is_some() || !(1970..10000).contains(&y) || !(1..13).contains(&m) || !(1..32).contains(&d) {
            return None;
        }
        (tm.tm_year, tm.tm_mon, tm.tm_mday) = (y - 1900, m - 1, d);
    }
    match hm {
        Some(c) => (tm.tm_hour, tm.tm_min, tm.tm_sec) = c,
        None if end => (tm.tm_hour, tm.tm_min, tm.tm_sec) = (23, 59, 59),
        None => (tm.tm_hour, tm.tm_min) = (0, 0),
    }
    let at = match zone {
        Some(z) => (unsafe { libc::timegm(&mut tm) }) as i64 - z,
        None => (unsafe { libc::mktime(&mut tm) }) as i64,
    };
    u64::try_from(at).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        unsafe { std::env::set_var("TZ", "UTC") };
        let now = 1_798_216_245; // 2026-12-25 16:30:45 UTC
        let w = |x: &str, end| when(x, now, 7, end).map(|t| show(t, "%Y-%m-%d %H:%M"));
        assert_eq!(when("boot", now, 7, false), Some(7));
        assert_eq!(when("90s", now, 7, false), Some(now - 90));
        assert_eq!(w("2h", false).as_deref(), Some("2026-12-25 14:30"));
        assert_eq!(w("12:05", false).as_deref(), Some("2026-12-25 12:05"));
        assert_eq!(when("2026-12-25 16:30:45", now, 7, false), Some(now));
        assert_eq!(when("16:30:44", now, 7, true), Some(now - 1));
        assert_eq!(when("16:29", now, 7, true), Some(now - 46));
        assert_eq!(w("17:00", false).as_deref(), Some("2026-12-24 17:00"));
        assert_eq!(w("2026-12-24", false).as_deref(), Some("2026-12-24 00:00"));
        assert_eq!(w("2026-12-24", true).as_deref(), Some("2026-12-24 23:59"));
        assert_eq!(w("2026-12-24 08:01", false).as_deref(), Some("2026-12-24 08:01"));
        for x in ["", "x", "12", "25:00", "2026-13-01", "2026-12", "12:00:00:00", "12:-1", "é", "3y", "ago", "1 hour ag", "2026-12-25T12:00:00+9"] {
            assert_eq!(when(x, now, 7, false), None, "{}", x);
        }
    }
    #[test]
    fn like_the_others() {
        unsafe { std::env::set_var("TZ", "UTC") };
        let now = 1_798_216_245; // 2026-12-25 16:30:45 UTC
        let w = |x: &str| like_systemd(x, now, 7).map(|t| show(t, "%Y-%m-%d %H:%M:%S")).unwrap_or_default();
        for x in ["1 hour ago", "-1h", "60 min ago", "30m 30min ago", "3600s", "2026-12-25 15:30:45", "2026-12-25T15:30:45Z", "2026-12-26T00:30:45+09:00", "2026-12-25T15:30:45+0000", "@1798212645"] {
            assert_eq!(w(x), "2026-12-25 15:30:45", "{}", x);
        }
        assert_eq!((w("now"), w("today"), w("yesterday")), ("2026-12-25 16:30:45".into(), "2026-12-25 00:00:00".into(), "2026-12-24 00:00:00".into()));
        // まだ来ていない時刻は、きょうの (aios log は、きのうの)
        assert_eq!(w("17:00"), "2026-12-25 17:00:00");
        // 日だけは、その日の頭
        assert_eq!(w("2026-12-24"), "2026-12-24 00:00:00");
    }
}
