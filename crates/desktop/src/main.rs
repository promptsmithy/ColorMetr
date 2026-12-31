#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod backlight;
mod compare;
mod graphics;
mod instance;
#[cfg(windows)]
mod mixer;
mod screen;
mod store;
mod theme;
mod tray;
mod update;
mod worker;

use backlight::Backlight;
use colormetr_core::calib::{Colours, Curve, Options, Quality, Ramp, WhiteTarget};
use colormetr_core::edid;
use colormetr_core::link::Pairing;
use colormetr_core::log;
use colormetr_core::matching::{Choice, Direction, MIN_DIM, MatchStage, Matched, TOLERANCE};
use colormetr_core::math;
use colormetr_core::profile::Profile;
use colormetr_core::relay;
use colormetr_core::session::{Outcome, Stage};
use compare::Compare;
use eframe::egui::{self, Color32, RichText, Sense, Stroke, StrokeKind, Vec2, ViewportCommand as Cmd, pos2, vec2};
use raw_window_handle::HasWindowHandle;
use screen::{Mode, Monitor};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use theme::{
    BAD, GOOD, Icon, LINE, MUTED, TEXT, WARN, banner, card, choices, heading, muted, option, primary, rows, section,
    setting, switch,
};
use update::{State as Up, Update};
use worker::Shared;

fn main() -> eframe::Result {
    let has = |flag: &str| std::env::args().skip(1).any(|a| a == flag);
    if let Some(path) = store::folder().map(|f| f.join("ColorMetr-log.txt")) {
        log::init(
            path,
            &format!("ColorMetr {} on {}", env!("CARGO_PKG_VERSION"), screen::system()),
        );
    }
    for m in screen::monitors() {
        log!(
            "display: {}{}{}",
            describe(&m),
            if m.main { ", main" } else { "" },
            match (m.hdr, m.managed) {
                (_, true) => ", colours managed by Windows",
                (true, _) => ", HDR on",
                _ => "",
            }
        );
    }
    // For when the window itself will not open.
    if has("--send-log") {
        let result = store::log_code().and_then(|code| relay::send(&code, &log::both(), |_, _| ()));
        log!("log sent: {result:?}");
        std::process::exit(result.is_err() as i32);
    }
    if let Some(old) = std::env::args_os().skip_while(|a| a != "--updated").nth(1) {
        update::finish(old.into());
    }
    if has("--tray") {
        tray::run();
        return Ok(());
    }
    if has("--apply") {
        store::apply(&store::load());
        return Ok(());
    }
    // Two open copies would undo each other's colour changes while measuring.
    let _only = match has("--demo") {
        true => None,
        false => match instance::claim(has("--updated")) {
            Some(only) => Some(only),
            None => {
                log!("already open, showing that window instead");
                return Ok(());
            }
        },
    };
    if !has("--demo") && screen::autostart() {
        // The entry may name a previous file or version.
        if let Err(e) = screen::set_autostart(true) {
            log!("sign-in entry not updated: {e}");
        }
        tray::start();
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon-256.png")).ok();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("ColorMetr")
        .with_inner_size([1040.0, 820.0])
        .with_min_inner_size([800.0, 560.0]);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    graphics::memory("at the start");
    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..graphics::options()
    };
    let (demo, start) = (has("--demo"), has("--start"));
    eframe::run_native(
        "ColorMetr",
        options,
        Box::new(move |cc| {
            let app = App::new(&cc.egui_ctx, demo, start);
            graphics::report(cc.wgpu_render_state.as_ref());
            Ok(Box::new(app))
        }),
    )
}

fn window_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(16)
        .inner_margin(24)
}

fn describe(m: &Monitor) -> String {
    format!("{}, {} x {}, {} Hz", m.name, m.size[0], m.size[1], m.hz)
}

#[derive(Default)]
struct LogNote {
    sending: bool,
    /// Parts that have arrived, of all.
    progress: (usize, usize),
    text: Option<(Color32, String)>,
}

enum View {
    Home,
    Help,
    Session {
        qr: egui::TextureHandle,
        shared: Arc<Shared>,
        monitor: Monitor,
        original: Option<Ramp>,
        fullscreen: bool,
    },
    Done {
        outcome: Outcome,
        monitor: Monitor,
    },
    Compare {
        monitor: Monitor,
        picture: Box<Compare>,
        /// Set when opened from the result page, to go back there.
        outcome: Option<Outcome>,
    },
    Match {
        qr: egui::TextureHandle,
        shared: Arc<Shared>,
        monitors: Vec<Monitor>,
        mover: Mover,
    },
    Matched {
        monitors: Vec<Monitor>,
        results: Vec<Matched>,
    },
}

/// Moves the full-screen window between displays, one step per moment, because
/// Windows needs time to act on each.
#[derive(Default)]
struct Mover {
    step: u32,
    since: Option<Instant>,
    tries: u32,
    fullscreen: bool,
}

impl Mover {
    /// Returns the result once the window is on the display `id`.
    fn advance(
        &mut self,
        ctx: &egui::Context,
        window: Option<raw_window_handle::RawWindowHandle>,
        target: &Monitor,
        check: bool,
    ) -> Option<Result<(), String>> {
        ctx.request_repaint();
        let there = |w| !check || screen::monitor_of(w).as_ref() == Some(&target.id);
        if self.step == 0 && self.fullscreen && window.is_none_or(there) {
            return Some(Ok(()));
        }
        let pause = Duration::from_millis([0, 300, 200, 700][self.step as usize]);
        if self.since.get_or_insert_with(Instant::now).elapsed() < pause {
            return None;
        }
        self.since = Some(Instant::now());
        self.step += 1;
        match self.step {
            1 => {
                ctx.send_viewport_cmd(Cmd::Fullscreen(false));
                ctx.send_viewport_cmd(Cmd::Maximized(false));
            }
            2 => {
                if let Some(w) = window {
                    target.bring(w);
                }
            }
            3 => {
                ctx.send_viewport_cmd(Cmd::Fullscreen(true));
                ctx.send_viewport_cmd(Cmd::WindowLevel(egui::WindowLevel::AlwaysOnTop));
                ctx.send_viewport_cmd(Cmd::Focus);
                self.fullscreen = true;
            }
            _ => {
                self.step = 0;
                self.since = None;
                let ok = window.is_none_or(there);
                log!("window moved to {}: {ok}", target.name);
                if ok {
                    self.tries = 0;
                    return Some(Ok(()));
                }
                self.tries += 1;
                self.fullscreen = false;
                if self.tries >= 3 {
                    return Some(Err(format!(
                        "The ColorMetr window could not be moved to {}.",
                        target.name
                    )));
                }
            }
        }
        None
    }
}

/// What a calibrated display is really showing right now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Live {
    On,
    Off,
    /// Neither: Windows, a game or another app replaced the colour table.
    Replaced,
}

struct App {
    view: View,
    monitors: Vec<Monitor>,
    /// Identifier of the display to calibrate.
    selected: Option<String>,
    /// When the display list was last read.
    listed: Option<Instant>,
    saved: store::All,
    live: BTreeMap<String, Live>,
    /// Display to open the comparison for on the next frame.
    compare: Option<Monitor>,
    /// The page about brightness is open instead of a monitor.
    brightness_page: bool,
    /// The list of saved calibrations is open.
    history: bool,
    /// `--compare`: open the comparison as soon as a calibration finishes.
    auto_compare: bool,
    /// Result line under the log buttons, filled in by the sending thread.
    log_note: Arc<Mutex<LogNote>>,
    /// Calibration settings of each monitor.
    choices: store::Choices,
    /// Part of Display P3 each monitor says it can show, if it says so.
    wide: BTreeMap<String, Option<f64>>,
    demo: bool,
    autostart: bool,
    /// `--start`: begin pairing without waiting for a click.
    start: bool,
    message: Option<(Color32, String)>,
    /// Patch drawn last frame; reported as visible on the next one.
    ticket: Option<u64>,
    /// `--match`: begin matching brightness on the first frame.
    auto_match: bool,
    direction: Direction,
    backlight: Backlight,
    /// The test picture, shown small on the pictured monitors.
    picture: Option<egui::TextureHandle>,
    icon: Option<egui::TextureHandle>,
    focused: bool,
    /// Height of the monitors' pictures, which give way to everything else.
    picture_high: f32,
    /// The window with the calibration settings is open.
    settings: bool,
    /// The window for reporting a problem is open.
    report: bool,
    /// The window for updates is open.
    update: Option<Update>,
    /// When a colour profile last changed, which resets the colour tables of
    /// all monitors a moment later.
    profile_changed: Cell<Option<Instant>>,
    /// Monitors whose profile still has to be set, with the attempts left.
    /// Windows refuses for a few seconds after a display setting changed.
    pending: BTreeMap<String, u32>,
    /// A Windows setting being switched on another thread.
    switching: Option<Receiver<Result<(), String>>>,
    /// Monitors that Windows uses a profile of ours for.
    profiled: BTreeSet<String>,
    /// When the tables were last looked at because of that.
    repaired: Option<Instant>,
}

const LOST: &str = "Connection lost. Leave the phone where it is, it reconnects by itself.  Esc cancels.";

const MOVED: &str = "The phone moved. Leave it where it is now, this part is measured again.  Esc cancels.";

/// Monitors that show less of Display P3 than this are not offered it.
const WIDE_ENOUGH: f64 = 0.9;

/// Smallest and largest height of a monitor's picture.
const PICTURE: (f32, f32) = (96.0, 250.0);

impl App {
    fn new(ctx: &egui::Context, demo: bool, start: bool) -> Self {
        theme::apply(ctx);
        App {
            view: View::Home,
            monitors: Vec::new(),
            selected: None,
            listed: None,
            // The demo must not show or touch real calibrations.
            saved: if demo { store::All::new() } else { store::load() },
            live: BTreeMap::new(),
            compare: None,
            brightness_page: false,
            history: false,
            auto_compare: std::env::args().any(|a| a == "--compare"),
            log_note: Arc::default(),
            choices: if demo {
                store::Choices::new()
            } else {
                store::load_choices()
            },
            wide: BTreeMap::new(),
            demo,
            autostart: screen::autostart(),
            start,
            message: None,
            ticket: None,
            auto_match: std::env::args().any(|a| a == "--match"),
            direction: Direction::default(),
            backlight: Backlight::new(ctx.clone(), demo),
            picture: compare::thumbnail(ctx),
            icon: icon(ctx),
            focused: true,
            picture_high: PICTURE.1,
            settings: false,
            report: false,
            update: None,
            profile_changed: Cell::new(None),
            pending: BTreeMap::new(),
            switching: None,
            profiled: BTreeSet::new(),
            repaired: None,
        }
    }

    /// Calibration settings of this monitor.
    fn options(&self, m: &Monitor) -> Options {
        self.choices.get(&m.id).copied().unwrap_or_default()
    }

    fn fail(&mut self, text: String) {
        log!("shown to user: {text}");
        self.message = Some((BAD, text));
    }

    fn handle(frame: &eframe::Frame) -> Option<raw_window_handle::RawWindowHandle> {
        Some(frame.winit_window()?.window_handle().ok()?.as_raw())
    }

    /// Notices displays being plugged in or removed, and HDR being switched.
    fn refresh_monitors(&mut self, frame: &eframe::Frame) {
        let pause = if self.pending.is_empty() { 2000 } else { 1000 };
        if self.listed.is_some_and(|t| t.elapsed() < Duration::from_millis(pause)) {
            return;
        }
        self.listed = Some(Instant::now());
        let blocked: Vec<_> = self.monitors.iter().filter(|m| m.hdr).map(|m| m.id.clone()).collect();
        let known: Vec<_> = self.monitors.iter().map(|m| m.id.clone()).collect();
        self.monitors = screen::monitors();
        for m in &self.monitors {
            // New here, or Windows just stopped getting in the way.
            if !m.hdr && (!known.contains(&m.id) || blocked.contains(&m.id)) {
                self.pending.insert(m.id.clone(), 5);
            }
        }
        for m in &self.monitors {
            self.wide.entry(m.id.clone()).or_insert_with(|| {
                let [r, g, b, _] = edid::colours(&m.edid()?)?;
                Some(math::p3_part([r, g, b]))
            });
            if self.backlight.get(m).is_none() {
                self.backlight.read(m);
            }
        }
        if !self.demo {
            store::undo_resets(&self.monitors, &self.saved);
        }
        self.read_live();
        self.complete();
        if self.chosen().is_none() {
            self.selected = Self::handle(frame)
                .and_then(screen::monitor_of)
                .or_else(|| self.monitors.first().map(|m| m.id.clone()));
        }
    }

