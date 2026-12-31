//! Saved corrections, one per monitor, in the user's app-data folder.

use crate::screen::Monitor;
use colormetr_core::calib::{Colours, Curve, Options, Quality, Ramp, WhiteTarget, near_srgb};
use colormetr_core::log;
use colormetr_core::math::Mat3;
use colormetr_core::profile::Profile;
use colormetr_core::relay::LogCode;
use colormetr_core::session::Outcome;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub fn folder() -> Option<PathBuf> {
    let base = std::env::var_os(if cfg!(windows) { "APPDATA" } else { "TMPDIR" })?;
    Some(PathBuf::from(base).join("ColorMetr"))
}

/// This PC's log code, created the first time it is needed.
pub fn log_code() -> Result<LogCode, String> {
    let path = folder().ok_or("No folder to save in.")?.join("log-code.txt");
    if let Some(code) = LogCode::load(&path) {
        return Ok(code);
    }
    let code = LogCode::generate()?;
    code.save(&path)
        .map_err(|e| format!("Could not save the log code: {e}"))?;
    Ok(code)
}

/// The calibration of one display.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub ramp: Ramp,
    /// What the display used before it was ever calibrated.
    pub base: Ramp,
    /// Colour profile, belongs to `ramp`. Missing before 0.4.3.
    #[serde(default, alias = "mix", deserialize_with = "profile")]
    pub profile: Option<Profile>,
    /// Whether the user wants the correction on.
    pub on: bool,
    /// Software dimming from matching the brightness of displays; 1 = none.
    #[serde(default = "undimmed")]
    pub dim: f64,
    /// Monitor setting before ColorMetr changed it.
    #[serde(default)]
    pub old_brightness: Option<u32>,
    #[serde(default)]
    pub result: Option<Measured>,
    /// The other calibrations that can be used instead, in no special order.
    #[serde(default)]
    pub history: Vec<Kept>,
}

/// How many calibrations are kept for each monitor, with the one in use.
pub const KEEP: usize = 5;

/// A calibration that can be switched to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub ramp: Ramp,
    pub profile: Option<Profile>,
    /// Unknown for those replaced before 0.4.17.
    pub result: Option<Measured>,
}

impl From<(Ramp, Option<Profile>)> for Kept {
    fn from((ramp, profile): (Ramp, Option<Profile>)) -> Self {
        Kept {
            ramp,
            profile,
            result: None,
        }
    }
}

impl Kept {
    fn time(&self) -> u64 {
        self.result.as_ref().map_or(0, |r| r.time)
    }

    fn same(&self, other: &Kept) -> bool {
        self.ramp == other.ramp && self.profile == other.profile
    }

    /// What it was made for, as in the settings.
    pub fn name(&self) -> String {
        let Some(o) = self.result.as_ref().and_then(|r| r.options) else {
            // Without colours of its own, a profile describes sRGB.
            let srgb = self.profile.as_ref().is_some_and(|p| p.primaries.is_none());
            return if srgb { "sRGB" } else { "Older calibration" }.into();
        };
        let mut name = colours_name(o.colours).to_string();
        if o.white == WhiteTarget::Native {
            name += ", own white";
        }
        if o.curve == Curve::Srgb {
            name += ", sRGB curve";
        }
        name
    }

    /// Its own values, to tell it from the others.
    pub fn detail(&self) -> String {
        let Some(r) = &self.result else {
            return "Made before 0.4.17, so its values were not kept".into();
        };
        let white = r
            .after
            .white_cct
            .map_or(String::new(), |k| format!(", white {:.0}K", (k / 10.0).round() * 10.0));
        let (cast, curve) = (r.after.tint_error, r.after.tone_error);
        format!("{}: cast {cast:.2}%, curve {curve:.2}%{white}", r.age())
    }
}

pub fn colours_name(c: Colours) -> &'static str {
    match c {
        Colours::Srgb => "sRGB",
        Colours::P3 => "Mac colours (P3)",
        Colours::Own => "Monitor's own",
    }
}

