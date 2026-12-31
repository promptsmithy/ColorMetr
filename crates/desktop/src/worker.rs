//! Background thread that waits for the phone and runs the session.

use crate::screen::Monitor;
use crate::store::Saved;
use colormetr_core::calib::{self, Options, Ramp};
use colormetr_core::handover::LogSink;
use colormetr_core::link::{Link, Pairing};
use colormetr_core::log;
use colormetr_core::matching::{self, Choice, Direction, Displays, MatchStage, Matched};
use colormetr_core::math::{self, Mat3, Vec3};
use colormetr_core::profile::Profile;
use colormetr_core::session::{self, Display, Outcome, Sensor, Stage};
use eframe::egui;
use std::net::{IpAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Time for the panel to finish changing after a patch was drawn.
const SETTLE: Duration = Duration::from_millis(500);
/// Time for Windows to act on a new colour profile.
const PROFILE: Duration = Duration::from_millis(2000);
/// Time for a monitor to reach a new backlight brightness.
const BACKLIGHT: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct Painted {
    patch: [u8; 3],
    wanted: u64,
    done: u64,
}

/// Display wanted, and what came of moving there.
type Place = (Option<usize>, Option<Result<(), String>>);

#[derive(Default)]
pub struct Shared {
    painted: Mutex<Painted>,
    signal: Condvar,
    pub stage: Mutex<Option<Stage>>,
    pub result: Mutex<Option<Result<Outcome, String>>>,
    pub cancel: AtomicBool,
    /// The phone is out of reach and should be back soon.
    pub lost: AtomicBool,
    /// Matching: display the window should be on, and whether it is there.
    place: Mutex<Place>,
    pub matching: Mutex<Option<MatchStage>>,
    pub choice: Mutex<Option<Choice>>,
    pub matched: Mutex<Option<Result<Vec<Matched>, String>>>,
}

impl Shared {
    /// Matching: display the window has to be moved to, if any.
    pub fn wanted_place(&self) -> Option<usize> {
        let p = self.place.lock().unwrap();
        p.0.filter(|_| p.1.is_none())
    }

    pub fn placed(&self, result: Result<(), String>) {
        self.place.lock().unwrap().1 = Some(result);
    }

    /// Has the window draw a patch and waits until it did.
    fn paint(&self, ctx: &egui::Context, rgb: [u8; 3]) -> Result<(), String> {
        let mut p = self.painted.lock().unwrap();
        p.patch = rgb;
        p.wanted += 1;
        let ticket = p.wanted;
        ctx.request_repaint();
        let cancelled = || self.cancel.load(Ordering::Relaxed);
        let (_p, wait) = self
            .signal
            .wait_timeout_while(p, Duration::from_secs(5), |p| p.done < ticket && !cancelled())
            .unwrap();
        if wait.timed_out() {
            return Err("The test patch could not be shown. Keep the ColorMetr window visible.".into());
        }
        Ok(())
    }

    /// Patch to draw this frame, with a ticket for [`Shared::drawn`].
    pub fn patch(&self) -> ([u8; 3], u64) {
        let p = self.painted.lock().unwrap();
        (p.patch, p.wanted)
    }

    /// Called one frame later, when that patch has been handed to the screen.
    pub fn drawn(&self, ticket: u64) {
        self.painted.lock().unwrap().done = ticket;
        self.signal.notify_all();
    }
}

struct Panel {
    shared: Arc<Shared>,
    ctx: egui::Context,
    monitor: Monitor,
    /// Demo mode must not touch the real screen's colours.
    demo: Option<Arc<Mutex<DemoPanel>>>,
}

impl Display for Panel {
    fn show(&mut self, rgb: [u8; 3]) -> Result<(), String> {
        self.shared.paint(&self.ctx, rgb)?;
        if let Some(d) = &self.demo {
            d.lock().unwrap().patch = rgb;
            std::thread::sleep(Duration::from_millis(40));
        } else {
            std::thread::sleep(SETTLE);
        }
        Ok(())
    }

    fn set_ramp(&mut self, ramp: &Ramp) -> Result<(), String> {
        match &self.demo {
            Some(d) => d.lock().unwrap().ramp = ramp.clone(),
            None => {
                let result = self.monitor.set_ramp(ramp);
                // Some drivers accept a table and then ignore it.
                log!(
                    "set colour table: {result:?}, active: {}",
                    self.monitor.ramp().as_ref() == Ok(ramp)
                );
                result?;
            }
        }
        Ok(())
    }

    fn set_profile(&mut self, p: Option<&Profile>) -> Result<(), String> {
        if let Some(d) = &self.demo {
            d.lock().unwrap().mix = p.and_then(|p| p.mix);
            return Ok(());
        }
        if self.monitor.has_profile(p) {
            return Ok(());
        }
        let mut result = self.monitor.set_profile(p);
        for _ in 0..3 {
            if result.is_ok() || self.monitor.hdr {
                break;
            }
            // Windows refuses for a moment after a display setting changed.
            std::thread::sleep(Duration::from_secs(1));
            result = self.monitor.set_profile(p);
        }
        log!(
            "set colour profile ({}): {result:?}",
            if p.is_some() { "on" } else { "off" }
        );
        std::thread::sleep(PROFILE);
        result
    }

    fn own_colours(&self) -> Option<[[f64; 2]; 3]> {
        if self.demo.is_some() {
            return None;
        }
        let colours = self.monitor.edid().and_then(|e| colormetr_core::edid::colours(&e));
        log!("the monitor's own colours and white: {colours:.3?}");
        let [r, g, b, _] = colours?;
        Some([r, g, b])
    }

    fn progress(&mut self, stage: Stage) {
        let moved = stage == Stage::Moved;
        *self.shared.stage.lock().unwrap() = Some(stage);
        self.ctx.request_repaint();
        if moved {
            // White shows whether the phone still points at it.
            let _ = self.shared.paint(&self.ctx, [255; 3]);
            // After 1.5 seconds without an answer the phone would connect again.
            std::thread::sleep(Duration::from_millis(1000));
        }
    }

    fn phone_log(&self) -> Option<LogSink> {
        // The pretend phone has the same log as this app.
        self.demo
            .is_none()
            .then(|| Box::new(|text: String| log::keep_phone(&text)) as LogSink)
    }

    fn cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }
}

