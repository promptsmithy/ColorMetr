//! Looks for a newer version when the user asks, and installs it only when they
//! press Update. Nothing here runs by itself.

use colormetr_core::log;
use eframe::egui;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The whole list, because GitHub's "latest" leaves out pre-releases. GitHub
/// answers this only 60 times an hour for one internet connection, which other
/// programs and devices share.
const LATEST: &str = "https://api.github.com/repos/promptsmithy/ColorMetr/releases?per_page=30";
/// The same list on the normal website, which has no such limit.
const FEED: &str = "https://github.com/promptsmithy/ColorMetr/releases.atom";
const DOWNLOADS: &str = "https://github.com/promptsmithy/ColorMetr/releases/download";
pub const PAGE: &str = "https://github.com/promptsmithy/ColorMetr/releases";
const MAX_SIZE: u64 = 200 << 20;

type Version = (u32, u32, u32);

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub notes: String,
    /// The website does not say it.
    pub size: Option<u64>,
    /// SHA-256 of the EXE, as hexadecimal digits.
    hash: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Checking,
    Current,
    Found(Release),
    /// Part that has arrived, from 0 to 1.
    Loading(Release, f32),
    /// Checked and ready to be put in place.
    Loaded(Release, Arc<Vec<u8>>),
    Failed(String),
}

/// One opening of the update window.
#[derive(Clone)]
pub struct Update {
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl Update {
    pub fn with(state: State) -> Self {
        Update {
            state: Arc::new(Mutex::new(state)),
            stop: Arc::default(),
        }
    }

    pub fn check(ctx: &egui::Context) -> Self {
        let u = Self::with(State::Checking);
        u.run(ctx, |_| {
            let found = latest()?;
            log!("update check: newest is {}", found.version);
            Ok(match newer(&found.version, env!("CARGO_PKG_VERSION")) {
                true => State::Found(found),
                false => State::Current,
            })
        });
        u
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    pub fn fail(&self, why: String) {
        log!("update failed: {why}");
        *self.state.lock().unwrap() = State::Failed(why);
    }

    pub fn download(&self, ctx: &egui::Context, release: Release) {
        *self.state.lock().unwrap() = State::Loading(release.clone(), 0.0);
        let c = ctx.clone();
        self.run(ctx, move |u| {
            let data = download(&release, |part| {
                *u.state.lock().unwrap() = State::Loading(release.clone(), part);
                c.request_repaint();
                !u.stop.load(Ordering::Relaxed)
            })?;
            log!("update {} downloaded and checked", release.version);
            Ok(State::Loaded(release, Arc::new(data)))
        });
    }

    /// Ends a download that is still going on.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn run(&self, ctx: &egui::Context, work: impl FnOnce(&Update) -> Result<State, String> + Send + 'static) {
        let (me, ctx) = (self.clone(), ctx.clone());
        std::thread::spawn(move || {
            match work(&me) {
                Ok(s) => *me.state.lock().unwrap() = s,
                Err(e) => me.fail(e),
            }
            ctx.request_repaint();
        });
    }
}

fn parse(version: &str) -> Option<Version> {
    let mut n = version.split('.').map(|x| x.parse().ok());
    let v = (n.next()??, n.next()??, n.next()??);
    n.next().is_none().then_some(v)
}

fn newer(found: &str, mine: &str) -> bool {
    matches!((parse(found), parse(mine)), (Some(f), Some(m)) if f > m)
}

fn file_name(version: &str) -> String {
    format!("ColorMetr-{version}-x64.exe")
}

fn agent(seconds: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(seconds)))
        .user_agent("ColorMetr-updater")
        .build()
        .into()
}

fn explain(e: ureq::Error) -> String {
    match e {
        // Also the answer while the project is still private.
        ureq::Error::StatusCode(404) => "No published version could be found.".into(),
        ureq::Error::StatusCode(403 | 429) => {
            "GitHub got too many requests from this internet connection. Try again in an hour.".into()
        }
        ureq::Error::StatusCode(c) => format!("GitHub answered with error {c}. Try again later."),
        _ => "Could not reach GitHub. Check the internet connection and try again.".into(),
    }
}

fn latest() -> Result<Release, String> {
    listed().or_else(|e| {
        log!("asking the website instead: {e}");
        on_website()
    })
}

fn text(url: &str, kind: &str) -> Result<String, String> {
    let answer = agent(20).get(url).header("Accept", kind).call();
    answer.and_then(|mut r| r.body_mut().read_to_string()).map_err(explain)
}