/// What the last calibration achieved.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Measured {
    pub before: Quality,
    pub after: Quality,
    /// Red, green and blue compared with sRGB.
    #[serde(default)]
    pub strength: Option<[f64; 3]>,
    /// The same with strong colours toned down.
    #[serde(default)]
    pub toned: Option<[f64; 3]>,
    /// What it was made for. Missing before 0.4.16.
    #[serde(default)]
    pub options: Option<Options>,
    /// Seconds since 1970.
    pub time: u64,
}

impl PartialEq for Measured {
    fn eq(&self, other: &Self) -> bool {
        self.time == other.time
    }
}

fn now() -> u64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    t.map_or(0, |d| d.as_secs())
}

impl Measured {
    pub fn new(o: &Outcome) -> Self {
        Measured {
            before: o.before,
            after: o.after,
            strength: o.strength,
            toned: o.toned,
            options: Some(o.options),
            time: now(),
        }
    }

    fn days(&self) -> u64 {
        now().saturating_sub(self.time) / 86400
    }

    pub fn outdated(&self) -> bool {
        self.days() >= 60
    }

    pub fn age(&self) -> String {
        let minutes = now().saturating_sub(self.time) / 60;
        match (self.days(), minutes) {
            (0, 0) => "just now".into(),
            (0, m) if m < 60 => format!("{m} min ago"),
            (0, m) => format!("{} h {} min ago", m / 60, m % 60),
            (1, _) => "yesterday".into(),
            (d, _) if d < 60 => format!("{d} days ago"),
            (d, _) => format!("{} months ago", d / 30),
        }
    }
}

/// For calibrations made before profiles were stored. Which options they used is
/// not known, so this assumes the usual ones.
fn with_defaults(mix: Option<Mat3>) -> Profile {
    Profile {
        curve: Curve::Gamma22,
        ..Profile::srgb(mix)
    }
}

/// 0.4.2 stored only the matrix.
fn profile<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Profile>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Profile(Profile),
        Mix(Mat3),
    }
    Ok(Option::<Stored>::deserialize(d)?.map(|s| match s {
        Stored::Profile(p) => p,
        Stored::Mix(m) => with_defaults(Some(m)),
    }))
}

fn undimmed() -> f64 {
    1.0
}

impl Saved {
    /// What the display shows with the correction on or off.
    pub fn table(&self, on: bool) -> Ramp {
        if on { &self.ramp } else { &self.base }.dimmed(self.dim)
    }

    pub fn wanted(&self) -> Ramp {
        self.table(self.on)
    }

    pub fn wanted_profile(&self) -> Option<&Profile> {
        self.profile.as_ref().filter(|_| self.on)
    }

    pub fn current(&self) -> Kept {
        Kept {
            ramp: self.ramp.clone(),
            profile: self.profile.clone(),
            result: self.result.clone(),
        }
    }

    /// All calibrations, newest first, each with its place in the history. The
    /// one in use has none.
    pub fn all(&self) -> Vec<(Option<usize>, Kept)> {
        let others = self.history.iter().cloned().enumerate().map(|(i, k)| (Some(i), k));
        let mut all: Vec<_> = std::iter::once((None, self.current())).chain(others).collect();
        all.sort_by_key(|(_, k)| std::cmp::Reverse(k.time()));
        all
    }

    /// Uses this one of the history. The one in use takes its place.
    pub fn choose(&mut self, index: usize) {
        let now = self.current();
        let Some(place) = self.history.get_mut(index) else {
            return;
        };
        let k = std::mem::replace(place, now);
        (self.ramp, self.profile, self.result) = (k.ramp, k.profile, k.result);
    }

    /// Adds to the history. If it is full the oldest makes room, but never the
    /// one just added.
    fn remember(&mut self, k: Kept) {
        self.history.retain(|h| !h.same(&k));
        if self.current().same(&k) {
            return;
        }
        while self.history.len() + 2 > KEEP {
            let oldest = (0..self.history.len()).min_by_key(|i| self.history[*i].time());
            self.history.remove(oldest.expect("it is not empty"));
        }
        self.history.push(k);
    }
}