/// Addresses the phone could reach us on, home-network ranges first.
fn addresses() -> Vec<IpAddr> {
    let mut v: Vec<IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|i| i.ip())
        .filter(|ip| matches!(ip, IpAddr::V4(a) if !a.is_loopback() && !a.is_link_local() && !a.is_unspecified()))
        .collect();
    v.sort_by_key(|ip| match ip {
        IpAddr::V4(a) => match a.octets() {
            [192, 168, ..] => 0,
            [10, ..] => 1,
            _ => 2,
        },
        _ => 3,
    });
    v.dedup();
    v.truncate(6);
    v
}

fn listen(demo: bool) -> Result<(TcpListener, Pairing), String> {
    let addrs = if demo {
        vec![IpAddr::from([127, 0, 0, 1])]
    } else {
        addresses()
    };
    if addrs.is_empty() {
        return Err("This PC is not connected to a network. Join the same Wi-Fi as your phone.".into());
    }
    let listener = TcpListener::bind(if demo { "127.0.0.1:0" } else { "0.0.0.0:0" })
        .map_err(|e| format!("Could not start listening for the phone: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let pairing = Pairing::generate(addrs, port).map_err(|e| e.to_string())?;
    let hosts: Vec<_> = pairing.addrs.iter().map(log::mask).collect();
    log!(
        "waiting for the phone on {} address(es): {hosts:?}, port {port}",
        hosts.len()
    );
    Ok((listener, pairing))
}

/// The pretend phone for `--demo`.
fn demo_phone(pairing: &Pairing, mut sensor: impl Sensor + Send + 'static) {
    let p = pairing.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        if let Ok(mut link) = Link::connect(&p, &|| false) {
            let begin = || {
                std::thread::sleep(Duration::from_secs(2));
                true
            };
            let _ = session::run_phone(&mut link, &mut sensor, "Demo phone", begin, |_| {}, &|| false);
        }
    });
}

/// Waits for the phone; one phone per code.
fn accept(listener: TcpListener, key: &[u8; 32], shared: &Arc<Shared>, ctx: &egui::Context) -> Result<Link, String> {
    let mut link = Link::accept(&listener, key, &|| shared.cancel.load(Ordering::Relaxed))
        .map_err(|_| "Pairing was cancelled.".to_string())?;
    let (shared, ctx) = (shared.clone(), ctx.clone());
    link.on_lost(move |lost| {
        shared.lost.store(lost, Ordering::Relaxed);
        ctx.request_repaint();
    });
    Ok(link)
}