fn on_website() -> Result<Release, String> {
    let none = || "No published version could be found.".to_string();
    let (version, notes) = newest_in_feed(&text(FEED, "*/*")?).ok_or_else(none)?;
    let sums = text(&format!("{DOWNLOADS}/v{version}/SHA256SUMS.txt"), "*/*")?;
    Ok(Release {
        hash: hash_of(&sums, &file_name(&version)).ok_or_else(none)?,
        size: None,
        version,
        notes,
    })
}

/// Version and notes of the newest release in GitHub's Atom feed.
fn newest_in_feed(feed: &str) -> Option<(String, String)> {
    let between = |s: &str, a: &str, b: &str| Some(s.split_once(a)?.1.split_once(b)?.0.to_string());
    let entries = feed.split("<entry>").skip(1).filter_map(|e| {
        let version = between(e, "/releases/tag/v", "\"")?;
        let number = parse(&version)?;
        let notes = between(e, "<content type=\"html\">", "</content>").unwrap_or_default();
        Some((number, version, notes))
    });
    let (_, version, notes) = entries.max_by_key(|e| e.0)?;
    Some((version, plain(&from_html(&notes))))
}

/// Turns the feed's HTML back into what the notes were written as.
fn from_html(html: &str) -> String {
    let unescape = |s: String| {
        [
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&#39;", "'"),
            ("&amp;", "&"),
        ]
        .iter()
        .fold(s, |s, (from, to)| s.replace(from, to))
    };
    let html = unescape(html.into())
        .replace("<strong>", "**")
        .replace("<ul>\n", "")
        .replace("<li>", "- ")
        .replace("</p>", "\n");
    let mut out = String::new();
    for (i, part) in html.split('<').enumerate() {
        // Everything but the first part begins inside a tag.
        out += if i == 0 {
            part
        } else {
            part.split_once('>').map_or("", |p| p.1)
        };
    }
    unescape(out)
}

/// The SHA-256 of a file in a list like that of `sha256sum`.
fn hash_of(sums: &str, name: &str) -> Option<String> {
    let line = sums.lines().find(|l| l.split_whitespace().nth(1) == Some(name))?;
    let hash = line.split_whitespace().next()?.to_lowercase();
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

fn listed() -> Result<Release, String> {
    let text = text(LATEST, "application/vnd.github+json")?;
    let all: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap_or_default();
    newest(&all).ok_or_else(|| "No published version could be found.".into())
}

/// The highest version that has everything an update needs.
fn newest(all: &[serde_json::Value]) -> Option<Release> {
    all.iter()
        .filter(|r| r["draft"] != true)
        .filter_map(read)
        .max_by_key(|r| parse(&r.version))
}

fn read(all: &serde_json::Value) -> Option<Release> {
    let version = all["tag_name"].as_str()?.strip_prefix('v')?.to_string();
    // It becomes part of an address and a file name.
    parse(&version)?;
    let name = file_name(&version);
    let file = all["assets"].as_array()?.iter().find(|a| a["name"] == name.as_str())?;
    let hash = file["digest"].as_str()?.strip_prefix("sha256:")?.to_lowercase();
    Some(Release {
        notes: plain(all["body"].as_str().unwrap_or_default()),
        size: Some(file["size"].as_u64().filter(|s| *s <= MAX_SIZE)?),
        version,
        hash,
    })
}

/// Release notes without their formatting characters. How to install is left
/// out, because that is what the button does.
fn plain(notes: &str) -> String {
    let text = notes.split("**Install").next().unwrap_or_default();
    let lines: Vec<_> = text
        .lines()
        .map(|l| {
            let l = l.replace(['*', '`'], "");
            match l.strip_prefix("- ") {
                Some(rest) => format!("\u{2022} {rest}"),
                None => l.trim_start_matches('#').trim().to_string(),
            }
        })
        .collect();
    lines.join("\n").trim().to_string()
}

/// `progress` gets the part that has arrived and returns false to stop.
fn download(r: &Release, mut progress: impl FnMut(f32) -> bool) -> Result<Vec<u8>, String> {
    let url = format!("{DOWNLOADS}/v{0}/{1}", r.version, file_name(&r.version));
    let answer = agent(900).get(url).call().map_err(explain)?;
    let size = r.size.or(answer.body().content_length()).unwrap_or(0);
    let mut from = answer.into_body().into_with_config().limit(MAX_SIZE).reader();
    let mut data = Vec::with_capacity(size.min(MAX_SIZE) as usize);
    let mut block = vec![0; 64 << 10];
    loop {
        let n = from
            .read(&mut block)
            .map_err(|_| "The download was interrupted. Try again.")?;
        if n == 0 {
            break;
        }
        data.extend(&block[..n]);
        if !progress((data.len() as f32 / size.max(1) as f32).min(1.0)) {
            return Err("The download was cancelled.".into());
        }
    }
    verify(&data, r)?;
    Ok(data)
}

fn verify(data: &[u8], r: &Release) -> Result<(), String> {
    let hash: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
    if r.size.is_some_and(|s| s != data.len() as u64) || hash != r.hash {
        return Err("The download does not match the published file, so it was not installed. Try again.".into());
    }
    Ok(())
}

/// Puts the new version in place of this one and starts it. The caller then
/// has to close this one.
pub fn install(release: &Release, data: &[u8]) -> Result<(), String> {
    if !cfg!(windows) {
        return Err("Updates can only be installed on Windows.".into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let (new, old) = swap(&exe, &release.version, data)?;
    log!("update {} is in place, starting it", release.version);
    if let Err(e) = std::process::Command::new(&new).arg("--updated").arg(&old).spawn() {
        let _ = std::fs::remove_file(&new);
        let _ = std::fs::rename(&old, &exe);
        return Err(format!(
            "Windows could not start the new version, so this one was kept: {e}"
        ));
    }
    Ok(())
}

fn add(path: &Path, end: &str) -> PathBuf {
    let mut s = OsString::from(path);
    s.push(end);
    s.into()
}

/// Returns where the new version is, and where this one went. Windows lets a
/// running program be renamed, but not overwritten.
fn swap(exe: &Path, version: &str, data: &[u8]) -> Result<(PathBuf, PathBuf), String> {
    let failed = |e: std::io::Error| {
        format!("ColorMetr could not replace its file in this folder ({e}). Download the new version yourself instead.")
    };
    // Follow the version in the file's name, unless it was renamed.
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    let mut new = exe.to_path_buf();
    if *name == *file_name(env!("CARGO_PKG_VERSION")) {
        let named = exe.with_file_name(file_name(version));
        if !named.exists() {
            new = named;
        }
    }
    let (part, old) = (add(&new, ".new"), add(exe, ".old"));
    std::fs::write(&part, data).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        failed(e)
    })?;
    let result = std::fs::rename(exe, &old).and_then(|_| {
        std::fs::rename(&part, &new).inspect_err(|_| {
            let _ = std::fs::rename(&old, exe);
        })
    });
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(failed(e));
    }
    Ok((new, old))
}

