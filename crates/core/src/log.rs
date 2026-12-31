//! A small text log meant to be shared when asking for help.
//!
//! Never log pairing codes, full network addresses, file paths or user names.

use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Old entries beyond this size are dropped at start-up.
const KEEP: usize = 200 * 1024;
/// The same while running, because the helper on the PC runs for weeks.
const LIMIT: u64 = 5 * KEEP as u64;

static FILE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Drops all but the newest entries.
fn trim(path: &Path) {
    let old = std::fs::read(path).unwrap_or_default();
    if old.len() > KEEP {
        let tail = &old[old.len() - KEEP..];
        let from = tail.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
        let _ = std::fs::write(path, &tail[from..]);
    }
}

/// Starts logging to `path`, keeping recent history, and records crashes.
pub fn init(path: PathBuf, header: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    trim(&path);
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
    line(&format!("---- {header} ----"));
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let place = info.location().map(|l| {
            let file = l.file().rsplit(['/', '\\']).next().unwrap_or("?");
            format!("{file}:{}", l.line())
        });
        let text = info.payload_as_str().unwrap_or("unknown");
        line(&format!("CRASH at {}: {text}", place.unwrap_or_default()));
        previous(info);
    }));
}

pub fn line(text: &str) {
    let guard = FILE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = &*guard else { return };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    // Text can come from the other device: keep every entry on one line.
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(600)
        .collect();
    let entry = format!("{} {text}\n", stamp(now.as_secs(), now.subsec_millis()));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(entry.as_bytes());
        let size = f.metadata().map_or(0, |m| m.len());
        drop(f);
        if size > LIMIT {
            trim(path);
        }
    }
}

pub fn file() -> Option<PathBuf> {
    FILE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn text() -> String {
    file().map(|p| read(&p)).unwrap_or_default()
}

/// Where the PC keeps the phone's last log.
fn phone_file() -> Option<PathBuf> {
    Some(file()?.with_file_name("ColorMetr-log-iPhone.txt"))
}

pub fn keep_phone(text: &str) {
    if let Some(p) = phone_file()
        && let Err(e) = std::fs::write(p, text)
    {
        line(&format!("the phone's log was not saved: {e}"));
    }
}

/// This PC's log, and the last one from the phone if there is one.
pub fn both() -> Vec<(&'static str, String)> {
    let phone = phone_file().map(|p| read(&p)).filter(|t| !t.is_empty());
    std::iter::once(("Windows", text()))
        .chain(phone.map(|t| ("iPhone", t)))
        .collect()
}

fn read(p: &Path) -> String {
    String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned()
}

/// First half of an address: enough to spot "different network", no more.
pub fn mask(ip: &IpAddr) -> String {
    match ip {
        IpAddr::V4(a) => format!("{}.{}.x.x", a.octets()[0], a.octets()[1]),
        IpAddr::V6(_) => "IPv6".into(),
    }
}

/// UTC time, so logs from both devices line up.
fn stamp(secs: u64, millis: u32) -> String {
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = secs / 86400 + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + (month <= 2) as u64;
    let s = secs % 86400;
    format!(
        "{year}-{month:02}-{day:02} {:02}:{:02}:{:02}.{millis:03}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::line(&format!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_right() {
        assert_eq!(stamp(0, 0), "1970-01-01 00:00:00.000Z");
        assert_eq!(stamp(1_709_210_096, 7), "2024-02-29 12:34:56.007Z");
    }

    #[test]
    fn addresses_are_masked() {
        assert_eq!(mask(&"192.168.7.45".parse().unwrap()), "192.168.x.x");
    }

    #[test]
    fn old_entries_are_trimmed_and_entries_stay_on_one_line() {
        let path = std::env::temp_dir().join(format!("colormetr-log-{}.txt", std::process::id()));
        std::fs::write(&path, "old line\n".repeat(40_000)).unwrap();
        init(path.clone(), "test");
        crate::log!("one\ntwo");
        let t = text();
        assert_eq!(both().len(), 1);
        keep_phone("from the phone");
        assert_eq!(both()[1], ("iPhone", "from the phone".into()));
        std::fs::remove_file(phone_file().unwrap()).unwrap();
        // It does not grow for ever while the program runs.
        std::fs::write(&path, "old line\n".repeat(LIMIT as usize / 9 + 1)).unwrap();
        crate::log!("three");
        assert!(text().len() < KEEP + 200 && text().ends_with("three\n"));
        std::fs::remove_file(path).unwrap();
        assert!(t.len() < KEEP + 200 && t.starts_with("old line\n") && t.ends_with("one two\n"));
    }
}