/// Starts listening and returns what the QR code should say.
pub fn start(
    ctx: egui::Context,
    monitor: Monitor,
    opts: Options,
    demo: bool,
) -> Result<(Pairing, Arc<Shared>), String> {
    let (listener, pairing) = listen(demo)?;
    let shared = Arc::new(Shared::default());

    let demo = demo.then(|| Arc::new(Mutex::new(DemoPanel::default())));
    if let Some(panel) = demo.clone() {
        demo_phone(&pairing, DemoCamera(panel));
    }

    let (key, s) = (pairing.key, shared.clone());
    std::thread::spawn(move || {
        let result = accept(listener, &key, &s, &ctx).and_then(|link| {
            let mut panel = Panel {
                shared: s.clone(),
                ctx: ctx.clone(),
                monitor,
                demo,
            };
            session::run_desktop(link, &mut panel, opts)
        });
        *s.result.lock().unwrap() = Some(result);
        ctx.request_repaint();
    });
    Ok((pairing, shared))
}

/// Starts matching the brightness of these displays.
pub fn start_match(
    ctx: egui::Context,
    displays: Vec<(Monitor, Saved)>,
    direction: Direction,
    demo: bool,
) -> Result<(Pairing, Arc<Shared>), String> {
    let (listener, pairing) = listen(demo)?;
    let shared = Arc::new(Shared::default());
    let demo = demo.then(DemoWall::default);
    if let Some(d) = &demo {
        demo_phone(&pairing, DemoLight(d.light.clone()));
    }
    let (key, s) = (pairing.key, shared.clone());
    std::thread::spawn(move || {
        let result = accept(listener, &key, &s, &ctx).and_then(|link| {
            let mut wall = Wall {
                shared: s.clone(),
                ctx: ctx.clone(),
                displays,
                demo,
            };
            // Compare what the user really sees, even if an app reset the colours.
            for i in 0..wall.count() {
                wall.set_dim(i, wall.dim(i))?;
            }
            matching::run_match(link, &mut wall, direction)
        });
        *s.matched.lock().unwrap() = Some(result);
        ctx.request_repaint();
    });
    Ok((pairing, shared))
}

/// The real displays, or pretend ones for `--demo`.
struct Wall {
    shared: Arc<Shared>,
    ctx: egui::Context,
    displays: Vec<(Monitor, Saved)>,
    demo: Option<DemoWall>,
}

impl Displays for Wall {
    fn count(&self) -> usize {
        self.displays.len()
    }

    fn name(&self, i: usize) -> String {
        self.displays[i].0.name.clone()
    }

    fn select(&mut self, i: usize) -> Result<(), String> {
        *self.shared.place.lock().unwrap() = (Some(i), None);
        for _ in 0..200 {
            self.ctx.request_repaint();
            std::thread::sleep(Duration::from_millis(50));
            if self.cancelled() {
                return Err("Cancelled.".into());
            }
            // Released before painting: the window needs this lock to draw.
            let answer = self.shared.place.lock().unwrap().1.clone();
            if let Some(result) = answer {
                result?;
                if let Some(d) = &mut self.demo {
                    d.current = i;
                    d.shine();
                }
                return self.shared.paint(&self.ctx, [255; 3]);
            }
        }
        Err(format!(
            "The ColorMetr window could not be moved to {}.",
            self.displays[i].0.name
        ))
    }

    fn brightness(&mut self, i: usize) -> Option<(u32, u32)> {
        match &self.demo {
            Some(d) => Some((d.monitors[i].setting, 100)),
            None => {
                let b = self.displays[i].0.brightness();
                log!("{} answers brightness {b:?}", self.displays[i].0.name);
                b
            }
        }
    }

    fn set_brightness(&mut self, i: usize, value: u32) -> Result<(), String> {
        if let Some(d) = &mut self.demo {
            d.monitors[i].setting = value;
            d.shine();
            return Ok(());
        }
        let m = &self.displays[i].0;
        let result = m.set_brightness(value);
        log!("set brightness of {} to {value}: {result:?}", m.name);
        std::thread::sleep(BACKLIGHT);
        result
    }