    /// Sets profiles that are missing although the correction is on: after an
    /// update from a version that made none or different ones, and when Windows
    /// was not ready before.
    fn complete(&mut self) {
        if self.demo {
            self.pending.clear();
            return;
        }
        for m in self.monitors.clone() {
            let Some(left) = self.pending.remove(&m.id) else {
                continue;
            };
            let Some(s) = self.saved.get(&m.id) else { continue };
            if !s.on || m.hdr || m.has_profile(s.profile.as_ref()) {
                continue;
            }
            // After HDR, Windows changes the table a few times. If it stays
            // different, another app may have set it on purpose.
            if !m.ramp().is_ok_and(|r| store::same(&r, &s.table(true))) {
                log!("{} has other colours for now, looks left: {left}", m.name);
                if left > 1 {
                    self.pending.insert(m.id.clone(), left - 1);
                }
                continue;
            }
            log!("completing the correction on {}, attempts left: {left}", m.name);
            if left > 0 {
                self.pending.insert(m.id.clone(), left - 1);
            }
            self.sync(&m);
        }
    }

    /// Switches HDR or automatic colour management. This can take seconds.
    fn switch(&mut self, ctx: &egui::Context, m: &Monitor, mode: Mode, on: bool) {
        self.message = None;
        if self.demo {
            self.message = Some((MUTED, "Nothing is changed in the demo.".into()));
            return;
        }
        let (tx, rx) = channel();
        let (m, ctx) = (m.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = m.switch(mode, on);
            log!("{mode:?} of {} switched to {on}: {result:?}", m.name);
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.switching = Some(rx);
    }

    /// The Windows settings of a monitor that get in the way of a correction.
    fn windows_settings(&mut self, ui: &mut egui::Ui, m: &Monitor) {
        if let Some(rx) = &self.switching
            && let Ok(result) = rx.try_recv()
        {
            self.switching = None;
            // Look at the monitors again at once.
            self.listed = None;
            if let Err(e) = result {
                self.fail(e);
            }
        }
        let mut change = None;
        for (mode, name, why) in [
            (Mode::Hdr, "HDR", "Keep it off. A correction has no effect with it."),
            (
                Mode::Auto,
                "Automatically manage color for apps",
                "Keep it off. It gets in the way of a correction.",
            ),
        ] {
            let Some(now) = m.modes.get(mode) else { continue };
            let mut on = now;
            setting(ui, name, why, |ui| {
                ui.add_enabled_ui(self.switching.is_none(), |ui| switch(ui, &mut on, name));
            });
            if on != now {
                change = Some((mode, on));
            }
        }
        if let Some((mode, on)) = change {
            self.switch(&ui.ctx().clone(), m, mode, on);
        }
    }

    fn read_live(&mut self) {
        for m in &self.monitors {
            let Some(s) = self.saved.get(&m.id) else { continue };
            let now = match m.ramp() {
                _ if self.demo => {
                    if s.on {
                        Live::On
                    } else {
                        Live::Off
                    }
                }
                Ok(r) if store::same(&r, &s.table(true)) && m.has_profile(s.profile.as_ref()) => Live::On,
                Ok(r) if store::same(&r, &s.table(false)) && m.has_profile(None) => Live::Off,
                _ => Live::Replaced,
            };
            if m.profiled() || self.demo && s.on && s.profile.is_some() {
                self.profiled.insert(m.id.clone());
            } else {
                self.profiled.remove(&m.id);
            }
            if self.live.insert(m.id.clone(), now) != Some(now) {
                log!("correction on {} is now {now:?} (wanted on: {})", m.name, s.on);
            }
        }
    }

    /// Changes a display's real colours, except in the demo.
    fn put(&self, m: &Monitor, ramp: &Ramp, profile: Option<&Profile>) -> Result<(), String> {
        if self.demo {
            return Ok(());
        }
        // The table comes last, because a new profile may reset it. It is set
        // even if the profile fails: it does most of the work.
        if !m.has_profile(profile) {
            self.profile_changed.set(Some(Instant::now()));
        }
        let result = m.set_profile(profile);
        m.set_ramp(ramp)?;
        result
    }

    /// Puts back the corrections Windows drops when a colour profile changes.
    /// It does so in its own time, hence several looks.
    fn repair(&mut self, ctx: &egui::Context) {
        let Some(changed) = self.profile_changed.get() else {
            return;
        };
        // These show test colours on purpose.
        if self.demo || self.switching.is_some() || matches!(self.view, View::Session { .. } | View::Match { .. }) {
            return;
        }
        // Windows mostly does it within a second. Until it is put back the
        // display shows wrong colours, so look often at first.
        let since = changed.elapsed();
        let pause = Duration::from_millis(if since < Duration::from_millis(1500) { 15 } else { 300 });
        ctx.request_repaint_after(pause);
        if self.repaired.is_some_and(|t| t.elapsed() < pause) {
            return;
        }
        let skip = match &self.view {
            View::Compare { monitor, .. } => Some(monitor.id.as_str()),
            _ => None,
        };
        let lost = store::repair(&self.monitors, &self.saved, skip);
        self.repaired = Some(Instant::now());
        if lost {
            log!("that was {} ms after a colour profile changed", since.as_millis());
        }
        let over = since > Duration::from_secs(4);
        if over {
            self.profile_changed.set(None);
        }
        if lost || over {
            self.read_live();
        }
    }

    /// Makes a display show what the user chose for it, and remembers that.
    fn sync(&mut self, m: &Monitor) {
        let Some(s) = self.saved.get(&m.id) else { return };
        let result = self
            .put(m, &s.wanted(), s.wanted_profile())
            .and_then(|_| if self.demo { Ok(()) } else { store::save(&self.saved) });
        log!(
            "correction {} for {}: {result:?}",
            if s.on { "on" } else { "off" },
            m.name
        );
        if let Err(e) = result {
            // Windows may only need a moment, so try again before complaining.
            let late = s.on && !m.hdr && !m.has_profile(s.wanted_profile());
            let left = *self.pending.entry(m.id.clone()).or_insert(5);
            if !late || left == 0 {
                self.pending.remove(&m.id);
                self.fail(e);
            }
        } else {
            self.pending.remove(&m.id);
        }
        self.read_live();
    }

    /// Keeps a new calibration, and the ones before it.
    fn keep(&mut self, m: &Monitor, outcome: &Outcome, original: Option<Ramp>) {
        let new = store::Kept {
            ramp: outcome.ramp.clone(),
            profile: outcome.profile.clone(),
            result: Some(store::Measured::new(outcome)),
        };
        let better = outcome.after.total() < outcome.before.total();
        let entry = store::combine(self.saved.remove(&m.id), new, original, better);
        self.saved.insert(m.id.clone(), entry);
        self.sync(m);
    }

    /// Settings of a calibrated monitor, one per row.
    fn controls(&mut self, ui: &mut egui::Ui, m: &Monitor) {
        let home = matches!(self.view, View::Home);
        let profiled = self.profiled.contains(&m.id);
        let Some(s) = self.saved.get_mut(&m.id) else { return };
        let mut changed = false;
        let detail = match (s.on, profiled) {
            (true, true) => "Colour profile in use",
            (true, false) => "On",
            _ => "Off. The monitor looks as it did before.",
        };
        setting(ui, "Colour correction", detail, |ui| {
            changed |= switch(ui, &mut s.on, "Colour correction").changed();
        });
        if home && !s.history.is_empty() {
            let count = s.history.len() + 1;
            let name = format!("Saved calibrations ({count})");
            setting(
                ui,
                "Saved calibrations",
                &format!("{} is chosen", s.current().name()),
                |ui| {
                    let b = ui.button(format!("Show all {count}"));
                    b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
                    self.history |= b.clicked();
                },
            );
        }
        if s.dim < 1.0 {
            let light = s.dim.powf(2.2) * 100.0;
            let detail = format!("To about {light:.0}% brightness. Costs some contrast.");
            setting(ui, "Dimmed in software", &detail, |ui| {
                if ui.button("Remove dimming").clicked() {
                    s.dim = 1.0;
                    changed = true;
                }
            });
        }
        if changed {
            self.message = None;
            self.sync(m);
        }
    }

    /// What needs attention on a monitor.
    fn notices(&mut self, ui: &mut egui::Ui, m: &Monitor) {
        if m.managed {
            banner(
                ui,
                WARN,
                "Windows manages this monitor's colours itself, which gets in the way of a correction. Turn off \
                 \"Automatically manage color for apps\" below. Choosing 10 bits per colour (10 bpc) can turn it \
                 on again.",
                |_| (),
            );
        } else if m.hdr {
            banner(
                ui,
                WARN,
                "HDR is on, so a correction has no effect. Turn it off below.",
                |_| (),
            );
        }
        if self.switching.is_some() {
            banner(
                ui,
                MUTED,
                "Windows is changing the setting. The screen may go black for a moment.",
                |_| (),
            );
        }
        if self.backlight.ignores(m) {
            banner(
                ui,
                WARN,
                "This monitor ignored the brightness change. Use its own buttons, or try another picture mode.",
                |_| (),
            );
        }
        let Some(s) = self.saved.get(&m.id) else { return };
        let wanted = self.options(m);
        if s.result.as_ref().and_then(|r| r.options).is_some_and(|o| o != wanted) {
            let there = s
                .history
                .iter()
                .any(|k| k.result.as_ref().is_some_and(|r| r.options == Some(wanted)));
            let text = if there {
                "This monitor's settings have changed. One of the saved calibrations fits them."
            } else {
                "This monitor's settings have changed. Calibrate again to use them."
            };
            banner(ui, WARN, text, |_| ());
        }
        if s.on && s.profile.is_none() {
            let text = "Calibrate again to give Windows a colour profile for this monitor.";
            banner(ui, MUTED, text, |_| ());
        }
        let on = if s.on { Live::On } else { Live::Off };
        if self.pending.contains_key(&m.id) && s.on && !m.hdr {
            banner(ui, MUTED, "Windows is still busy. Trying again...", |_| ());
        } else if !m.hdr && self.live.get(&m.id).is_some_and(|l| *l != on) {
            let text = "Windows or another app changed the colours.";
            if banner(ui, WARN, text, |ui| ui.button("Apply again").clicked()) {
                self.message = None;
                self.sync(m);
            }
        }
    }

    fn backlight(&mut self, ui: &mut egui::Ui, m: &Monitor) {
        let state = self.backlight.get(m);
        let detail = match state {
            Some(Some(_)) => "The monitor's own setting",
            Some(None) => "Use the monitor's buttons. It does not take commands from the PC.",
            None => "Asking the monitor...",
        };
        setting(ui, "Brightness", detail, |ui| {
            let Some(Some((now, max))) = state else { return };
            let mut value = now;
            ui.add_sized(vec2(30.0, 20.0), egui::Label::new(value.to_string()));
            ui.spacing_mut().slider_width = 240.0;
            ui.spacing_mut().slider_rail_height = 4.0;
            let v = ui.visuals_mut();
            v.selection.bg_fill = theme::ACCENT;
            v.handle_shape = egui::style::HandleShape::Circle;
            ui.spacing_mut().interact_size.y = 22.0;
            let slider = ui.add(egui::Slider::new(&mut value, 0..=max).show_value(false));
            slider.widget_info(|| egui::WidgetInfo::slider(true, value as f64, format!("Brightness of {}", m.name)));
            // The knob in white, over the one in the colour of the rail.
            let radius = slider.rect.height() / 2.5;
            let part = value as f32 / max.max(1) as f32;
            let x = egui::lerp(slider.rect.left() + radius..=slider.rect.right() - radius, part);
            ui.painter()
                .circle_filled(pos2(x, slider.rect.center().y), radius + 1.0, TEXT);
            slider.on_hover_text("If the screen does not change, the monitor's picture mode may lock its brightness.");
            if value != now {
                self.backlight.set(m, value);
                // The user picked a new level, so the old one is history.
                if let Some(s) = self.saved.get_mut(&m.id)
                    && s.old_brightness.take().is_some()
                {
                    self.remember();
                }
            }
        });
    }

    fn remember(&mut self) {
        if !self.demo
            && let Err(e) = store::save(&self.saved)
        {
            self.fail(e);
        }
    }

    fn open_compare(&mut self, ctx: &egui::Context, frame: &eframe::Frame, m: Monitor) {
        let Some(s) = self.saved.get(&m.id) else { return };
        let mut items = vec![compare::Item {
            name: "Not corrected".into(),
            detail: "As it was before the first calibration".into(),
            correction: (s.base.clone(), None),
        }];
        let all = s.all();
        let used = 1 + all.iter().position(|(i, _)| i.is_none()).unwrap_or(0);
        items.extend(all.into_iter().map(|(i, k)| {
            let used = if i.is_none() { " - in use" } else { "" };
            compare::Item {
                name: k.name() + used,
                detail: k.detail(),
                correction: (k.ramp, k.profile.and_then(|p| p.mix)),
            }
        }));
        let picture = Box::new(Compare::new(items, [0, used]));
        // Neutral table: the picture carries both corrections itself.
        if let Err(e) = self.put(&m, &Ramp::identity(), None) {
            return self.fail(e);
        }
        log!("comparing on {}: {}", m.name, picture.describe());
        if let Some(h) = Self::handle(frame) {
            m.bring(h);
        }
        ctx.send_viewport_cmd(Cmd::Fullscreen(true));
        ctx.send_viewport_cmd(Cmd::Focus);
        let outcome = match std::mem::replace(&mut self.view, View::Home) {
            View::Done { outcome, .. } => Some(outcome),
            _ => None,
        };
        self.view = View::Compare {
            monitor: m,
            picture,
            outcome,
        };
    }

    fn comparison(&mut self, ui: &mut egui::Ui) {
        let View::Compare { picture, .. } = &mut self.view else {
            return;
        };
        let sides = picture.sides;
        let close = picture.show(ui);
        if picture.sides != sides {
            log!("now comparing {}", picture.describe());
        }
        if close {
            ui.ctx().send_viewport_cmd(Cmd::Fullscreen(false));
            if let View::Compare { monitor, outcome, .. } = std::mem::replace(&mut self.view, View::Home) {
                self.sync(&monitor);
                if let Some(outcome) = outcome {
                    self.view = View::Done { outcome, monitor };
                }
            }
        }
    }

    fn chosen(&self) -> Option<&Monitor> {
        self.monitors.iter().find(|m| Some(&m.id) == self.selected.as_ref())
    }

    fn start(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        self.message = None;
        self.listed = None;
        self.refresh_monitors(frame);
        let started = self
            .chosen()
            .cloned()
            .ok_or("No display was found.".to_string())
            .and_then(|m| {
                log!("starting on {} (demo {})", describe(&m), self.demo);
                // Read first: it tells us early if this display cannot be corrected,
                // and it is what we put back if anything goes wrong.
                let original = if self.demo { None } else { Some(m.ramp()?) };
                if let Some(o) = &original {
                    log!(
                        "colour table before: {}",
                        if *o == Ramp::identity() {
                            "none"
                        } else {
                            "already corrected"
                        }
                    );
                }
                // The test patches must appear on the chosen display.
                if let Some(h) = Self::handle(frame) {
                    m.bring(h);
                }
                let (pairing, shared) = worker::start(ctx.clone(), m.clone(), self.options(&m), self.demo)?;
                Ok((qr_texture(ctx, &pairing)?, shared, m, original))
            });
        match started {
            Ok((qr, shared, monitor, original)) => {
                self.view = View::Session {
                    qr,
                    shared,
                    monitor,
                    original,
                    fullscreen: false,
                }
            }
            Err(e) => self.fail(e),
        }
    }

    fn state(&self, m: &Monitor) -> (Color32, &'static str) {
        if m.managed {
            return (WARN, "Managed by Windows");
        }
        if m.hdr {
            return (WARN, "HDR is on");
        }
        match self.live.get(&m.id).filter(|_| self.saved.contains_key(&m.id)) {
            Some(Live::On) => (GOOD, "Calibrated"),
            Some(Live::Off) => (MUTED, "Correction off"),
            Some(Live::Replaced) => (WARN, "Changed by another app"),
            None => (MUTED, "Not calibrated"),
        }
    }

    /// The connected monitors, in the sidebar.
    fn displays(&mut self, ui: &mut egui::Ui) {
        let here = matches!(self.view, View::Home) && !self.brightness_page;
        let mut pick = None;
        for m in &self.monitors {
            let (area, r) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::click());
            let chosen = here && Some(&m.id) == self.selected.as_ref();
            r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, chosen, &m.name));
            theme::side_back(ui, area, chosen, &r);
            let (color, text) = self.state(m);
            // In the proportions of the monitor.
            let (space, real) = (vec2(64.0, 42.0), vec2(m.size[0].max(1) as f32, m.size[1].max(1) as f32));
            let screen = real * (space.x / real.x).min(space.y / real.y);
            let center = pos2(area.left() + 14.0 + space.x / 2.0, area.center().y);
            let glass = egui::Rect::from_center_size(center, screen);
            if let Some(t) = &self.picture {
                // Bright when corrected, so the state shows at a glance.
                let light = if color == GOOD { 255 } else { 110 };
                egui::Image::new((t.id(), screen))
                    .corner_radius(5)
                    .uv(cover(vec2(16.0, 9.0), screen))
                    .tint(Color32::from_gray(light))
                    .paint_at(ui, glass);
            }
            let p = ui.painter();
            p.rect_stroke(
                glass,
                5.0,
                Stroke::new(1.0, Color32::from_gray(72)),
                StrokeKind::Outside,
            );
            let left = area.left() + 14.0 + space.x + 12.0;
            let ink = if chosen || r.hovered() {
                TEXT
            } else {
                Color32::from_gray(205)
            };
            let fit = |text: &str, font, ink, room: f32| {
                let mut job = egui::text::LayoutJob::simple(text.into(), font, ink, room);
                job.wrap.max_rows = 1;
                job.wrap.break_anywhere = true;
                p.layout_job(job)
            };
            let room = area.right() - left - 6.0;
            let name = fit(&m.name, theme::strong(13.5), ink, room);
            let state = fit(text, egui::FontId::proportional(12.0), MUTED, room - 12.0);
            let middle = area.center().y;
            p.galley(pos2(left, middle - 1.0 - name.size().y), name, ink);
            p.circle_filled(pos2(left + 3.5, middle + 5.0 + state.size().y / 2.0), 3.5, color);
            p.galley(pos2(left + 12.0, middle + 5.0), state, MUTED);
            if r.clicked() {
                pick = Some(m.id.clone());
            }
        }
        if pick.is_some() {
            self.selected = pick;
            self.message = None;
            self.brightness_page = false;
            self.view = View::Home;
        }
    }

    /// Monitors and pages on the left.
    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let frame = egui::Frame::new().fill(theme::SIDE).inner_margin(12);
        egui::Panel::left("side")
            .exact_size(248.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(frame)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    if let Some(i) = &self.icon {
                        ui.add(egui::Image::new((i.id(), Vec2::splat(28.0))).corner_radius(8));
                    }
                    ui.label(RichText::new("ColorMetr").font(theme::strong(17.0)));
                });
                ui.add_space(14.0);
                let several = self.monitors.len() > 1 || self.demo;
                let rest = if self.demo { 150.0 } else { 190.0 };
                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - rest).max(72.0))
                    .show(ui, |ui| self.displays(ui));
                let help = matches!(self.view, View::Help);
                if several {
                    ui.add_space(8.0);
                    let here = self.brightness_page && !help;
                    if theme::nav(ui, here, Icon::Sun, "Match brightness").clicked() {
                        self.brightness_page = true;
                        self.message = None;
                        self.view = View::Home;
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if theme::nav(ui, help, Icon::Help, "Help and logs").clicked() {
                        self.view = View::Help;
                    }
                    if !self.demo && theme::nav(ui, false, Icon::Update, "Check for updates").clicked() {
                        self.update = Some(Update::check(ui.ctx()));
                    }
                    if self.demo {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("  Demo. Nothing on this PC is changed.")
                                .size(12.0)
                                .color(WARN),
                        );
                    }
                });
            });
    }

    /// Calibrated displays whose brightness can be matched.
    fn matchable(&self) -> Vec<(Monitor, store::Saved)> {
        if self.demo {
            let neutral = store::combine(None, (Ramp::identity(), None), None, true);
            let Some(m) = self.monitors.first() else {
                return Vec::new();
            };
            let named = |i| {
                let mut m = m.clone();
                m.name = format!("Demo display {}", i + 1);
                m
            };
            return (0..worker::DEMO_DISPLAYS)
                .map(|i| (named(i), neutral.clone()))
                .collect();
        }
        let mut all: Vec<_> = self
            .monitors
            .iter()
            .filter(|m| !m.hdr)
            .filter_map(|m| Some((m.clone(), self.saved.get(&m.id)?.clone())))
            .collect();
        // The main display is usually the brighter one. Starting with the one
        // the others follow saves going back to it.
        all.sort_by_key(|(m, _)| m.main == (self.direction == Direction::Dim));
        all
    }

    fn brightness(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let ready = self.matchable().len() >= 2;
        let old: Vec<_> = self
            .monitors
            .iter()
            .filter(|m| {
                let s = self.saved.get(&m.id);
                s.is_some_and(|s| s.old_brightness.is_some() || s.dim < 1.0)
            })
            .cloned()
            .collect();
        heading(ui, "Match brightness");
        muted(ui, "Hold the phone at each monitor, and they end up equally bright.");
        ui.add_space(8.0);
        for (way, title, detail) in [
            (
                Direction::Brighten,
                "Brighten the dimmer one",
                "The dimmer monitor is turned up as far as it goes. Nothing gets darker.",
            ),
            (
                Direction::Dim,
                "Dim the brighter one",
                "The brighter monitor is turned down to the dimmer one.",
            ),
        ] {
            if option(ui, self.direction == way, title, detail).clicked() {
                self.direction = way;
            }
        }
        ui.add_space(4.0);
        if !ready {
            banner(ui, MUTED, "Calibrate at least two monitors first.", |_| ());
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let start = ui.add_enabled_ui(ready, |ui| primary(ui, "Start matching").clicked());
            if start.inner {
                let ctx = ui.ctx().clone();
                self.start_match(&ctx, frame);
            }
            if !old.is_empty() && ui.button("Restore old brightness").clicked() {
                self.restore_brightness(&old);
            }
        });
    }

    /// Undoes matching, no matter how long ago it was.
    fn restore_brightness(&mut self, monitors: &[Monitor]) {
        for m in monitors {
            let Some(s) = self.saved.get_mut(&m.id) else { continue };
            if let Some(old) = s.old_brightness.take() {
                log!("restoring brightness {old} of {}", m.name);
                self.backlight.set(m, old);
            }
            s.dim = 1.0;
            self.sync(m);
        }
        self.message = Some((MUTED, "The old brightness is back.".into()));
    }

    fn start_match(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        self.message = None;
        self.listed = None;
        self.refresh_monitors(frame);
        let displays = self.matchable();
        let monitors: Vec<_> = displays.iter().map(|d| d.0.clone()).collect();
        let names: Vec<_> = monitors.iter().map(|m| &m.name).collect();
        log!("matching brightness of {names:?} (demo {})", self.demo);
        let started = if monitors.len() < 2 {
            Err("Matching needs at least two calibrated displays without HDR.".to_string())
        } else {
            worker::start_match(ctx.clone(), displays, self.direction, self.demo)
                .and_then(|(pairing, shared)| Ok((qr_texture(ctx, &pairing)?, shared)))
        };
        match started {
            Ok((qr, shared)) => {
                self.view = View::Match {
                    qr,
                    shared,
                    monitors,
                    mover: Mover::default(),
                }
            }
            Err(e) => self.fail(e),
        }
    }

    fn matching(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        let window = Self::handle(frame);
        let View::Match {
            qr,
            shared,
            monitors,
            mover,
        } = &mut self.view
        else {
            return;
        };
        let finished = shared.matched.lock().unwrap().take();
        if let Some(result) = finished {
            let monitors = std::mem::take(monitors);
            leave_fullscreen(&ctx);
            self.ticket = None;
            self.view = View::Home;
            match result {
                Ok(results) => {
                    self.note_match(&monitors, &results);
                    self.view = View::Matched { monitors, results };
                }
                Err(e) => self.fail(e),
            }
            ctx.request_repaint();
            return;
        }
        let mut stop = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if let Some(i) = shared.wanted_place()
            && let Some(result) = mover.advance(&ctx, window, &monitors[i], !self.demo)
        {
            shared.placed(result);
        }
        if mover.step == 0 && !mover.fullscreen {
            stop |= pairing_page(ui, qr, "Match brightness");
        } else {
            let area = ui.max_rect();
            let patch = draw_patch(ui, shared, &mut self.ticket);
            let stage = shared.matching.lock().unwrap().clone();
            let below = egui::Rect::from_min_max(egui::pos2(area.left(), patch.bottom() + 12.0), area.max);
            match stage {
                // While moving, the last text belongs to another display.
                _ if mover.step != 0 => {}
                _ if shared.lost.load(Ordering::Relaxed) => note(ui, below, LOST),
                Some(MatchStage::Aim { index }) => {
                    target_rings(ui, patch);
                    note(
                        ui,
                        below,
                        &format!(
                            "Point the phone at this display ({}), facing the circles, then press Start on it.  Esc cancels.",
                            monitors[index].name
                        ),
                    );
                }
                Some(MatchStage::Working { .. }) | None => {
                    note(ui, below, "Comparing brightness. Keep the phone still.  Esc cancels.");
                }
                Some(MatchStage::ByHand { difference, why, .. }) => {
                    if let Some(c) = by_hand(ui, below, difference, &why) {
                        *shared.choice.lock().unwrap() = Some(c);
                    }
                }
            }
            ctx.request_repaint();
        }
        if stop {
            shared.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Remembers what matching changed, so it can be undone at any time.
    fn note_match(&mut self, monitors: &[Monitor], results: &[Matched]) {
        for d in results {
            let m = &monitors[d.index];
            if !self.demo {
                self.backlight.read(m);
            }
            let Some(s) = self.saved.get_mut(&m.id) else { continue };
            if let Some((was, now)) = d.brightness
                && was != now
            {
                // After matching twice, the oldest value is the user's own.
                s.old_brightness.get_or_insert(was);
            }
            if let Some((_, now)) = d.dim {
                s.dim = now;
            }
            self.sync(m);
        }
    }

    fn matched(&mut self, ui: &mut egui::Ui) {
        let View::Matched { monitors, results } = &self.view else {
            return;
        };
        let (monitors, results) = (monitors.clone(), results.clone());
        let equal = results.iter().all(|d| d.after.abs() <= TOLERANCE * 1.2);
        theme::tick(ui);
        ui.add_space(4.0);
        heading(
            ui,
            if equal {
                "Your monitors are equally bright"
            } else {
                "Your monitors are closer now"
            },
        );
        muted(
            ui,
            if equal {
                "As far as the phone can tell. Your colour calibrations are still valid."
            } else {
                "They could not be made equal this way. Your colour calibrations are still valid."
            },
        );
        ui.add_space(8.0);
        let most = results.iter().map(|d| d.before.max(d.after)).fold(0.0, f64::max) + 1.0;
        card(ui, |ui| {
            ui.spacing_mut().interact_size.y = 20.0;
            ui.spacing_mut().item_spacing.y = 4.0;
            for d in &results {
                let mut how = Vec::new();
                if let Some((was, now)) = d.brightness.filter(|b| b.0 != b.1) {
                    how.push(format!("brightness {was} to {now}"));
                }
                if d.dim.is_some() {
                    how.push("dimmed in software".into());
                }
                if how.is_empty() {
                    let moved = (d.before - d.after).abs() > TOLERANCE;
                    how.push(if moved { "changed by hand" } else { "not changed" }.into());
                }
                ui.horizontal(|ui| {
                    section(ui, &monitors[d.index].name);
                    muted(ui, how.join(", "));
                });
                for (name, value, gray) in [("Before", d.before, 110), ("After", d.after, 0)] {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        let (r, _) = ui.allocate_exact_size(vec2(56.0, 18.0), Sense::hover());
                        let font = egui::FontId::proportional(13.0);
                        let at = r.left_center();
                        ui.painter().text(at, egui::Align2::LEFT_CENTER, name, font, MUTED);
                        let full = (ui.available_width() - 150.0).max(60.0);
                        let (r, _) = ui.allocate_exact_size(vec2(full, 18.0), Sense::hover());
                        let long = full * ((1.0 + value) / most).clamp(0.02, 1.0) as f32;
                        let bar = egui::Rect::from_center_size(r.center(), vec2(full, 10.0));
                        ui.painter().rect_filled(bar, 5.0, theme::WELL);
                        let bar = egui::Rect::from_min_size(bar.min, vec2(long, 10.0));
                        let fill = if gray == 0 {
                            theme::ACCENT
                        } else {
                            Color32::from_gray(gray)
                        };
                        ui.painter().rect_filled(bar, 5.0, fill);
                        muted(ui, format!("{:.0}%", (1.0 + value) * 100.0));
                    });
                }
                if d.index + 1 < results.len() {
                    ui.add_space(12.0);
                }
            }
        });
        ui.add_space(4.0);
        if results.iter().any(|d| d.after < -TOLERANCE * 1.2) && self.direction == Direction::Brighten {
            muted(
                ui,
                "The dimmer monitor is as bright as it goes, or as you left it. Nothing was made darker.",
            );
        }
        if results.iter().any(|d| d.dim.is_some()) {
            ui.colored_label(WARN, "Software dimming costs some contrast.");
        }
        let changed = results.iter().any(|d| d.brightness.is_some() || d.dim.is_some());
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if primary(ui, "Done").clicked() {
                self.view = View::Home;
            }
            if changed && ui.button("Restore old brightness").clicked() {
                self.restore_brightness(&monitors);
                self.view = View::Home;
            }
        });
        if changed {
            muted(ui, "You can also restore it later under Match brightness.");
        }
    }

    fn home(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.refresh_monitors(frame);
        ctx.request_repaint_after(Duration::from_secs(2));
        // The monitor's own menu may have been used in the meantime.
        let focused = ctx.input(|i| i.focused);
        if focused && !self.focused {
            self.monitors.iter().for_each(|m| self.backlight.read(m));
        }
        self.focused = focused;

        if let Some((color, text)) = &self.message {
            banner(ui, *color, text, |_| ());
            ui.add_space(4.0);
        }
        if self.brightness_page {
            self.brightness(ui, frame);
        } else if let Some(m) = self.chosen().cloned() {
            self.monitor_page(ui, frame, &m);
        } else {
            muted(ui, "Looking for monitors...");
        }
    }

    fn monitor_page(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame, m: &Monitor) {
        let saved = self.saved.get(&m.id);
        let (calibrated, result) = (saved.is_some(), saved.and_then(|s| s.result.clone()));
        let mut go = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.spacing_mut().interact_size.y = 0.0;
                heading(ui, &m.name);
                let main = if m.main { "  ·  Main display" } else { "" };
                muted(ui, format!("{} × {}  ·  {} Hz{main}", m.size[0], m.size[1], m.hz));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                go = if calibrated {
                    primary(ui, "Calibrate again").clicked()
                } else {
                    primary(ui, "Calibrate this monitor").clicked()
                };
                self.settings |= ui.button("Settings").clicked();
            });
        });
        ui.add_space(4.0);
        self.hero(ui, m);
        self.notices(ui, m);
        if let Some(r) = result {
            results(ui, &r.before, &r.after, (r.strength, r.toned), r.options);
        }
        rows(ui, |ui| {
            self.controls(ui, m);
            self.backlight(ui, m);
            self.windows_settings(ui, m);
            if !self.saved.is_empty() && !self.demo {
                let mut on = self.autostart;
                let (name, why) = (
                    "Keep corrections on",
                    "Puts colours back after you sign in, or if something resets them.",
                );
                let changed = setting(ui, name, why, |ui| switch(ui, &mut on, name).changed());
                if changed {
                    match screen::set_autostart(on) {
                        Ok(()) if on => tray::start(),
                        Ok(()) => tray::stop(),
                        Err(e) => self.fail(e),
                    }
                    self.autostart = screen::autostart();
                }
            }
        });
        if go {
            let ctx = ui.ctx().clone();
            self.start(&ctx, frame);
        }
    }

    /// Large picture of the chosen monitor, with its state on it.
    fn hero(&mut self, ui: &mut egui::Ui, m: &Monitor) {
        let size = vec2(ui.available_width(), self.picture_high);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let (color, text) = self.state(m);
        if let Some(t) = &self.picture {
            let light = if color == GOOD { 255 } else { 95 };
            egui::Image::new((t.id(), size))
                .corner_radius(14)
                .uv(cover(vec2(16.0, 9.0), size))
                .tint(Color32::from_gray(light))
                .paint_at(ui, rect);
        }
        let at = pos2(rect.left() + 14.0, rect.bottom() - 14.0);
        let first = theme::pill(ui, at, Some(color), text);
        let next = pos2(first.right() + 8.0, at.y);
        let Some(s) = self.saved.get(&m.id) else {
            theme::pill(ui, next, None, "Takes about two minutes with your iPhone");
            return;
        };
        let k = s.current();
        let age = k.result.as_ref().map_or(String::new(), |r| {
            let again = if r.outdated() { ", worth doing again" } else { "" };
            format!("  ·  {}{again}", r.age())
        });
        theme::pill(ui, next, None, &(k.name() + &age));
        let button = egui::Rect::from_min_size(
            pos2(rect.right() - 14.0 - 104.0, rect.bottom() - 14.0 - 34.0),
            vec2(104.0, 34.0),
        );
        // Not `put`, which would move what follows up into the picture.
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(button));
        if child.add_sized(button.size(), egui::Button::new("Compare")).clicked() {
            self.compare = Some(m.clone());
        }
    }

    /// List of the saved calibrations of a monitor, to switch between them.
    fn history_window(&mut self, ctx: &egui::Context) {
        if !self.history {
            return;
        }
        let found = self.chosen().cloned();
        let Some((m, s)) = found.and_then(|m| Some((m.clone(), self.saved.get(&m.id)?))) else {
            self.history = false;
            return;
        };
        let (all, on) = (s.all(), s.on);
        let mut pick = None;
        let window = egui::Modal::new(egui::Id::unique("history"))
            .frame(window_frame())
            .show(ctx, |ui| {
                ui.set_width(560.0);
                title(ui, &format!("Saved calibrations of {}", m.name));
                muted(
                    ui,
                    "The last five, newest first. Lower cast and curve values are better.",
                );
                ui.add_space(6.0);
                for (number, (index, k)) in all.iter().enumerate() {
                    let used = index.is_none();
                    let line = if used { theme::ACCENT } else { LINE };
                    egui::Frame::new()
                        .fill(Color32::from_gray(37))
                        .stroke(Stroke::new(if used { 1.5 } else { 1.0 }, line))
                        .corner_radius(10)
                        .inner_margin(egui::Margin::symmetric(16, 1))
                        .show(ui, |ui| {
                            setting(ui, &k.name(), &k.detail(), |ui| match index {
                                None if on => _ = ui.colored_label(GOOD, "In use"),
                                None => muted(ui, "Switched off"),
                                Some(i) => {
                                    let b = ui.button("Use");
                                    b.widget_info(|| {
                                        let label = format!("Use number {}", number + 1);
                                        egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                                    });
                                    if b.clicked() {
                                        pick = Some(*i);
                                    }
                                }
                            });
                        });
                }
                ui.add_space(8.0);
                close(ui)
            });
        if let Some(i) = pick {
            self.use_saved(&m, i);
        }
        if window.inner || window.should_close() {
            self.history = false;
        }
    }

    /// Switches to another saved calibration. The settings go with it, so that
    /// calibrating again makes the same kind.
    fn use_saved(&mut self, m: &Monitor, index: usize) {
        let Some(s) = self.saved.get_mut(&m.id) else { return };
        s.choose(index);
        s.on = true;
        let k = s.current();
        log!("using a saved calibration of {}: {}, {}", m.name, k.name(), k.detail());
        if let Some(o) = k.result.and_then(|r| r.options) {
            self.choose_options(m, o);
        }
        self.message = None;
        self.sync(m);
    }

    fn choose_options(&mut self, m: &Monitor, o: Options) {
        if self.options(m) == o {
            return;
        }
        log!("settings of {}: {o:?}", m.name);
        self.choices.insert(m.id.clone(), o);
        if !self.demo
            && let Err(e) = store::save_choices(&self.choices)
        {
            self.fail(e);
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.settings {
            return;
        }
        let Some(m) = self.chosen().cloned() else {
            self.settings = false;
            return;
        };
        let old = self.options(&m);
        let mut o = old;
        let wide = self.wide.get(&m.id).copied().flatten();
        let window = egui::Modal::new(egui::Id::unique("settings"))
            .frame(window_frame())
            .show(ctx, |ui| {
                ui.set_width(560.0);
                title(ui, &format!("Settings for {}", m.name));
                ui.add_space(4.0);
                // Also if it was chosen before, to be able to see that.
                let p3 = wide.is_some_and(|w| w >= WIDE_ENOUGH) || old.colours == Colours::P3;
                for (colours, detail) in [
                    (
                        Colours::Srgb,
                        "Recommended. Right for most websites, apps, games and videos.",
                    ),
                    (
                        Colours::P3,
                        "For editing P3 photos and videos. Apps that do not manage colours, which is most of them, \
                         look more vivid than they should.",
                    ),
                    (
                        Colours::Own,
                        "Nothing is toned down, so most things look more vivid than they should.",
                    ),
                ] {
                    if (colours != Colours::P3 || p3)
                        && option(ui, o.colours == colours, store::colours_name(colours), detail).clicked()
                    {
                        o.colours = colours;
                    }
                }
                if let Some(w) = wide.filter(|_| !p3) {
                    let part = w * 100.0;
                    muted(
                        ui,
                        format!("Mac colours (P3) are not offered, because this monitor shows only about {part:.0}% of them."),
                    );
                }
                ui.add_space(6.0);
                setting(ui, "White", "", |ui| {
                    let options = [
                        (WhiteTarget::D65, "Standard (6500K)"),
                        (WhiteTarget::Native, "Keep the monitor's own"),
                    ];
                    choices(ui, &mut o.white, &options)
                });
                setting(ui, "Brightness curve", "", |ui| {
                    let options = [(Curve::Gamma22, "Gamma 2.2"), (Curve::Srgb, "sRGB curve")];
                    choices(ui, &mut o.curve, &options)
                });
                muted(
                    ui,
                    "Saved for this monitor and used the next time you calibrate it. Monitors look most alike with the \
                     same settings.",
                );
                ui.add_space(8.0);
                close(ui)
            });
        self.choose_options(&m, o);
        if window.inner || window.should_close() {
            self.settings = false;
        }
    }

    fn update_window(&mut self, ctx: &egui::Context) {
        let Some(update) = self.update.clone() else { return };
        let state = update.state();
        if let Up::Loaded(release, data) = &state {
            match update::install(release, data) {
                Ok(()) => {
                    self.update = None;
                    return ctx.send_viewport_cmd(Cmd::Close);
                }
                Err(e) => update.fail(e),
            }
        }
        let window = egui::Modal::new(egui::Id::unique("update"))
            .frame(window_frame())
            .show(ctx, |ui| {
                ui.set_width(480.0);
                let mine = env!("CARGO_PKG_VERSION");
                match &state {
                    Up::Checking => {
                        title(ui, "Checking for updates");
                        ui.horizontal(|ui| {
                            ui.spinner();
                            muted(ui, "Asking GitHub for the newest version.");
                        });
                    }
                    Up::Current => {
                        title(ui, "ColorMetr is up to date");
                        muted(ui, format!("You have the newest version, {mine}."));
                    }
                    Up::Found(r) => {
                        title(ui, &format!("ColorMetr {} is available", r.version));
                        let size = r
                            .size
                            .map_or(String::new(), |s| format!(" The download is {} MB.", (s >> 20).max(1)));
                        muted(ui, format!("You have {mine}.{size}"));
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(&r.notes);
                        });
                        ui.add_space(4.0);
                        muted(ui, "ColorMetr closes and opens again. Your calibrations stay.");
                    }
                    Up::Loading(r, part) => {
                        title(ui, &format!("Downloading ColorMetr {}", r.version));
                        ui.add(
                            egui::ProgressBar::new(*part)
                                .fill(theme::ACCENT)
                                .corner_radius(8)
                                .show_percentage(),
                        );
                    }
                    Up::Loaded(..) => title(ui, "Installing"),
                    Up::Failed(why) => {
                        title(ui, "No update was installed");
                        ui.colored_label(WARN, why);
                    }
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if let Up::Found(r) = &state
                        && primary(ui, "Update").clicked()
                    {
                        update.download(ctx, r.clone());
                    }
                    if matches!(state, Up::Failed(_)) {
                        if ui.button("Try again").clicked() {
                            self.update = Some(Update::check(ctx));
                        }
                        if ui.button("Open download page").clicked() {
                            store::browse(update::PAGE);
                        }
                    }
                    ui.button(match state {
                        Up::Found(_) => "Not now",
                        Up::Loading(..) => "Cancel",
                        _ => "Close",
                    })
                    .clicked()
                })
                .inner
            });
        // A click beside the window must not end a download.
        if window.inner || (window.should_close() && !matches!(state, Up::Loading(..))) {
            update.cancel();
            self.update = None;
        }
    }

    fn help(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.view = View::Home;
        }
        heading(ui, "Help and logs");
        ui.add_space(4.0);
        let (sending, progress) = {
            let n = self.log_note.lock().unwrap();
            let progress = match n.progress {
                (_, 0) => "Sending...".to_string(),
                (done, all) => format!("Sending {done} of {all}"),
            };
            (n.sending, progress)
        };
        card(ui, |ui| {
            section(ui, "Something not working?");
            muted(
                ui,
                "Tell the makers of ColorMetr what happened. You can add one file with the logs of this PC and of the phone's last session.",
            );
            ui.horizontal(|ui| {
                self.report |= primary(ui, "Report a problem").clicked();
                if ui.button("Copy log").clicked() {
                    ctx.copy_text(store::report());
                    self.log_note.lock().unwrap().text =
                        Some((MUTED, "Log copied. Paste it into your message.".into()));
                }
            });
        });
        ui.add_space(4.0);
        card(ui, |ui| {
            section(ui, "Send the log privately");
            muted(
                ui,
                "For someone who helps you directly. The logs are encrypted, pass through ntfy.sh, and are deleted after about 12 hours. Your helper needs your log code once. Give it only to them.",
            );
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!sending, |ui| {
                    if ui.button(if sending { progress } else { "Send log".into() }).clicked() {
                        self.send_log(&ctx);
                    }
                });
                if ui.button("Copy log code").clicked() {
                    self.log_note.lock().unwrap().text = Some(match store::log_code() {
                        Ok(code) => {
                            ctx.copy_text(code.text());
                            (MUTED, "Log code copied.".into())
                        }
                        Err(e) => (BAD, e),
                    });
                }
            });
        });
        let text = self.log_note.lock().unwrap().text.clone();
        if let Some((color, text)) = text {
            ui.colored_label(color, text);
        }
        ui.add_space(4.0);
        card(ui, |ui| {
            section(ui, "Good to know");
            for tip in [
                "A calibration fits the picture mode it was made in. Calibrate again after changing the mode.",
                "Changing a monitor's brightness does not spoil its calibration.",
                "Displays change slowly, so calibrate again every month or two.",
                "A phone camera is a guide. A colorimeter is more accurate.",
            ] {
                muted(ui, tip);
            }
            muted(ui, format!("Version {}", env!("CARGO_PKG_VERSION")));
        });
    }

    /// Explains what a report contains, then saves the file and opens GitHub.
    /// Nothing is uploaded from here.
    fn report_window(&mut self, ctx: &egui::Context) {
        if !self.report {
            return;
        }
        let window = egui::Modal::new(egui::Id::unique("report"))
            .frame(window_frame())
            .show(ctx, |ui| {
                ui.set_width(480.0);
                title(ui, "Report a problem");
                for (i, (what, how)) in [
                    ("Save the file", "ColorMetr puts both logs in one file and shows it in its folder."),
                    ("Open GitHub", "Your browser opens a new issue. You need a GitHub account."),
                    ("Describe the problem", "Write what happened, drag the file into the text, and submit it."),
                ]
                .into_iter()
                .enumerate()
                {
                    theme::step(ui, i + 1, what, how);
                }
                banner(
                    ui,
                    WARN,
                    "Issues are public, so anyone can read them and the file. It names your monitors, graphics card, phone model and system versions, and has readings and errors. It has no pictures or pairing codes.",
                    |_| (),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if primary(ui, "Save file and open GitHub").clicked() {
                        match store::save_report() {
                            Ok(file) => {
                                log!("report saved, opening GitHub");
                                store::browse(&store::issue());
                                store::show(&file);
                                let text = "Saved. Drag ColorMetr-report.txt from the open folder into the issue.";
                                self.log_note.lock().unwrap().text = Some((GOOD, text.into()));
                            }
                            Err(e) => self.fail(e),
                        }
                        return true;
                    }
                    ui.button("Cancel").clicked()
                })
                .inner
            });
        if window.inner || window.should_close() {
            self.report = false;
        }
    }

    fn send_log(&self, ctx: &egui::Context) {
        let (note, ctx) = (self.log_note.clone(), ctx.clone());
        {
            let mut n = note.lock().unwrap();
            (n.sending, n.progress, n.text) = (true, (0, 0), None);
        }
        std::thread::spawn(move || {
            let logs = log::both();
            let phone = logs.len() > 1;
            let result = store::log_code().and_then(|code| {
                relay::send(&code, &logs, |done, all| {
                    note.lock().unwrap().progress = (done, all);
                    ctx.request_repaint();
                })
            });
            log!("log sent: {result:?}");
            let mut n = note.lock().unwrap();
            n.sending = false;
            n.text = Some(match result {
                Ok(()) => (
                    GOOD,
                    if phone {
                        "Sent this PC's log and the iPhone's last log. They can be read for about 12 hours with your log code."
                    } else {
                        "Sent this PC's log. There is no log from the iPhone yet: it comes over after a calibration."
                    }
                    .into(),
                ),
                Err(e) => (BAD, e),
            });
            ctx.request_repaint();
        });
    }

    fn done(&mut self, ui: &mut egui::Ui) {
        let View::Done { outcome, monitor } = &self.view else {
            return;
        };
        let monitor = monitor.clone();
        theme::tick(ui);
        ui.add_space(4.0);
        heading(ui, &format!("{} is calibrated", monitor.name));
        muted(
            ui,
            "Measured again with the correction on. A phone camera is not a lab instrument, so treat these as a guide.",
        );
        ui.add_space(8.0);
        for w in &outcome.warnings {
            banner(ui, WARN, w, |_| ());
        }
        results(
            ui,
            &outcome.before,
            &outcome.after,
            (outcome.strength, outcome.toned),
            Some(outcome.options),
        );
        rows(ui, |ui| self.controls(ui, &monitor));
        if let Some((c, t)) = &self.message {
            banner(ui, *c, t, |_| ());
        }
        ui.add_space(6.0);
        let (done, compare) = ui
            .horizontal(|ui| (primary(ui, "Done").clicked(), ui.button("Compare").clicked()))
            .inner;
        if compare {
            self.compare = Some(monitor);
        } else if done {
            // With several displays, offer the next one still to do.
            let next = self.monitors.iter().find(|m| !self.saved.contains_key(&m.id));
            if let Some(m) = next {
                self.selected = Some(m.id.clone());
            }
            self.message = Some((MUTED, "Your calibration is saved. The last five are kept.".into()));
            self.view = View::Home;
        }
    }

    /// Puts back whatever the display used before this session.
    fn restore(&mut self) {
        if let View::Session {
            monitor,
            original: Some(o),
            ..
        } = &self.view
            && let Err(e) = self.put(monitor, o, self.saved.get(&monitor.id).and_then(|s| s.wanted_profile()))
        {
            self.fail(e);
        }
    }

    fn session(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let View::Session {
            qr,
            shared,
            monitor,
            original,
            fullscreen,
        } = &mut self.view
        else {
            return;
        };

        let finished = shared.result.lock().unwrap().take();
        if let Some(result) = finished {
            let (monitor, original) = (monitor.clone(), original.clone());
            leave_fullscreen(&ctx);
            // The measurement may have changed the profile.
            self.profile_changed.set(Some(Instant::now()));
            match result {
                Ok(outcome) => {
                    self.keep(&monitor, &outcome, original);
                    if self.auto_compare {
                        self.compare = Some(monitor.clone());
                    }
                    self.view = View::Done { outcome, monitor };
                }
                Err(e) => {
                    self.restore();
                    self.view = View::Home;
                    self.fail(e);
                }
            }
            self.ticket = None;
            ctx.request_repaint();
            return;
        }

        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let stage = shared.stage.lock().unwrap().clone();
        let Some(stage) = stage else {
            let stop = pairing_page(ui, qr, &format!("Calibrate {}", monitor.name)) || esc;
            if stop {
                shared.cancel.store(true, Ordering::Relaxed);
            }
            return;
        };

        if esc {
            shared.cancel.store(true, Ordering::Relaxed);
        }
        if !*fullscreen {
            *fullscreen = true;
            ctx.send_viewport_cmd(Cmd::Fullscreen(true));
            ctx.send_viewport_cmd(Cmd::WindowLevel(egui::WindowLevel::AlwaysOnTop));
            ctx.send_viewport_cmd(Cmd::CursorVisible(false));
            ctx.send_viewport_cmd(Cmd::Focus);
        }

        let area = ui.max_rect();
        let patch = draw_patch(ui, shared, &mut self.ticket);
        let below = egui::Rect::from_min_max(egui::pos2(area.left(), patch.bottom() + 12.0), area.max);
        if shared.lost.load(Ordering::Relaxed) {
            note(ui, below, LOST);
        } else if stage == Stage::Moved {
            note(ui, below, MOVED);
        } else if let Stage::Aligning { device } = &stage {
            target_rings(ui, patch);
            let text = format!(
                "Connected to {device}. Rest the phone facing the circles, then press Start on it.  Esc cancels."
            );
            note(ui, below, &text);
        }
        ctx.request_repaint();
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if std::mem::take(&mut self.start) {
            let ctx = ui.ctx().clone();
            self.start(&ctx, frame);
        }
        if std::mem::take(&mut self.auto_match) {
            let ctx = ui.ctx().clone();
            self.start_match(&ctx, frame);
        }
        if let Some(m) = self.compare.take() {
            let ctx = ui.ctx().clone();
            self.open_compare(&ctx, frame, m);
        }
        self.repair(&ui.ctx().clone());
        match self.view {
            View::Compare { .. } => self.comparison(ui),
            View::Session { .. } => self.session(ui),
            View::Match { .. } => self.matching(ui, frame),
            View::Matched { .. } => _ = padded(ui, true, |ui| self.matched(ui)),
            View::Home => {
                self.sidebar(ui);
                let spare = padded(ui, false, |ui| self.home(ui, frame));
                let high = (self.picture_high + spare).clamp(PICTURE.0, PICTURE.1);
                if !self.brightness_page && (high - self.picture_high).abs() > 0.5 {
                    self.picture_high = high;
                    ui.ctx().request_repaint();
                }
                self.settings_window(ui.ctx());
                self.history_window(ui.ctx());
                self.update_window(ui.ctx());
            }
            View::Help => {
                self.sidebar(ui);
                padded(ui, false, |ui| self.help(ui));
                self.report_window(ui.ctx());
                self.update_window(ui.ctx());
            }
            View::Done { .. } => _ = padded(ui, true, |ui| self.done(ui)),
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let View::Session { shared, .. } = &self.view {
            shared.cancel.store(true, Ordering::Relaxed);
        }
        if let View::Match { shared, .. } = &self.view {
            shared.cancel.store(true, Ordering::Relaxed);
            // Give the other thread time to put the brightness back.
            let start = Instant::now();
            while shared.matched.lock().unwrap().is_none() && start.elapsed() < Duration::from_secs(8) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        // Closing half-way must not leave the test state on the display.
        self.restore();
        if let View::Compare { monitor, .. } = &self.view {
            let m = monitor.clone();
            self.sync(&m);
        }
        if self.profile_changed.get().is_some() && !self.demo {
            std::thread::sleep(Duration::from_millis(1500));
            store::repair(&self.monitors, &self.saved, None);
        }
    }
}

/// A page that scrolls if it must. Returns how much height is left over, which
/// is negative if it does not fit. A page of its own stays in the middle.
fn padded(ui: &mut egui::Ui, alone: bool, add: impl FnOnce(&mut egui::Ui)) -> f32 {
    let fill = ui.visuals().panel_fill;
    // The scroll bar has the margin on the right to itself.
    let margin = egui::Margin {
        left: 24,
        right: 8,
        top: 22,
        bottom: 16,
    };
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(fill).inner_margin(margin))
        .show(ui, |ui| {
            let out = egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let room = ui.available_width() - 16.0;
                let width = room.min(if alone { 720.0 } else { 960.0 });
                let side = if alone { (room - width) / 2.0 } else { 0.0 };
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(side);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.set_width(width);
                        add(ui)
                    });
                });
            });
            out.inner_rect.height() - out.content_size.y
        })
        .inner
}