/// First start after an update: removes the previous version once it closed.
pub fn finish(old: PathBuf) {
    log!("updated to {}", env!("CARGO_PKG_VERSION"));
    let ours = std::env::current_exe().is_ok_and(|e| e.parent() == old.parent());
    // Only ever the file that `swap` left behind.
    if !ours || !old.to_string_lossy().ends_with(".exe.old") {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..60 {
            if std::fs::remove_file(&old).is_ok() {
                return log!("previous version removed");
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        log!("the previous version could not be removed");
    });
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample() -> Release {
        read(&answer("v9.0.1")).unwrap()
    }

    fn answer(tag: &str) -> serde_json::Value {
        let name = file_name(tag.trim_start_matches('v'));
        serde_json::json!({
            "tag_name": tag,
            "body": "Fixes the *thing*.\n\n- **One:** first\n- Two\n\n**Install**\n- run it",
            "assets": [
                {"name": "other.ipa", "size": 1, "digest": "sha256:00"},
                // SHA-256 of "abc"
                {"name": name, "size": 3, "digest":
                 "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"},
            ],
        })
    }

    #[test]
    fn only_newer_versions_count() {
        assert!(newer("0.4.10", "0.4.9"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(!newer("0.4.9", "0.4.9"));
        assert!(!newer("0.4.8", "0.4.10"));
        assert!(!newer("9.9", "0.4.9"));
        assert!(!newer("9.9.9-beta", "0.4.9"));
    }

    #[test]
    fn answers_are_read_and_checked() {
        let r = sample();
        assert_eq!((r.version.as_str(), r.size), ("9.0.1", Some(3)));
        assert_eq!(r.notes, "Fixes the thing.\n\n\u{2022} One: first\n\u{2022} Two");
        assert!(verify(b"abc", &r).is_ok());
        assert!(verify(b"abd", &r).is_err());
        assert!(verify(b"abcd", &r).is_err());
        assert!(read(&answer("v../../x")).is_none());
        assert!(read(&serde_json::json!({"message": "Not Found"})).is_none());
    }

    #[test]
    fn the_highest_version_is_offered_even_as_a_pre_release() {
        let mut all = ["v0.4.9", "v0.4.10", "v0.5.0", "v0.4.2"].map(answer);
        all[1]["prerelease"] = true.into();
        all[2]["draft"] = true.into();
        assert_eq!(newest(&all).unwrap().version, "0.4.10");
        assert!(newest(&[]).is_none());
    }

    #[test]
    fn the_website_says_the_same() {
        let entry = |v: &str| {
            format!(
                "<entry><link href=\"https://github.com/a/b/releases/tag/v{v}\"/><content type=\"html\">\
                 &lt;p&gt;Fixes the &lt;em&gt;thing&lt;/em&gt;.&lt;/p&gt;\n&lt;ul&gt;\n\
                 &lt;li&gt;&lt;strong&gt;One:&lt;/strong&gt; first &amp;amp; best&lt;/li&gt;\n&lt;/ul&gt;\n\
                 &lt;p&gt;&lt;strong&gt;Install&lt;/strong&gt;&lt;/p&gt; run it</content></entry>"
            )
        };
        let feed = format!("<feed>{}{}{}</feed>", entry("0.4.9"), entry("0.4.10"), entry("../../x"));
        let (version, notes) = newest_in_feed(&feed).unwrap();
        assert_eq!(version, "0.4.10");
        assert_eq!(notes, "Fixes the thing.\n\n\u{2022} One: first & best");
        assert!(newest_in_feed("<html>Not found</html>").is_none());
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!("{}  other.ipa\n{good}  ColorMetr-0.4.10-x64.exe\n", "0".repeat(64));
        let hash = hash_of(&sums, &file_name("0.4.10")).unwrap();
        let r = Release {
            hash,
            size: None,
            version,
            notes,
        };
        assert!(verify(b"abc", &r).is_ok() && verify(b"abd", &r).is_err());
        assert!(hash_of("nonsense  ColorMetr-0.4.10-x64.exe", &file_name("0.4.10")).is_none());
        assert!(hash_of(&sums, &file_name("0.4.11")).is_none());
    }

    /// Uses the real internet, but not what GitHub counts.
    #[test]
    #[ignore]
    fn the_website_offers_a_version_that_can_be_downloaded() {
        let r = on_website().unwrap();
        println!("{}:\n{}", r.version, r.notes);
        let mut last = 0.0;
        let data = download(&r, |part| {
            last = part;
            true
        });
        assert!(data.unwrap().starts_with(b"MZ"));
        assert_eq!(last, 1.0);
    }

    /// Uses the real internet: `cargo test -p colormetr-desktop -- --ignored`
    #[test]
    #[ignore]
    fn the_published_version_can_be_downloaded() {
        let r = latest().unwrap();
        println!("{} with {:?} bytes:\n{}", r.version, r.size, r.notes);
        let mut last = 0.0;
        assert!(
            download(&r, |part| {
                last = part;
                true
            })
            .unwrap()
            .starts_with(b"MZ")
        );
        assert_eq!(last, 1.0);
    }

    #[test]
    fn a_failed_swap_keeps_the_old_file() {
        let dir = std::env::temp_dir().join(format!("colormetr-none-{}", std::process::id()));
        assert!(swap(&dir.join("ColorMetr.exe"), "9.0.1", b"new").is_err());
        std::fs::create_dir_all(&dir).unwrap();
        // The file to replace is missing, so nothing may be left behind.
        assert!(swap(&dir.join("ColorMetr.exe"), "9.0.1", b"new").is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// On Windows the file being replaced is a program that is still running.
    #[test]
    fn a_running_program_is_replaced() {
        let dir = std::env::temp_dir().join(format!("colormetr-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [file_name(env!("CARGO_PKG_VERSION")), "My ColorMetr.exe".into()] {
            let exe = dir.join(&name);
            let mut running = None;
            if cfg!(windows) {
                std::fs::copy("C:\\Windows\\System32\\PING.EXE", &exe).unwrap();
                let mut c = std::process::Command::new(&exe);
                running = Some(c.args(["-n", "60", "127.0.0.1"]).spawn().unwrap());
            } else {
                std::fs::write(&exe, "old").unwrap();
            }
            let (new, old) = swap(&exe, "9.0.1", b"new").unwrap();
            assert_eq!(std::fs::read(&new).unwrap(), b"new");
            assert!(old.exists() && old.to_string_lossy().ends_with(".exe.old"));
            let expected = if name.starts_with("My") {
                name
            } else {
                file_name("9.0.1")
            };
            assert_eq!(new, dir.join(expected));
            if let Some(mut r) = running {
                assert!(r.try_wait().unwrap().is_none(), "it should still be running");
                r.kill().unwrap();
                r.wait().unwrap();
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
