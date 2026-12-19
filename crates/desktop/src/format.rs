//! Human-friendly formatting helpers.

use chrono::{DateTime, Local, Utc};

pub fn bytes(n: i64) -> String {
    let n = n.max(0) as f64;
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = n;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 { format!("{} B", n as u64) } else { format!("{v:.1} {}", UNITS[i]) }
}

pub fn relative(t: DateTime<Utc>) -> String {
    let secs = (Utc::now() - t).num_seconds();
    let (future, secs) = if secs < 0 { (true, -secs) } else { (false, secs) };
    let s = if secs < 45 {
        return if future { "in a moment".into() } else { "just now".into() };
    } else if secs < 90 {
        "1 minute".to_string()
    } else if secs < 3600 {
        format!("{} minutes", secs / 60)
    } else if secs < 5400 {
        "1 hour".to_string()
    } else if secs < 86400 {
        format!("{} hours", secs / 3600)
    } else if secs < 172800 {
        "1 day".to_string()
    } else if secs < 86400 * 60 {
        format!("{} days", secs / 86400)
    } else if secs < 86400 * 365 * 2 {
        format!("{} months", secs / (86400 * 30))
    } else {
        format!("{} years", secs / (86400 * 365))
    };
    if future { format!("in {s}") } else { format!("{s} ago") }
}

pub fn date(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string()
}

pub fn os_label(os: &str) -> String {
    match os {
        "linux" => "Linux".into(),
        "windows" => "Windows".into(),
        "macOS" | "darwin" => "macOS".into(),
        "iOS" | "ios" => "iOS".into(),
        "android" => "Android".into(),
        "freebsd" => "FreeBSD".into(),
        "openbsd" => "OpenBSD".into(),
        "tvOS" => "tvOS".into(),
        "js" => "Browser".into(),
        "" => "Unknown OS".into(),
        other => other.to_string(),
    }
}

/// Freedesktop icon name for a device's OS.
pub fn os_icon(os: &str) -> &'static str {
    match os {
        "iOS" | "ios" | "android" => "smartphone",
        "tvOS" => "video-television",
        "windows" | "macOS" | "darwin" => "computer-laptop",
        _ => "computer",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1500), "1.5 KB");
        assert_eq!(bytes(2_500_000_000), "2.5 GB");
    }
}