fn strength_text(primary: usize, strength: f64, toned: Option<f64>) -> String {
    let verdict = match strength {
        s if s > 1.15 => "stronger",
        s if s < 0.85 => "weaker",
        _ => "close",
    };
    let name = ["Red", "Green", "Blue"][primary];
    if let Some(t) = toned {
        return format!("{name} {:.0}%, was {:.0}%", t * 100.0, strength * 100.0);
    }
    format!("{name} {:.0}%, {verdict}", strength * 100.0)
}

/// Before and after in large figures.
fn results(
    ui: &mut egui::Ui,
    before: &Quality,
    after: &Quality,
    (strength, toned): (Option<[f64; 3]>, Option<[f64; 3]>),
    options: Option<Options>,
) {
    let percent = |x: f64| format!("{x:.1}%");
    let kelvin = |q: &Quality| {
        q.white_cct
            .map_or("unknown".into(), |k| format!("{:.0}K", (k / 50.0).round() * 50.0))
    };
    ui.columns(3, |c| {
        for (ui, (name, was, now)) in c.iter_mut().zip([
            ("Colour cast", percent(before.tint_error), percent(after.tint_error)),
            ("Curve error", percent(before.tone_error), percent(after.tone_error)),
            ("White, about", kelvin(before), kelvin(after)),
        ]) {
            tile(ui, |ui| {
                let narrow = ui.available_width() < 165.0;
                muted(ui, name);
                let figures = |ui: &mut egui::Ui| {
                    ui.label(RichText::new(now).font(theme::strong(26.0)));
                    muted(ui, format!("was {was}"));
                };
                if narrow {
                    ui.vertical(figures);
                } else {
                    ui.horizontal(figures);
                }
            });
        }
    });
    if let Some(s) = strength {
        let colours = options.unwrap_or_default().colours;
        let aim = colours.strength();
        tile(ui, |ui| {
            muted(ui, format!("Strength compared with {}", colours.name()));
            ui.add_space(4.0);
            ui.columns(3, |c| {
                for (i, ui) in c.iter_mut().enumerate() {
                    let (s, toned) = (s[i] / aim[i], toned.map(|t| t[i] / aim[i]));
                    ui.label(RichText::new(strength_text(i, s, toned)).size(13.0));
                    ui.add_space(3.0);
                    strength_bar(ui, i, toned.unwrap_or(s));
                }
            });
        });
    }
}

