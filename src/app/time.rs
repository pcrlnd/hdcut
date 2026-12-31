//! Time texts: `H:MM:SS.ss` as shown everywhere, and what can be typed into a time field.

use crate::index::Index;

/// `H:MM:SS.ss`, rounded to hundredths.
pub fn format(seconds: f64) -> String {
    let cs = (seconds.max(0.0) * 100.0).round() as u64;
    let (s, cs) = (cs / 100, cs % 100);
    format!("{}:{:02}:{:02}.{:02}", s / 3600, s / 60 % 60, s % 60, cs)
}

/// `H:MM:SS`, for ruler labels.
pub fn format_short(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// What the user typed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Seconds(f64),
    Frame(u32),
}

/// `H:MM:SS.ss`, `M:SS.ss`, plain seconds or `#frame`; a comma works as the decimal mark.
pub fn parse(text: &str) -> Option<Target> {
    let text = text.trim();
    if let Some(n) = text.strip_prefix('#') {
        return n.trim().parse().ok().map(Target::Frame);
    }
    let text = text.replace(',', ".");
    let fields: Vec<&str> = text.split(':').collect();
    if fields.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for (i, field) in fields.iter().enumerate() {
        let last = i + 1 == fields.len();
        let ok = !field.is_empty() && field.chars().all(|c| c.is_ascii_digit() || (last && c == '.'));
        let value: f64 = field.parse().ok().filter(|_| ok)?;
        // Only the leading field may be 60 or more.
        if i > 0 && value >= 60.0 {
            return None;
        }
        total = total * 60.0 + value;
    }
    total.is_finite().then_some(Target::Seconds(total))
}

/// Seconds of the boundary before frame `n`: the frame's time, or where the video ends.
pub fn of(index: &Index, n: u32) -> f64 {
    if n >= index.len() { index.end_time() } else { index.time(n) }
}

/// The boundary (0..=len) nearest to what was typed.
pub fn boundary(index: &Index, target: Target) -> u32 {
    match target {
        Target::Frame(n) => n.min(index.len()),
        Target::Seconds(t) => {
            let n = index.frame_at(t);
            if (of(index, n + 1) - t).abs() < (of(index, n) - t).abs() { n + 1 } else { n }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(format(0.0), "0:00:00.00");
        assert_eq!(format(315.2), "0:05:15.20");
        assert_eq!(format(3917.16), "1:05:17.16");
        assert_eq!(format(59.999), "0:01:00.00");
        assert_eq!(format(-1.0), "0:00:00.00");
        assert_eq!(format_short(3599.6), "1:00:00");
    }

    #[test]
    fn parses() {
        assert_eq!(parse("1:05:17.16"), Some(Target::Seconds(3917.16)));
        assert_eq!(parse(" 5:15,2 "), Some(Target::Seconds(315.2)));
        assert_eq!(parse("75"), Some(Target::Seconds(75.0)));
        assert_eq!(parse("#250"), Some(Target::Frame(250)));
        for bad in ["", "#", "a", "1:60", "1:2:3:4", "-3", "1.5:00", "inf", "1e3"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