    fn dim(&self, i: usize) -> f64 {
        self.displays[i].1.dim
    }

    fn set_dim(&mut self, i: usize, value: f64) -> Result<(), String> {
        let (m, saved) = &mut self.displays[i];
        let old = std::mem::replace(&mut saved.dim, value);
        if self.demo.is_some() {
            return Ok(());
        }
        let result = m.set_ramp(&saved.wanted());
        if result.is_err() {
            saved.dim = old;
        }
        std::thread::sleep(SETTLE);
        result
    }

    fn progress(&mut self, stage: MatchStage) {
        if let (Some(d), MatchStage::ByHand { index, difference, .. }) = (&mut self.demo, &stage) {
            // The pretend user presses the monitor's buttons.
            d.monitors[*index].peak *= match *difference {
                d if d > 0.01 => 0.97,
                d if d < -0.01 => 1.03,
                _ => 1.0,
            };
            d.shine();
            std::thread::sleep(Duration::from_millis(400));
        }
        *self.shared.matching.lock().unwrap() = Some(stage);
        self.ctx.request_repaint();
    }

    fn choice(&mut self) -> Option<Choice> {
        self.shared.choice.lock().unwrap().take()
    }

    fn cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    fn phone_log(&self) -> Option<LogSink> {
        // The pretend phone has the same log as this app.
        self.demo
            .is_none()
            .then(|| Box::new(|text: String| log::keep_phone(&text)) as LogSink)
    }
}

struct DemoMonitor {
    peak: f64,
    setting: u32,
    /// Accepts brightness commands but ignores them.
    locked: bool,
}

/// Pretend monitors: a bright one, a dimmer one and a locked one.
struct DemoWall {
    monitors: Vec<DemoMonitor>,
    current: usize,
    light: Arc<Mutex<f64>>,
}

/// Number of pretend monitors in [`DemoWall`].
pub const DEMO_DISPLAYS: usize = 3;

impl Default for DemoWall {
    fn default() -> Self {
        let make = |peak, locked| DemoMonitor {
            peak,
            setting: 80,
            locked,
        };
        DemoWall {
            monitors: vec![make(0.66, false), make(0.60, false), make(0.55, true)],
            current: 0,
            light: Arc::default(),
        }
    }
}

impl DemoWall {
    fn shine(&self) {
        let m = &self.monitors[self.current];
        let setting = if m.locked { 80 } else { m.setting };
        *self.light.lock().unwrap() = m.peak * (0.2 + 0.8 * setting as f64 / 80.0);
    }
}

struct DemoLight(Arc<Mutex<f64>>);

impl Sensor for DemoLight {
    fn prepare(&mut self) -> Result<Option<Mat3>, String> {
        Ok(None)
    }
    fn read(&mut self, _: f64) -> Result<Vec3, String> {
        std::thread::sleep(Duration::from_millis(100));
        Ok([*self.0.lock().unwrap(); 3])
    }
}

/// Pretend monitor with strong colours, a blue cast and uneven gamma, for `--demo`.
struct DemoPanel {
    patch: [u8; 3],
    ramp: Ramp,
    mix: Option<Mat3>,
}

impl Default for DemoPanel {
    fn default() -> Self {
        DemoPanel {
            patch: [0; 3],
            ramp: Ramp::identity(),
            mix: None,
        }
    }
}

struct DemoCamera(Arc<Mutex<DemoPanel>>);

impl Sensor for DemoCamera {
    fn prepare(&mut self) -> Result<Option<Mat3>, String> {
        Ok(Some([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]))
    }
    fn read(&mut self, _: f64) -> Result<Vec3, String> {
        let p = self.0.lock().unwrap();
        let mut v = p.patch.map(|x| x as f64 / 255.0);
        if let Some(m) = &p.mix {
            v = calib::mixed(m, v);
        }
        let v = p.ramp.at(v);
        let lin = [0.86 * v[0].powf(2.45), 0.94 * v[1].powf(2.3), v[2].powf(2.05)];
        Ok(math::mul(
            // Display P3, like many newer monitors.
            &[
                [0.4866, 0.2657, 0.1982],
                [0.2290, 0.6917, 0.0793],
                [0.0, 0.0451, 1.0439],
            ],
            lin,
        )
        .map(|x| x + 0.002))
    }
}