/// A small card for figures.
fn tile(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::CARD)
        .corner_radius(14)
        .inner_margin(egui::Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 3.0;
            // Rows are as high as buttons otherwise.
            ui.spacing_mut().interact_size.y = 0.0;
            add(ui)
        });
}

/// From half to one and a half times the strength, with a mark where it should be.
fn strength_bar(ui: &mut egui::Ui, primary: usize, strength: f64) {
    let width = (ui.available_width() - 12.0).max(20.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 10.0), Sense::hover());
    let bar = egui::Rect::from_center_size(rect.center(), vec2(width, 6.0));
    let colour = [
        Color32::from_rgb(232, 90, 84),
        Color32::from_rgb(84, 190, 110),
        Color32::from_rgb(84, 136, 244),
    ][primary];
    let p = ui.painter();
    p.rect_filled(bar, 3.0, Color32::from_gray(52));
    let part = ((strength - 0.5).clamp(0.04, 1.0)) as f32;
    p.rect_filled(egui::Rect::from_min_size(bar.min, vec2(width * part, 6.0)), 3.0, colour);
    p.vline(rect.center().x, rect.y_range(), Stroke::new(2.0, TEXT));
}

/// Part of a picture that fills `space` without stretching it.
fn cover(picture: Vec2, space: Vec2) -> egui::Rect {
    let (a, b) = (picture.x / picture.y, space.x / space.y);
    let part = if b > a { vec2(1.0, a / b) } else { vec2(b / a, 1.0) };
    egui::Rect::from_center_size(pos2(0.5, 0.5), part)
}