/// Files a new calibration. A worse one never replaces a good one: it is only
/// kept as an alternative.
pub fn combine(old: Option<Saved>, new: impl Into<Kept>, original: Option<Ramp>, better: bool) -> Saved {
    let new = new.into();
    match old {
        Some(mut o) if better => {
            let before = o.current();
            o.history.retain(|h| !h.same(&new));
            (o.ramp, o.profile, o.result) = (new.ramp, new.profile, new.result);
            o.remember(before);
            o.on = true;
            // Made for the old calibration.
            o.dim = 1.0;
            o
        }
        Some(mut o) => {
            o.remember(new);
            o
        }
        None => Saved {
            ramp: new.ramp,
            base: original.filter(|r| r.is_valid()).unwrap_or_else(Ramp::identity),
            profile: new.profile,
            on: better,
            dim: 1.0,
            old_brightness: None,
            result: new.result,
            history: vec![],
        },
    }
}

pub type All = BTreeMap<String, Saved>;

/// Before 0.4.17 only one other calibration was kept.
#[derive(Deserialize)]
struct Stored {
    #[serde(flatten)]
    saved: Saved,
    #[serde(default)]
    previous: Option<Ramp>,
    #[serde(default, alias = "previous_mix", deserialize_with = "profile")]
    previous_profile: Option<Profile>,
}

/// Before 0.3.2 only the correction itself was stored.
#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Current(Box<Stored>),
    Old(Ramp),
}

fn parse(data: &[u8]) -> Option<All> {
    let entries: BTreeMap<String, Entry> = serde_json::from_slice(data).ok()?;
    let upgrade = |e| match e {
        Entry::Current(stored) => {
            let mut s = stored.saved;
            if let Some(ramp) = stored.previous {
                s.remember((ramp, stored.previous_profile).into());
            }
            s.history.retain(|k| k.ramp.is_valid());
            // No need to measure again if it is known to look like sRGB.
            let strength = s.result.as_ref().and_then(|r| r.strength);
            if s.profile.is_none() && strength.is_some_and(|s| near_srgb(&s)) {
                s.profile = Some(with_defaults(None));
            }
            s
        }
        Entry::Old(ramp) => Saved {
            ramp,
            base: Ramp::identity(),
            profile: None,
            on: true,
            dim: 1.0,
            old_brightness: None,
            result: None,
            history: vec![],
        },
    };
    let all = entries.into_iter().map(|(id, e)| (id, upgrade(e)));
    Some(
        all.filter(|(_, s)| s.ramp.is_valid() && s.base.is_valid() && (0.5..=1.0).contains(&s.dim))
            .collect(),
    )
}

/// When the calibrations were last saved.
pub fn written() -> Option<std::time::SystemTime> {
    let file = folder()?.join("calibration.json");
    std::fs::metadata(file).ok()?.modified().ok()
}

pub fn load() -> All {
    let read = || parse(&std::fs::read(folder()?.join("calibration.json")).ok()?);
    read().unwrap_or_default()
}

/// Writes to another file, then renames it, so a crash cannot leave half of it.
fn write(name: &str, data: &impl Serialize) -> std::io::Result<()> {
    let folder = folder().ok_or(std::io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(name);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(data)?)?;
    std::fs::rename(tmp, path)
}

pub fn save(all: &All) -> Result<(), String> {
    write("calibration.json", all).map_err(|e| format!("Could not save the calibration: {e}"))
}

/// What to aim for on each monitor, for the next calibration. Monitors that
/// have the usual settings can be missing.
pub type Choices = BTreeMap<String, Options>;

pub fn load_choices() -> Choices {
    let read = || serde_json::from_slice(&std::fs::read(folder()?.join("settings.json")).ok()?).ok();
    read().unwrap_or_default()
}

pub fn save_choices(all: &Choices) -> Result<(), String> {
    write("settings.json", all).map_err(|e| format!("Could not save the settings: {e}"))
}

/// Equal apart from rounding by the graphics driver.
pub fn same(a: &Ramp, b: &Ramp) -> bool {
    let (a, b) = (a.0.iter().flatten(), b.0.iter().flatten());
    a.zip(b).all(|(x, y)| x.abs_diff(*y) <= 514)
}