fn title(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(theme::strong(19.0)));
}

fn close(ui: &mut egui::Ui) -> bool {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.button("Close").clicked()
    })
    .inner
}

fn icon(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let i = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon-256.png")).ok()?;
    let size = [i.width as usize, i.height as usize];
    let picture = egui::ColorImage::from_rgba_unmultiplied(size, &i.rgba);
    let options = egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
    Some(ctx.load_texture("icon", picture, options))
}

fn leave_fullscreen(ctx: &egui::Context) {
    ctx.send_viewport_cmd(Cmd::Fullscreen(false));
    ctx.send_viewport_cmd(Cmd::WindowLevel(egui::WindowLevel::Normal));
    ctx.send_viewport_cmd(Cmd::CursorVisible(true));
}

/// The code to scan. Returns true when the user cancels.
fn pairing_page(ui: &mut egui::Ui, qr: &egui::TextureHandle, what: &str) -> bool {
    let mut stop = false;
    padded(ui, true, |ui| {
        ui.add_space(12.0);
        heading(ui, what);
        muted(ui, "You need the ColorMetr app on your iPhone, on the same Wi-Fi.");
        ui.add_space(12.0);
        ui.horizontal_top(|ui| {
            ui.add(egui::Image::new((qr.id(), Vec2::splat(300.0))).corner_radius(16));
            ui.add_space(20.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 14.0;
                theme::step(ui, 1, "Prepare the screen", "Turn off HDR, Night light and automatic brightness. Let the monitor warm up for 20 minutes and dim the room.");
                theme::step(ui, 2, "Scan this code", "Open ColorMetr on your iPhone and point it here.");
                theme::step(ui, 3, "Rest the phone", "Find something to rest it on, 25 to 35 cm from the screen.");
            });
        });
        ui.add_space(12.0);
        banner(
            ui,
            MUTED,
            "Phone does not connect? Put both devices on the same Wi-Fi, and allow ColorMetr on private networks if Windows asks.",
            |_| (),
        );
        ui.add_space(8.0);
        stop = ui.button("Cancel").clicked();
    });
    stop
}