/// Windows resets the colour table of every monitor when the colour profile of
/// one changes. Puts back what got lost, except on the display `skip`. Says
/// whether anything was.
pub fn repair(monitors: &[Monitor], all: &All, skip: Option<&str>) -> bool {
    let mut lost = false;
    for m in monitors {
        let Some(s) = all.get(&m.id).filter(|_| skip != Some(&m.id)) else {
            continue;
        };
        if !m.hdr && m.ramp().is_ok_and(|r| !same(&r, &s.wanted())) {
            log!(
                "{} lost its colour table, putting it back: {:?}",
                m.name,
                m.set_ramp(&s.wanted())
            );
            lost = true;
        }
    }
    lost
}

/// Windows also resets a table by itself, for example when a setting of the
/// graphics card changes. Puts those back. A table that another app has set is
/// left alone, because that may be on purpose.
pub fn undo_resets(monitors: &[Monitor], all: &All) -> bool {
    let neutral = Ramp::identity();
    let is_reset = |m: &&Monitor| {
        let wanted = all.get(&m.id).map(|s| s.wanted());
        wanted.is_some_and(|w| !same(&w, &neutral)) && m.ramp().is_ok_and(|r| same(&r, &neutral))
    };
    let reset: Vec<_> = monitors.iter().filter(is_reset).cloned().collect();
    repair(&reset, all, None)
}

/// Turns on every saved correction the user left on.
pub fn apply(all: &All) {
    let on = |s: &&Saved| s.on || s.dim < 1.0;
    let monitors = crate::screen::monitors();
    // Profiles first, because each one resets the tables of all monitors.
    for m in &monitors {
        if let Some(p) = all.get(&m.id).filter(on).and_then(|s| s.wanted_profile()) {
            log!("colour profile for {}: {:?}", m.name, m.set_profile(Some(p)));
        }
    }
    for m in &monitors {
        if let Some(s) = all.get(&m.id).filter(on) {
            log!("correction on for {}: {:?}", m.name, m.set_ramp(&s.wanted()));
        }
    }
    // Windows loads profiles in its own time while signing in.
    if all.values().any(|s| s.wanted_profile().is_some()) {
        for _ in 0..5 {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let monitors = crate::screen::monitors();
            for m in monitors.iter().filter(|m| !m.hdr) {
                let wanted = all.get(&m.id).and_then(|s| s.wanted_profile());
                if wanted.is_some() && !m.has_profile(wanted) {
                    log!("colour profile for {} again: {:?}", m.name, m.set_profile(wanted));
                }
            }
            repair(&monitors, all, None);
        }
    }
}

/// Both logs as one text.
pub fn report() -> String {
    let logs = log::both();
    logs.iter()
        .map(|(from, t)| format!("==== {from} ====\n{t}\n"))
        .collect()
}

/// Saves both logs in one file, to be added to a report.
pub fn save_report() -> Result<PathBuf, String> {
    let file = folder().ok_or("No folder to save in.")?.join("ColorMetr-report.txt");
    std::fs::write(&file, report()).map_err(|e| format!("Could not save the report: {e}"))?;
    Ok(file)
}

/// Address of a new issue with the questions filled in. Only the versions are
/// in it; the rest is in the file, which the user adds.
pub fn issue() -> String {
    let body = format!(
        "**What happened?**\n\n\n**What did you do before that?**\n\n\n**Log**\n\
         Drag ColorMetr-report.txt here. The folder with it is open.\n\n\
         ColorMetr {} on {}\n",
        env!("CARGO_PKG_VERSION"),
        crate::screen::system()
    );
    let mut url = String::from("https://github.com/promptsmithy/ColorMetr/issues/new?body=");
    for b in body.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' => url.push(b as char),
            _ => url += &format!("%{b:02X}"),
        }
    }
    url
}

/// Opens one of our own pages in the browser.
pub fn browse(url: &str) {
    if !url.starts_with("https://github.com/promptsmithy/ColorMetr/") {
        return;
    }
    #[cfg(windows)]
    {
        use std::ptr::null;
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
        let open = windows_sys::core::w!("open");
        let code = unsafe { ShellExecuteW(std::ptr::null_mut(), open, url.as_ptr(), null(), null(), SW_SHOWNORMAL) };
        // Everything above 32 means that it worked.
        log!("page opened: {}", code as usize > 32);
    }
    #[cfg(not(windows))]
    if !cfg!(test) {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
}

/// Opens the folder of a file with that selected.
pub fn show(file: &std::path::Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer needs the quotes exactly here, even for paths with spaces.
        // With its full path, or one lying next to our EXE would be started.
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let _ = std::process::Command::new(PathBuf::from(windows).join("explorer.exe"))
            .raw_arg(format!("/select,\"{}\"", file.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    let _ = std::process::Command::new("open").arg("-R").arg(file).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_issue_asks_what_happened() {
        let url = issue();
        assert!(url.starts_with("https://github.com/promptsmithy/ColorMetr/issues/new?body=%2A%2AWhat%20happened%3F"));
        assert!(url.contains(concat!("ColorMetr%20", env!("CARGO_PKG_VERSION"))));
        assert!(
            url.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"%-._:/?=".contains(&b))
        );
    }

    #[test]
    fn calibrations_from_older_versions_are_kept() {
        let mut ramp = Ramp::identity();
        ramp.0[0].iter_mut().for_each(|x| *x = (*x as f64 * 0.9) as u16);
        let old = serde_json::to_vec(&BTreeMap::from([("a", &ramp)])).unwrap();
        let all = parse(&old).unwrap();
        assert_eq!(
            all["a"],
            Saved {
                ramp,
                base: Ramp::identity(),
                profile: None,
                on: true,
                dim: 1.0,
                old_brightness: None,
                result: None,
                history: vec![],
            }
        );
        assert_eq!(parse(&serde_json::to_vec(&all).unwrap()).unwrap(), all);
    }

    #[test]
    fn turning_off_keeps_the_calibration() {
        let mut ramp = Ramp::identity();
        ramp.0[0][255] = 60000;
        let mut s = Saved {
            ramp: ramp.clone(),
            base: Ramp::identity(),
            profile: None,
            on: false,
            dim: 1.0,
            old_brightness: None,
            result: None,
            history: vec![],
        };
        assert_eq!(s.wanted(), Ramp::identity());
        s.on = true;
        assert_eq!(s.wanted(), ramp);
    }

    #[test]
    #[cfg(not(windows))]
    fn a_new_profile_does_not_cost_other_monitors_their_correction() {
        let _alone = crate::screen::TESTS.write().unwrap();
        let ramp = |top| {
            let mut r = Ramp::identity();
            r.0[0].iter_mut().for_each(|x| *x = (*x as f64 * top) as u16);
            r
        };
        let monitors = crate::screen::monitors();
        let [a, b] = monitors.clone().try_into().ok().unwrap();
        let p = Profile::srgb(Some([[0.9, 0.1, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]));
        let mut all = All::new();
        all.insert(a.id.clone(), combine(None, (ramp(0.9), Some(p.clone())), None, true));
        all.insert(b.id.clone(), combine(None, (ramp(0.8), None), None, true));
        b.set_ramp(&ramp(0.8)).unwrap();
        // The stand-in resets all tables here, as Windows does.
        a.set_profile(Some(&p)).unwrap();
        assert_eq!(b.ramp().unwrap(), Ramp::identity());
        assert!(repair(&monitors, &all, Some(&a.id)));
        assert_eq!(b.ramp().unwrap(), ramp(0.8));
        assert_eq!(a.ramp().unwrap(), Ramp::identity(), "skipped");
        assert!(repair(&monitors, &all, None));
        assert_eq!(a.ramp().unwrap(), ramp(0.9));
        // Windows resets one without a change of ours.
        b.set_ramp(&Ramp::identity()).unwrap();
        assert!(undo_resets(&monitors, &all));
        assert_eq!(b.ramp().unwrap(), ramp(0.8));
        // Another app's table stays.
        b.set_ramp(&ramp(0.5)).unwrap();
        assert!(!undo_resets(&monitors, &all));
        assert_eq!(b.ramp().unwrap(), ramp(0.5));
        // Switched off stays off.
        all.get_mut(&b.id).unwrap().on = false;
        assert!(repair(&monitors, &all, None));
        assert_eq!(b.ramp().unwrap(), Ramp::identity());
        a.set_profile(None).unwrap();
    }

    #[test]
    fn a_profile_stays_with_its_calibration() {
        let (a, b) = (Profile::srgb(None), Profile::srgb(Some([[0.0, 1.0, 0.0]; 3])));
        let id = Ramp::identity;
        let s = combine(None, (id(), Some(a.clone())), None, true);
        let mut s = combine(Some(s), (id(), Some(b.clone())), None, true);
        let other = |s: &Saved| s.history[0].profile.clone();
        assert_eq!((s.profile.clone(), other(&s)), (Some(b.clone()), Some(a.clone())));
        s.choose(0);
        assert_eq!((s.profile.clone(), other(&s)), (Some(a.clone()), Some(b.clone())));
        let mut s = combine(Some(s), (id(), None), None, false);
        assert_eq!((s.wanted_profile(), s.history.len()), (Some(&a), 2));
        s.on = false;
        assert_eq!(s.wanted_profile(), None);
    }

    #[test]
    fn older_calibrations_get_a_profile_if_it_is_known() {
        let quality = Quality {
            tone_error: 0.5,
            tint_error: 0.5,
            white_cct: Some(6500.0),
        };
        let read = |strength| {
            let mut s = combine(None, (Ramp::identity(), None), None, true);
            s.result = Some(Measured {
                before: quality,
                after: quality,
                strength,
                toned: None,
                options: None,
                time: 0,
            });
            let all = All::from([("a".into(), s)]);
            parse(&serde_json::to_vec(&all).unwrap()).unwrap()["a"].profile.clone()
        };
        assert_eq!(read(Some([0.96, 1.01, 0.98])), Some(with_defaults(None)));
        assert_eq!(read(Some([0.96, 1.24, 0.98])), None, "must be measured");
        assert_eq!(read(None), None);
    }

    fn made(top: u16, time: u64) -> Kept {
        let mut ramp = Ramp::identity();
        ramp.0[0].iter_mut().for_each(|x| *x = (*x).min(top));
        let q = Quality {
            tone_error: 0.066,
            tint_error: 0.113,
            white_cct: Some(6489.4),
        };
        Kept {
            result: Some(Measured {
                before: q,
                after: q,
                strength: None,
                toned: None,
                options: Some(Options::default()),
                time,
            }),
            ..(ramp, None).into()
        }
    }

    #[test]
    fn the_last_five_are_kept_without_repeats() {
        let times = |s: &Saved| s.all().iter().map(|(_, k)| k.time()).collect::<Vec<_>>();
        let mut s = combine(None, made(60001, 1), None, true);
        for i in 2..=7 {
            s = combine(Some(s), made(60000 + i, i as u64), None, true);
        }
        assert_eq!(times(&s), [7, 6, 5, 4, 3]);
        assert_eq!(s.all()[0].0, None, "the newest is in use");
        // Using another one changes neither the list nor its order.
        let (place, oldest) = s.all().pop().unwrap();
        s.choose(place.unwrap());
        assert_eq!((times(&s), s.current()), (vec![7, 6, 5, 4, 3], oldest));
        // The one in use is not dropped for a new one, although it is the oldest.
        let better = combine(Some(s.clone()), made(60008, 8), None, true);
        assert_eq!(times(&better), [8, 7, 6, 5, 3]);
        let worse = combine(Some(s.clone()), made(60008, 8), None, false);
        assert_eq!((times(&worse), worse.current().time()), (vec![8, 7, 6, 5, 3], 3));
        // The same correction again takes the place of the old entry.
        assert_eq!(
            times(&combine(Some(s.clone()), made(60006, 9), None, true)),
            [9, 7, 5, 4, 3]
        );
        assert_eq!(
            times(&combine(Some(s.clone()), made(60003, 9), None, true)),
            [9, 7, 6, 5, 4]
        );
        let all = All::from([("a".into(), s)]);
        let back = parse(&serde_json::to_vec(&all).unwrap()).unwrap();
        assert_eq!((times(&back["a"]), &back), (vec![7, 6, 5, 4, 3], &all));
    }

    #[test]
    fn the_one_before_from_0_4_16_moves_to_the_list() {
        let mix = Some([[0.9, 0.1, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        let s = combine(None, made(60002, 2), None, true);
        let mut old = serde_json::to_value(All::from([("a".into(), s)])).unwrap();
        let entry = old["a"].as_object_mut().unwrap();
        entry.remove("history");
        entry.insert("previous".into(), serde_json::to_value(made(60001, 1).ramp).unwrap());
        entry.insert(
            "previous_profile".into(),
            serde_json::to_value(Profile::srgb(mix)).unwrap(),
        );
        let s = parse(old.to_string().as_bytes()).unwrap().remove("a").unwrap();
        assert_eq!((s.current(), s.history.len()), (made(60002, 2), 1));
        assert_eq!(
            (s.history[0].ramp.clone(), s.history[0].name()),
            (made(60001, 1).ramp, "sRGB".into())
        );
        // As for a monitor that needed no toning down.
        let name = |p| Kept::from((Ramp::identity(), p)).name();
        assert_eq!(name(Some(Profile::srgb(None))), "sRGB");
        let wide = Profile {
            primaries: Some([[0.23, 0.11, 0.01], [0.14, 0.35, 0.04], [0.1, 0.04, 0.5]]),
            ..Profile::srgb(None)
        };
        assert_eq!(name(Some(wide)), "Older calibration");
        assert_eq!(name(None), "Older calibration");
        assert!(s.current().detail().ends_with("cast 0.11%, curve 0.07%, white 6490K"));
    }

    #[test]
    fn choices_survive_the_file() {
        let mac = Options {
            colours: Colours::P3,
            curve: Curve::Srgb,
            ..Options::default()
        };
        let all = Choices::from([("a".into(), mac), ("b".into(), Options::default())]);
        let text = serde_json::to_vec(&all).unwrap();
        assert_eq!(serde_json::from_slice::<Choices>(&text).unwrap(), all);
    }

    #[test]
    fn a_matrix_from_the_last_version_is_kept() {
        let m = [[0.9, 0.1, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let s = combine(None, (Ramp::identity(), Some(Profile::srgb(Some(m)))), None, true);
        let all = All::from([("a".into(), s)]);
        let mut old = serde_json::to_value(&all).unwrap();
        let entry = old["a"].as_object_mut().unwrap();
        entry.remove("profile");
        entry.remove("history");
        entry.insert("previous".into(), serde_json::to_value(Ramp::identity()).unwrap());
        entry.insert("mix".into(), serde_json::to_value(m).unwrap());
        entry.insert("previous_mix".into(), serde_json::Value::Null);
        let old = parse(old.to_string().as_bytes()).unwrap();
        assert_eq!(old["a"].profile, Some(with_defaults(Some(m))));
        assert_eq!(old["a"].history, [Kept::from((Ramp::identity(), None))]);
        assert_eq!(parse(&serde_json::to_vec(&all).unwrap()).unwrap(), all);
    }

    #[test]
    fn a_worse_calibration_does_not_replace_a_good_one() {
        let ramp = |top| {
            let mut r = Ramp::identity();
            r.0[0][255] = top;
            r
        };
        let first = combine(None, (ramp(60000), None), None, true);
        assert!(first.on && first.base == Ramp::identity());
        let worse = combine(Some(first.clone()), (ramp(50000), None), Some(ramp(60000)), false);
        assert!(worse.on && worse.ramp == ramp(60000) && worse.history == [(ramp(50000), None).into()]);
        let better = combine(Some(first), (ramp(61000), None), Some(ramp(60000)), true);
        assert!(better.on && better.ramp == ramp(61000) && better.history == [(ramp(60000), None).into()]);
        assert_eq!(better.base, Ramp::identity());
        assert!(!combine(None, (ramp(50000), None), None, false).on);
    }

    #[test]
    fn dimming_survives_saving_and_switching_but_not_a_new_calibration() {
        let mut s = combine(None, (Ramp::identity(), None), None, true);
        s.dim = 0.8;
        let all = All::from([("a".into(), s.clone())]);
        assert_eq!(parse(&serde_json::to_vec(&all).unwrap()).unwrap(), all);
        assert_eq!(s.table(true).0[1][255], 52428);
        assert_eq!(s.table(false).0[1][255], 52428);
        assert_eq!(combine(Some(s), (Ramp::identity(), None), None, true).dim, 1.0);
        // Files from 0.3.2 have no such entry.
        let mut old = serde_json::to_value(&all).unwrap();
        old["a"].as_object_mut().unwrap().remove("dim");
        assert_eq!(parse(old.to_string().as_bytes()).unwrap()["a"].dim, 1.0);
    }
}