/// Draws the current test patch and reports it once it has been on screen.
fn draw_patch(ui: &egui::Ui, shared: &Shared, last: &mut Option<u64>) -> egui::Rect {
    let ([r, g, b], ticket) = shared.patch();
    let area = ui.max_rect();
    ui.painter().rect_filled(area, 0.0, Color32::BLACK);
    // A patch on black instead of a full white screen keeps OLED power limiting out of the readings.
    let patch = egui::Rect::from_center_size(area.center(), Vec2::splat(area.height().min(area.width()) * 0.6));
    ui.painter().rect_filled(patch, 0.0, Color32::from_rgb(r, g, b));
    if *last == Some(ticket) {
        shared.drawn(ticket);
    }
    *last = Some(ticket);
    patch
}

fn target_rings(ui: &egui::Ui, patch: egui::Rect) {
    for r in [18.0, 60.0] {
        let line = egui::Stroke::new(2.0, Color32::from_gray(120));
        ui.painter().circle_stroke(patch.center(), r, line);
    }
}

fn note(ui: &egui::Ui, below: egui::Rect, text: &str) {
    ui.painter().text(
        egui::pos2(below.center().x, below.top() + below.height() * 0.35),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(19.0),
        Color32::from_gray(190),
    );
}

/// Live reading for a monitor the PC cannot turn down itself.
fn by_hand(ui: &mut egui::Ui, below: egui::Rect, difference: f64, why: &str) -> Option<Choice> {
    let percent = (difference.abs() * 100.0).round();
    let (color, text) = match difference {
        d if d.abs() <= TOLERANCE => (GOOD, "It matches. Leave it like this.".to_string()),
        d if d > 0.0 => (WARN, format!("{percent:.0}% too bright")),
        _ => (WARN, format!("{percent:.0}% too dark")),
    };
    let mut choice = None;
    ui.scope_builder(egui::UiBuilder::new().max_rect(below), |ui| {
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(RichText::new(text).size(30.0).strong().color(color));
            ui.colored_label(MUTED, why);
            ui.colored_label(
                MUTED,
                "Use the monitor's own brightness buttons, and close its menu if it covers the white square. If it cannot go further, use it as it is.",
            );
            let width = if difference > 0.0 { 310.0 } else { 100.0 };
            ui.allocate_ui(vec2(width, 40.0), |ui| {
                ui.horizontal(|ui| {
                    let hint = format!(
                        "Costs some contrast. Never dims the signal below {:.0}%.",
                        MIN_DIM * 100.0
                    );
                    // Software can only take light away.
                    if difference > 0.0 && ui.button("Dim in software instead").on_hover_text(hint).clicked() {
                        choice = Some(Choice::Software);
                    }
                    if ui.button("Use as it is").clicked() {
                        choice = Some(Choice::Accept);
                    }
                });
            });
        });
    });
    choice
}

fn qr_texture(ctx: &egui::Context, pairing: &Pairing) -> Result<egui::TextureHandle, String> {
    let uri = pairing.to_uri();
    // Lets a development build be paired with a simulator that has no camera.
    #[cfg(debug_assertions)]
    println!("{uri}");
    let code = qrcode::QrCode::new(uri).map_err(|e| e.to_string())?;
    let (n, quiet) = (code.width(), 4);
    let size = n + 2 * quiet;
    let mut gray = vec![255u8; size * size];
    for (i, c) in code.to_colors().into_iter().enumerate() {
        if c == qrcode::Color::Dark {
            gray[(i / n + quiet) * size + i % n + quiet] = 0;
        }
    }
    let image = egui::ColorImage::from_gray([size, size], &gray);
    Ok(ctx.load_texture("pairing", image, egui::TextureOptions::NEAREST))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    /// Counts the memory in use, for the test that repeats everything.
    struct Counting;
    static IN_USE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    // SAFETY: hands everything on to the system's allocator.
    unsafe impl std::alloc::GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
            IN_USE.fetch_add(l.size() as isize, std::sync::atomic::Ordering::Relaxed);
            unsafe { std::alloc::System.alloc(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
            IN_USE.fetch_sub(l.size() as isize, std::sync::atomic::Ordering::Relaxed);
            unsafe { std::alloc::System.dealloc(p, l) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    fn in_use() -> isize {
        IN_USE.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Alone, because the other tests use memory too:
    /// `cargo test -p colormetr-desktop need_no_more_memory -- --ignored`
    #[test]
    #[ignore]
    fn repeated_windows_need_no_more_memory() {
        let mut h = Harness::builder()
            .with_size(vec2(1040.0, 820.0))
            .build_eframe(|cc| App::new(&cc.egui_ctx, true, false));
        h.run_steps(3);
        let m = h.state().monitors[0].clone();
        for x in [0.95, 0.9] {
            let outcome = Outcome {
                ramp: Ramp::identity().dimmed(x),
                before: quality(2.7),
                after: quality(0.4),
                warnings: vec![],
                strength: None,
                profile: Some(Profile::srgb(None)),
                toned: None,
                options: Options::default(),
            };
            h.state_mut().keep(&m, &outcome, None);
        }
        let mut after = vec![];
        for _ in 0..10 {
            for _ in 0..4 {
                for page in ["Settings", "Compare"] {
                    h.run_steps(4);
                    h.get_by_label(page).click();
                    h.run_steps(10);
                    h.get_by_label("Close").click();
                    h.run_steps(4);
                }
                h.get_by_label("Match brightness").click();
                h.run_steps(6);
                h.state_mut().brightness_page = false;
                h.run_steps(100);
            }
            after.push(in_use());
        }
        println!("bytes in use after every 4 rounds: {after:?}");
        assert!(after[9] - after[3] < 200_000);
    }

    fn quality(error: f64) -> Quality {
        Quality {
            tone_error: error,
            tint_error: error,
            white_cct: Some(6000.0),
        }
    }

    /// Set COLORMETR_SHOTS to a folder to get pictures of each screen.
    fn shot(h: &mut Harness<'_, App>, name: &str) {
        if let Some(dir) = std::env::var_os("COLORMETR_SHOTS") {
            h.render().unwrap().save(std::path::Path::new(&dir).join(name)).unwrap();
        }
    }

    #[test]
    fn updates_wait_for_the_button() {
        let _shared = screen::TESTS.read().unwrap();
        let mut b = Harness::builder().with_size(vec2(860.0, 800.0));
        if std::env::var_os("COLORMETR_SHOTS").is_some() {
            b = b.wgpu();
        }
        let mut h = b.build_eframe(|cc| App::new(&cc.egui_ctx, true, false));
        h.run_steps(3);
        // The demo changes nothing, so it does not offer updates.
        assert!(h.query_by_label("Check for updates").is_none());
        h.state_mut().demo = false;
        h.run_steps(2);
        assert!(h.query_by_label("Check for updates").is_some());
        let r = update::tests::sample();
        for (state, label, shot_name) in [
            (Up::Found(r.clone()), "Update", "update-found.png"),
            (Up::Loading(r, 0.4), "Cancel", "update-loading.png"),
            (Up::Current, "Close", "update-current.png"),
            (
                Up::Failed("Could not reach GitHub.".into()),
                "Try again",
                "update-failed.png",
            ),
        ] {
            h.state_mut().update = Some(Update::with(state.clone()));
            h.run_steps(12);
            assert!(h.query_by_label(label).is_some(), "{label}");
            // Nothing moves on by itself.
            assert_eq!(h.state().update.as_ref().unwrap().state(), state);
            shot(&mut h, shot_name);
        }
        h.get_by_label("Close").click();
        h.run_steps(3);
        assert!(h.state().update.is_none());
        h.state_mut().demo = true;
    }

    #[test]
    #[cfg(not(windows))]
    fn a_correction_returns_after_a_windows_setting_was_in_the_way() {
        let _alone = screen::TESTS.write().unwrap();
        let mut b = Harness::builder().with_size(vec2(860.0, 800.0));
        if std::env::var_os("COLORMETR_SHOTS").is_some() {
            b = b.wgpu();
        }
        // Not the demo, because that changes nothing. The display is a stand-in.
        let mut h = b.build_eframe(|cc| App::new(&cc.egui_ctx, false, false));
        h.state_mut().saved.clear();
        h.run_steps(3);
        let m = h.state().monitors[0].clone();
        let mut ramp = Ramp::identity();
        ramp.0[0].iter_mut().for_each(|x| *x = (*x as f64 * 0.85) as u16);
        let p = Profile::srgb(Some([[0.9, 0.1, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]));
        let s = store::combine(None, (ramp.clone(), Some(p.clone())), None, true);
        h.state_mut().saved.insert(m.id.clone(), s);
        h.state_mut().selected = Some(m.id.clone());
        h.state_mut().sync(&m);
        h.run_steps(2);
        let wait = |h: &mut Harness<'_, App>, what: &dyn Fn(&App) -> bool| {
            let start = Instant::now();
            while !what(h.state()) {
                assert!(start.elapsed() < Duration::from_secs(15), "took too long");
                std::thread::sleep(Duration::from_millis(50));
                h.run_steps(1);
            }
        };
        let name = "Automatically manage color for apps";
        h.get_by_label(name).click();
        h.run_steps(2);
        wait(&mut h, &|a| a.monitors[0].managed && a.switching.is_none());
        h.run_steps(2);
        shot(&mut h, "managed.png");
        // Off again, and Windows refuses the profile twice before it works.
        *screen::BUSY.lock().unwrap() = 2;
        h.get_by_label(name).click();
        h.run_steps(2);
        wait(&mut h, &|a| {
            !a.monitors[0].hdr && a.live.get(&a.monitors[0].id) == Some(&Live::On)
        });
        assert!(m.has_profile(Some(&p)) && m.ramp().unwrap() == ramp);
        assert!(h.state().message.is_none(), "nothing to complain about");
        // After HDR the table is not neutral at first but something else.
        h.get_by_label("HDR").click();
        h.run_steps(2);
        wait(&mut h, &|a| a.monitors[0].hdr && a.switching.is_none());
        h.run_steps(2);
        h.state().profile_changed.set(None);
        h.get_by_label("HDR").click();
        h.run_steps(1);
        wait(&mut h, &|a| a.switching.is_some() || !a.monitors[0].hdr);
        let odd = ramp.dimmed(0.7);
        m.set_ramp(&odd).unwrap();
        wait(&mut h, &|a| {
            !a.monitors[0].hdr && a.pending.get(&a.monitors[0].id).is_some_and(|n| *n < 5)
        });
        m.set_ramp(&Ramp::identity()).unwrap();
        wait(&mut h, &|a| a.live.get(&a.monitors[0].id) == Some(&Live::On));
        assert!(m.has_profile(Some(&p)) && m.ramp().unwrap() == ramp);
        // If it never works, the user is told.
        *screen::BUSY.lock().unwrap() = 1000;
        h.get_by_label("Colour correction").click();
        h.run_steps(2);
        h.get_by_label("Colour correction").click();
        wait(&mut h, &|a| a.message.is_some());
        assert!(h.state().pending.is_empty());
        *screen::BUSY.lock().unwrap() = 0;
        h.state_mut().saved.clear();
        h.state_mut().remember();
        m.set_profile(None).unwrap();
        m.set_ramp(&Ramp::identity()).unwrap();
    }

    #[test]
    fn a_calibration_can_be_compared_and_switched_at_any_time() {
        let _shared = screen::TESTS.read().unwrap();
        let mut b = Harness::builder().with_size(vec2(860.0, 800.0));
        if std::env::var_os("COLORMETR_SHOTS").is_some() {
            b = b.wgpu();
        }
        let mut h = b.build_eframe(|cc| App::new(&cc.egui_ctx, true, false));
        h.run_steps(3);
        let m = h.state().monitors[0].clone();
        let mut ramp = Ramp::identity();
        ramp.0[0].iter_mut().for_each(|x| *x = (*x as f64 * 0.85) as u16);
        let outcome = Outcome {
            ramp: ramp.clone(),
            before: quality(3.0),
            after: quality(0.5),
            warnings: vec![],
            strength: Some([0.94, 1.24, 0.80]),
            profile: Some(Profile::srgb(None)),
            toned: None,
            options: Options::default(),
        };
        let app = h.state_mut();
        let mac = Outcome {
            ramp: Ramp::identity().dimmed(0.97),
            after: quality(0.3),
            options: Options {
                colours: Colours::P3,
                ..Options::default()
            },
            profile: Some(Profile::srgb(Some([[0.9, 0.1, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]))),
            ..outcome.clone()
        };
        app.keep(&m, &mac, None);
        // In the same second otherwise.
        app.saved.get_mut(&m.id).unwrap().result.as_mut().unwrap().time -= 3 * 3600;
        app.keep(&m, &outcome, None);
        app.selected = Some(m.id.clone());
        app.view = View::Done {
            outcome,
            monitor: m.clone(),
        };
        h.run_steps(3);
        shot(&mut h, "done.png");

        h.get_by_label("Compare").click();
        h.run_steps(3);
        assert!(matches!(h.state().view, View::Compare { .. }));
        h.set_size(vec2(1600.0, 900.0));
        h.run_steps(3);
        shot(&mut h, "picture.png");
        h.get_by_label("Colours").click();
        h.run_steps(3);
        shot(&mut h, "colours.png");
        // Space shows "before"; it must not press the button clicked last.
        h.key_down(egui::Key::Space);
        h.run_steps(2);
        shot(&mut h, "before.png");
        h.key_up(egui::Key::Space);
        h.run_steps(2);
        assert!(matches!(h.state().view, View::Compare { .. }));
        // Any two can be compared.
        let sides = |h: &Harness<'_, App>| match &h.state().view {
            View::Compare { picture, .. } => picture.sides,
            _ => unreachable!(),
        };
        h.get_by_label("Picture").click();
        assert_eq!(sides(&h), [0, 1], "uncorrected and in use");
        h.get_all_by_role(egui::accesskit::Role::ComboBox)
            .next()
            .unwrap()
            .click();
        h.run_steps(4);
        shot(&mut h, "compare-list.png");
        // Esc closes only the list.
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        h.get_all_by_role(egui::accesskit::Role::ComboBox)
            .next()
            .unwrap()
            .click();
        h.run_steps(4);
        h.get_by_label_contains("Mac colours (P3)\n").click();
        h.run_steps(4);
        assert_eq!(sides(&h), [2, 1]);
        let View::Compare { picture, .. } = &h.state().view else {
            unreachable!()
        };
        let text = picture.describe();
        assert!(
            text.starts_with("left Mac colours (P3) (3 h ") && text.contains(", right sRGB - in use ("),
            "{text}"
        );
        shot(&mut h, "compare-two.png");
        h.set_size(vec2(1080.0, 900.0));
        h.run_steps(3);
        shot(&mut h, "compare-narrow.png");
        h.get_by_label("Close").click();
        h.run_steps(3);
        assert!(matches!(h.state().view, View::Done { .. }));

        h.set_size(vec2(860.0, 800.0));
        h.run_steps(2);
        h.get_by_label("Done").click();
        h.run_steps(3);
        h.state_mut().selected = Some(m.id.clone());
        h.run_steps(3);
        h.get_by_label("Colour correction").click();
        h.run_steps(3);
        shot(&mut h, "home-off.png");
        assert!(!h.state().saved[&m.id].on);
        assert_eq!(h.state().saved[&m.id].ramp, ramp);
        h.get_by_label("Colour correction").click();
        h.run_steps(3);
        shot(&mut h, "home-on.png");
        assert!(h.state().saved[&m.id].on);
        // Switching takes the settings along, so nothing asks to calibrate again.
        h.get_by_label("Saved calibrations (2)").click();
        h.run_steps(12);
        shot(&mut h, "history.png");
        h.get_by_label("Use number 2").click();
        h.run_steps(3);
        assert_eq!(h.state().saved[&m.id].ramp, mac.ramp);
        assert_eq!(h.state().options(&m).colours, Colours::P3);
        h.get_by_label("Use number 1").click();
        h.run_steps(3);
        assert_eq!(
            (&h.state().saved[&m.id].ramp, h.state().options(&m)),
            (&ramp, Options::default())
        );
        assert!(h.query_by_label_contains("settings have changed").is_none());
        // Choosing the settings of a saved one says that it is there.
        h.state_mut().choices.insert(m.id.clone(), mac.options);
        h.get_by_label("Close").click();
        h.run_steps(3);
        assert!(!h.state().history);
        h.get_by_label("This monitor's settings have changed. One of the saved calibrations fits them.");
        shot(&mut h, "home-saved.png");
    }

    #[test]
    fn matching_runs_from_the_button_to_the_result() {
        let _shared = screen::TESTS.read().unwrap();
        let shots = std::env::var_os("COLORMETR_SHOTS").is_some();
        let mut b = Harness::builder().with_size(vec2(860.0, 800.0));
        if shots {
            b = b.wgpu();
        }
        let mut h = b.build_eframe(|cc| App::new(&cc.egui_ctx, true, false));
        h.run_steps(3);
        shot(&mut h, "match-home.png");
        h.get_by_label("Match brightness").click();
        h.run_steps(3);
        shot(&mut h, "match-page.png");
        h.get_by_label("Start matching").click();
        let start = Instant::now();
        let (mut aim, mut hand) = (false, false);
        while !matches!(h.state().view, View::Matched { .. }) {
            assert!(start.elapsed() < Duration::from_secs(90), "{:?}", h.state().message);
            let failed = matches!(h.state().view, View::Home) && start.elapsed().as_secs() >= 1;
            assert!(!failed, "{:?}", h.state().message);
            h.run_steps(1);
            let stage = match &h.state().view {
                View::Match { shared, mover, .. } if mover.step == 0 => shared.matching.lock().unwrap().clone(),
                _ => None,
            };
            match stage {
                Some(MatchStage::Aim { .. }) if !aim => {
                    aim = true;
                    h.run_steps(1);
                    shot(&mut h, "match-aim.png");
                }
                Some(MatchStage::ByHand { difference, .. }) if !hand && difference.abs() > 0.05 => {
                    hand = true;
                    h.run_steps(1);
                    shot(&mut h, "match-hand.png");
                    h.get_by_label("Use as it is");
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(aim && hand);
        h.run_steps(2);
        shot(&mut h, "match-done.png");
        let View::Matched { results, .. } = &h.state().view else {
            unreachable!()
        };
        assert!(results.iter().all(|r| r.after.abs() < 0.05), "{results:?}");
        assert!(results[1].brightness.is_some_and(|(was, now)| now > was));
        assert!(results[2].brightness.is_none());
        h.get_by_label("Done").click();
        h.run_steps(3);
        assert!(matches!(h.state().view, View::Home));
    }

    /// Draws `docs/windows.png` and `docs/brightness.png`:
    /// `COLORMETR_SHOTS=docs cargo test -p colormetr-desktop readme -- --ignored`
    #[test]
    #[ignore = "only for new pictures"]
    fn pictures_for_the_readme() {
        let _alone = screen::TESTS.write().unwrap();
        let mut h = Harness::builder()
            .with_size(vec2(860.0, 800.0))
            .with_pixels_per_point(2.0)
            .wgpu()
            .build_eframe(|cc| App::new(&cc.egui_ctx, true, false));
        h.run_steps(3);
        std::thread::sleep(Duration::from_millis(300));
        h.run_steps(3);
        let q = |tone_error, tint_error, white| Quality {
            tone_error,
            tint_error,
            white_cct: Some(white),
        };
        for (i, name) in ["Main monitor", "Second monitor"].into_iter().enumerate() {
            h.state_mut().monitors[i].name = name.into();
        }
        let all = h.state().monitors.clone();
        // What a real monitor measured.
        let outcome = Outcome {
            ramp: Ramp::identity().dimmed(0.95),
            before: q(0.8, 1.6, 6180.0),
            after: q(0.1, 0.1, 6480.0),
            warnings: vec![],
            strength: Some([1.18, 1.21, 1.13]),
            profile: Some(Profile::srgb(None)),
            toned: Some([0.99, 0.98, 1.0]),
            options: Options::default(),
        };
        for m in &all {
            h.state_mut().keep(m, &outcome, None);
        }
        h.state_mut().selected = Some(all[0].id.clone());
        h.run_steps(8);
        shot(&mut h, "windows.png");
        let same = |index, before, brightness| Matched {
            index,
            before,
            after: 0.0,
            brightness,
            dim: None,
        };
        h.state_mut().view = View::Matched {
            monitors: all.clone(),
            results: vec![same(0, 0.0, None), same(1, -0.27, Some((50, 78)))],
        };
        h.set_size(vec2(860.0, 440.0));
        h.run_steps(8);
        shot(&mut h, "brightness.png");
    }

    #[test]
    fn main_window_and_restore() {
        let _shared = screen::TESTS.read().unwrap();
        let mut b = Harness::builder().with_size(vec2(860.0, 800.0));
        if std::env::var_os("COLORMETR_SHOTS").is_some() {
            b = b.wgpu();
        }
        let mut h = b.build_eframe(|cc| App::new(&cc.egui_ctx, true, false));
        h.run_steps(3);
        std::thread::sleep(Duration::from_millis(300));
        h.run_steps(3);
        shot(&mut h, "new-first.png");
        let all = h.state().monitors.clone();
        for m in &all {
            let ramp = Ramp::identity().dimmed(0.95);
            let outcome = Outcome {
                ramp,
                before: quality(2.7),
                after: quality(0.4),
                warnings: vec![],
                strength: Some([0.94, 1.24, 0.80]),
                profile: Some(Profile::srgb(None)),
                toned: None,
                options: Options::default(),
            };
            h.state_mut().keep(m, &outcome, None);
        }
        // Matching changed one of them, and Done was pressed long ago.
        let changed = Matched {
            index: 0,
            before: 0.6,
            after: 0.0,
            brightness: Some((50, 25)),
            dim: Some((1.0, 0.9)),
        };
        h.state_mut().note_match(&all, std::slice::from_ref(&changed));
        let again = Matched {
            brightness: Some((25, 20)),
            dim: None,
            ..changed
        };
        h.state_mut().note_match(&all, &[again]);
        h.run_steps(6);
        // All of it fits the window, with room for the taller Windows font.
        assert!(h.state().picture_high >= PICTURE.0 + 45.0, "{}", h.state().picture_high);
        h.get_by_label("Red 94%, close");
        h.get_by_label("Green 124%, stronger");
        h.get_by_label("Blue 80%, weaker");
        shot(&mut h, "new-home.png");
        let r = h
            .state_mut()
            .saved
            .get_mut(&all[0].id)
            .unwrap()
            .result
            .as_mut()
            .unwrap();
        r.toned = Some([0.94, 1.02, 0.80]);
        h.run_steps(2);
        h.get_by_label("Green 102%, was 124%");
        shot(&mut h, "new-toned.png");
        h.set_size(vec2(1040.0, 820.0));
        h.run_steps(6);
        shot(&mut h, "home-default.png");
        // On a small screen the picture shrinks first.
        for (size, name) in [((860.0, 680.0), "small.png"), ((800.0, 560.0), "smallest.png")] {
            h.set_size(size.into());
            h.run_steps(6);
            shot(&mut h, name);
        }
        h.set_size(vec2(860.0, 800.0));
        h.run_steps(6);
        h.get_by_label("Match brightness").click();
        h.run_steps(3);
        h.get_by_label("Restore old brightness").scroll_to_me();
        h.run_steps(12);
        shot(&mut h, "new-scrolled.png");
        h.get_by_label("Restore old brightness").click();
        h.run_steps(3);
        let s = &h.state().saved[&all[0].id];
        assert_eq!((s.old_brightness, s.dim), (None, 1.0));
        assert_eq!(h.state().backlight.get(&all[0]), Some(Some((50, 100))));
        assert!(h.query_by_label("Restore old brightness").is_none());
        h.state_mut().brightness_page = false;
        h.run_steps(3);
        h.get_by_label("Settings").click();
        h.run_steps(12);
        // The pretend monitor does not say what it can show.
        assert!(h.query_by_label("Mac colours (P3)").is_none());
        h.state_mut().wide.insert(all[0].id.clone(), Some(0.76));
        h.run_steps(2);
        assert!(h.query_by_label("Mac colours (P3)").is_none());
        shot(&mut h, "settings-narrow.png");
        h.state_mut().wide.insert(all[0].id.clone(), Some(0.94));
        h.run_steps(2);
        h.get_by_label("Mac colours (P3)").click();
        h.run_steps(3);
        h.get_by_label("Keep the monitor's own").click();
        h.run_steps(3);
        let o = h.state().options(&all[0]);
        assert_eq!((o.colours, o.white), (Colours::P3, WhiteTarget::Native));
        // The other one keeps its own.
        for other in &all[1..] {
            assert_eq!(h.state().options(other), Options::default());
        }
        shot(&mut h, "new-settings.png");
        h.get_by_label("Close").click();
        h.run_steps(3);
        assert!(!h.state().settings);
        let changed = "This monitor's settings have changed. Calibrate again to use them.";
        h.get_by_label(changed);
        shot(&mut h, "settings-changed.png");
        let done = |h: &mut Harness<'_, App>, options| {
            let r = h
                .state_mut()
                .saved
                .get_mut(&all[0].id)
                .unwrap()
                .result
                .as_mut()
                .unwrap();
            r.options = options;
            h.run_steps(3);
        };
        let now = h.state().options(&all[0]);
        done(&mut h, Some(now));
        assert!(h.query_by_label(changed).is_none());
        h.get_by_label("Strength compared with Display P3");
        // Calibrations of older versions do not say.
        done(&mut h, None);
        assert!(h.query_by_label(changed).is_none());
        h.get_by_label("Help and logs").scroll_to_me();
        h.run_steps(12);
        h.get_by_label("Help and logs").click();
        h.run_steps(3);
        shot(&mut h, "new-help.png");
        h.get_by_label("Report a problem").click();
        h.run_steps(12);
        h.get_by_label("Save file and open GitHub");
        shot(&mut h, "new-report.png");
        h.get_by_label("Cancel").click();
        h.run_steps(3);
        assert!(!h.state().report);
        h.get_by_label(&all[0].name).click();
        h.run_steps(3);
        h.get_by_label("Calibrate again").scroll_to_me();
        h.run_steps(12);
        h.get_by_label("Calibrate again").click();
        h.run_steps(3);
        shot(&mut h, "new-pair.png");
        assert!(matches!(h.state().view, View::Session { .. }));
    }
}
