//! Runs both apps' real session code over a real encrypted socket, with a
//! simulated, badly calibrated display and a noisy simulated camera.

use colormetr_core::calib::{Colours, Curve, Options, Ramp, WhiteTarget, mixed};
use colormetr_core::handover::{LogSink, give_log};
use colormetr_core::link::{Link, Pairing};
use colormetr_core::math::{self, Mat3, Vec3};
use colormetr_core::profile::Profile;
use colormetr_core::session::*;
use std::net::TcpListener;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// sRGB primaries, linear RGB -> XYZ.
const PANEL: Mat3 = [
    [0.4124, 0.3576, 0.1805],
    [0.2126, 0.7152, 0.0722],
    [0.0193, 0.1192, 0.9505],
];
/// XYZ -> camera, in the style of a DNG ColorMatrix.
const CAMERA: Mat3 = [[0.90, -0.32, -0.10], [-0.42, 1.25, 0.18], [-0.05, 0.20, 0.62]];

/// The phone's log in these tests. Long and hard to compress, so it takes
/// several messages.
fn phone_log() -> String {
    let mut x = 1u64;
    let line = |i| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        format!("{i} é {x}\n")
    };
    (0..3000).map(line).collect()
}

/// Display P3 primaries, as on many newer monitors.
const WIDE: Mat3 = [
    [0.4866, 0.2657, 0.1982],
    [0.2290, 0.6917, 0.0793],
    [0.0, 0.0451, 1.0439],
];

#[derive(Clone, Copy, PartialEq)]
enum Card {
    Mixes,
    /// Says yes and does nothing.
    Ignores,
    Refuses,
    /// Uses the matrix the wrong way round, which tints greys.
    Garbles,
}

struct Screen {
    patch: [u8; 3],
    ramp: Ramp,
    gammas: Vec3,
    tint: Vec3,
    ambient: f64,
    drift: f64,
    reads: u32,
    panel: Mat3,
    mix: Option<Mat3>,
    /// What this PC does with a mixing matrix.
    card: Card,
    /// Grey level that reads too dark, and how many times.
    glitch: (u8, u32),
    /// Bumps in the tone curve, too narrow for the first measurement.
    wave: f64,
    /// Colour whose first reading is wrong.
    odd: Option<[u8; 3]>,
    /// Colours the monitor says it has.
    says: Option<[[f64; 2]; 3]>,
    /// What the phone wrongly believes about its camera.
    error: Vec3,
    /// The phone slips before these readings.
    slips: Vec<(u32, Slip)>,
    at: Slip,
    /// Times the user was told about it.
    told: u32,
}

/// How the phone moved, or stands now.
#[derive(Clone, Copy)]
struct Slip {
    /// Degrees, if it can tell.
    tilt: Option<f64>,
    level: f64,
    /// Greys look different from there, as on some panels.
    gamma: f64,
}

impl Screen {
    fn new() -> Self {
        Screen {
            patch: [0; 3],
            ramp: Ramp::identity(),
            gammas: [2.45, 2.3, 2.05],
            tint: [0.88, 0.95, 1.0],
            ambient: 0.004,
            drift: 0.0,
            reads: 0,
            panel: PANEL,
            mix: None,
            card: Card::Mixes,
            glitch: (0, 0),
            wave: 0.0,
            odd: None,
            says: None,
            error: [1.0; 3],
            slips: vec![],
            at: Slip {
                tilt: Some(0.0),
                level: 1.0,
                gamma: 0.0,
            },
            told: 0,
        }
    }
    fn light(&self, c: usize, v: f64) -> f64 {
        let bump = self.wave * (v * std::f64::consts::TAU * 1.5 + c as f64).sin() * v * (1.0 - v);
        // Panels also behave a little differently next to their own correction.
        (v + bump + 0.3 * self.wave * v * (1.0 - v) * (self.ramp.0[c][128] as f64 / 32896.0 - 1.0) * 10.0)
            .max(0.0)
            .powf(self.gammas[c] + self.at.gamma)
    }
    fn xyz(&self) -> Vec3 {
        let mut v = self.patch.map(|x| x as f64 / 255.0);
        if let (Some(m), Card::Mixes | Card::Garbles) = (self.mix, self.card) {
            let turned = std::array::from_fn(|r| std::array::from_fn(|c| m[c][r]));
            v = mixed(if self.card == Card::Garbles { &turned } else { &m }, v);
        }
        let v = self.ramp.at(v);
        let lin = std::array::from_fn(|c| self.tint[c] * self.light(c, v[c]) + self.ambient);
        math::mul(&self.panel, lin)
    }
}

struct Panel(Arc<Mutex<Screen>>, bool, Sender<String>);
impl Display for Panel {
    fn show(&mut self, rgb: [u8; 3]) -> Result<(), String> {
        self.0.lock().unwrap().patch = rgb;
        Ok(())
    }
    fn set_ramp(&mut self, r: &Ramp) -> Result<(), String> {
        assert!(r.is_valid());
        self.0.lock().unwrap().ramp = r.clone();
        Ok(())
    }
    fn set_profile(&mut self, p: Option<&Profile>) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        let mix = p.and_then(|p| p.mix);
        if mix.is_some() && s.card == Card::Refuses {
            return Err("Not on this PC.".into());
        }
        s.mix = mix;
        // Windows may reload the table.
        s.ramp = Ramp::identity();
        Ok(())
    }
    fn own_colours(&self) -> Option<[[f64; 2]; 3]> {
        self.0.lock().unwrap().says
    }
    fn progress(&mut self, stage: Stage) {
        self.0.lock().unwrap().told += (stage == Stage::Moved) as u32;
    }
    fn phone_log(&self) -> Option<LogSink> {
        let to = self.2.clone();
        Some(Box::new(move |log| to.send(log).unwrap()))
    }
    fn cancelled(&self) -> bool {
        self.1
    }
}

struct Camera(Arc<Mutex<Screen>>, Option<Mat3>);
impl Sensor for Camera {
    fn prepare(&mut self) -> Result<Option<Mat3>, String> {
        // Each XYZ part of what the phone believes is a little off.
        let e = self.0.lock().unwrap().error;
        Ok(self.1.map(|m| m.map(|row| std::array::from_fn(|c| row[c] / e[c]))))
    }
    fn read(&mut self, _: f64) -> Result<Vec3, String> {
        let mut s = self.0.lock().unwrap();
        s.reads += 1;
        if let Some(i) = s.slips.iter().position(|(at, _)| *at == s.reads) {
            s.at = s.slips[i].1;
        }
        let mut stale = 1.0;
        if s.glitch.1 > 0 && s.patch == [s.glitch.0; 3] {
            s.glitch.1 -= 1;
            stale = 0.66;
        }
        if s.odd == Some(s.patch) {
            s.odd = None;
            stale = 0.9;
        }
        let level = s.at.level * stale * (1.0 + s.drift * s.reads as f64);
        let noise = 1.0 + 0.004 * ((s.reads * 7919 % 13) as f64 / 6.0 - 1.0);
        Ok(math::mul(&CAMERA, s.xyz()).map(|x| x * 3.7 * level * noise))
    }
    fn gravity(&self) -> Option<Vec3> {
        let s = self.0.lock().unwrap();
        // A real one is never completely still.
        let shake = 0.05 * (s.reads % 3) as f64;
        let a = (s.at.tilt? + shake).to_radians();
        Some([0.1, -a.cos(), a.sin()])
    }
}

fn run(
    screen: Screen,
    white: WhiteTarget,
    matrix: Option<Mat3>,
    cancelled: bool,
) -> (Result<Outcome, String>, Arc<Mutex<Screen>>) {
    let opts = Options {
        colours: Colours::Srgb,
        curve: Curve::Gamma22,
        white,
    };
    run_with(screen, opts, matrix, cancelled)
}

fn run_with(
    screen: Screen,
    opts: Options,
    matrix: Option<Mat3>,
    cancelled: bool,
) -> (Result<Outcome, String>, Arc<Mutex<Screen>>) {
    let screen = Arc::new(Mutex::new(screen));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let p = Pairing::generate(vec!["127.0.0.1".parse().unwrap()], l.local_addr().unwrap().port()).unwrap();
    let mut cam = Camera(screen.clone(), matrix);
    let q = p.clone();
    let phone = std::thread::spawn(move || {
        let mut link = Link::connect(&q, &|| false).unwrap();
        let result = run_phone(&mut link, &mut cam, "Test", || true, |_| {}, &|| false);
        give_log(&mut link, &phone_log());
        result
    });
    let link = Link::accept(&l, &p.key, &|| false).unwrap();
    let (to, log) = channel();
    let out = run_desktop(link, &mut Panel(screen.clone(), cancelled, to), opts);
    // Also comes after a failure, but not if the PC gave up before the phone answered.
    let log = log.recv_timeout(Duration::from_secs(10)).ok();
    assert!(log == (!cancelled).then(phone_log));
    assert_eq!(phone.join().unwrap().is_ok(), out.is_ok());
    (out, screen)
}

#[test]
fn corrects_gamma_tint_and_white_point() {
    let (out, screen) = run(Screen::new(), WhiteTarget::D65, Some(CAMERA), false);
    let o = out.unwrap();
    println!("before {:?}\nafter  {:?}", o.before, o.after);
    assert!(o.warnings.is_empty(), "{:?}", o.warnings);
    assert!(o.before.total() > 2.5 && o.after.total() < 1.0);
    assert!((o.after.white_cct.unwrap() - 6504.0).abs() < 150.0);
    // The simulated panel has exactly the colours of sRGB.
    let strength = o.strength.unwrap();
    assert!(strength.iter().all(|s| (s - 1.0).abs() < 0.03), "{strength:?}");
    let p = o.profile.unwrap();
    assert!(p.mix.is_none(), "nothing to tone down");
    assert!(p.primaries.is_none(), "close to sRGB");
    assert!(
        (0..3).all(|i| (p.white[i] / p.white[1] - math::D65[i]).abs() < 0.02),
        "{:?}",
        p.white
    );
    // Check against the simulated panel's truth, not just our own score.
    let mut s = screen.lock().unwrap();
    s.ambient = 0.0;
    s.patch = [255; 3];
    let w = s.xyz();
    for level in [32u8, 64, 128, 200] {
        s.patch = [level; 3];
        let got = (s.xyz()[1] / w[1]).powf(1.0 / 2.2);
        assert!((got - level as f64 / 255.0).abs() < 0.01, "level {level}: {got}");
    }
}

#[test]
fn native_white_keeps_brightness_and_works_without_a_matrix() {
    let (out, _) = run(Screen::new(), WhiteTarget::Native, None, false);
    let o = out.unwrap();
    assert!(o.ramp.0.iter().all(|c| c[255] == 65535));
    assert!(o.after.total() < 1.0 && o.after.white_cct.is_none());
    assert!(o.strength.is_none());
}

#[test]
fn slow_drift_is_removed_but_movement_is_rejected() {
    let mut s = Screen::new();
    s.drift = 0.002;
    assert!(run(s, WhiteTarget::D65, Some(CAMERA), false).0.unwrap().after.total() < 1.2);
    let mut s = Screen::new();
    s.drift = 0.02;
    assert!(
        run(s, WhiteTarget::D65, Some(CAMERA), false)
            .0
            .unwrap_err()
            .contains("brightness changed")
    );
}

fn slipping(slips: &[(u32, Slip)]) -> (Result<Outcome, String>, Arc<Mutex<Screen>>) {
    let mut s = Screen::new();
    s.slips = slips.to_vec();
    if slips.iter().any(|s| s.1.tilt.is_none()) {
        s.at.tilt = None;
    }
    run(s, WhiteTarget::D65, Some(CAMERA), false)
}

#[test]
fn a_slipping_phone_is_noticed_and_changes_nothing() {
    let to = |tilt, level, gamma| Slip { tilt, level, gamma };
    // While measuring, during the check, and so that only the greys change.
    for (at, slip, told) in [
        (6, to(Some(2.0), 0.95, 0.0), 0),
        (14, to(Some(1.0), 1.0, 0.0), 0),
        // A real move, after which the greys look different.
        (14, to(Some(5.0), 0.95, 0.15), 1),
        (22, to(Some(-4.0), 0.9, -0.1), 1),
        // An older phone app does not know its tilt, but white jumps.
        (14, to(None, 0.94, 0.0), 0),
    ] {
        let (out, screen) = slipping(&[(at, slip)]);
        let o = out.unwrap();
        assert!(o.warnings.is_empty(), "{:?}", o.warnings);
        assert_eq!(screen.lock().unwrap().told, told, "at {at}");
        // Judged from where the phone is now.
        let e = true_error(&screen);
        println!("slip at {at}: {e:.3}, {:?}", o.after);
        assert!(e < 1.0 && o.after.total() < 1.0, "at {at}: {e}");
    }
    // Normal shaking and a little drift are not movement.
    let mut s = Screen::new();
    s.drift = 0.002;
    assert_eq!(run(s, WhiteTarget::D65, Some(CAMERA), false).1.lock().unwrap().told, 0);
}

/// The tilts of a phone on its stand, from the log of a calibration in which
/// 0.4.19 started the first part again three times.
#[test]
fn a_phone_that_settles_only_repeats_single_readings() {
    const TILTS: [f64; 56] = [
        0.0, 0.03, 0.05, 0.11, 0.08, 0.11, 0.13, 0.20, 0.21, 0.20, 0.23, 0.23, 0.23, 0.28, 0.26, 0.21, 0.30, 0.36,
        0.34, 0.34, 0.45, 0.43, 0.55, 0.67, 0.79, 0.85, 0.85, 0.98, // knocked here, and back again later
        1.75, 1.53, 1.65, 1.73, 1.12, 1.11, 1.05, 1.07, 1.14, 1.18, 1.17, 1.20, 1.17, 1.23, 1.10, 1.13, 1.19, 1.19,
        1.21, 1.21, 1.23, 1.20, 1.23, 1.15, 1.17, 1.12, 1.14, 1.17,
    ];
    let slips: Vec<_> = (1u32..)
        .zip(TILTS)
        .map(|(at, t)| {
            // White was up to 1.5% off from there.
            let level = if t > 1.4 { 0.985 } else { 1.0 + t * 0.012 };
            let tilt = Some(t);
            (
                at,
                Slip {
                    tilt,
                    level,
                    gamma: 0.0,
                },
            )
        })
        .collect();
    let (calm, still) = slipping(&[]);
    let (out, screen) = slipping(&slips);
    let (calm, o) = (calm.unwrap(), out.unwrap());
    let extra = screen.lock().unwrap().reads as i32 - still.lock().unwrap().reads as i32;
    println!("{extra} more readings, {:?} instead of {:?}", o.after, calm.after);
    assert!(o.warnings.is_empty() && screen.lock().unwrap().told == 0);
    assert!(true_error(&screen) < true_error(&still) + 0.3);
}

#[test]
fn a_phone_that_keeps_moving_ends_with_a_warning() {
    let sway: Vec<_> = (3..400)
        .map(|i| {
            let tilt = Some((i % 5) as f64);
            (
                i,
                Slip {
                    tilt,
                    level: 1.0,
                    gamma: 0.0,
                },
            )
        })
        .collect();
    let (out, screen) = slipping(&sway);
    let o = out.unwrap();
    assert!(o.warnings.iter().any(|w| w.contains("kept moving")), "{:?}", o.warnings);
    assert!(screen.lock().unwrap().told <= 3);
    // And one that falls over must not be measured with.
    let fell = Slip {
        tilt: Some(80.0),
        level: 0.1,
        gamma: 0.0,
    };
    assert!(slipping(&[(12, fell)]).0.unwrap_err().contains("phone moved"));
}

#[test]
fn bright_room_and_cancel_are_reported() {
    let mut s = Screen::new();
    s.ambient = 2.0;
    assert!(
        run(s, WhiteTarget::D65, Some(CAMERA), false)
            .0
            .unwrap_err()
            .contains("room light")
    );
    assert_eq!(
        run(Screen::new(), WhiteTarget::D65, Some(CAMERA), true).0.unwrap_err(),
        "Cancelled."
    );
}

#[test]
fn one_bad_grey_is_measured_again() {
    // Grey 96 read with the wrong exposure, as in a real log from 0.3.0.
    let mut s = Screen::new();
    s.glitch = (96, 1);
    let o = run(s, WhiteTarget::D65, Some(CAMERA), false).0.unwrap();
    assert!(o.after.total() < 1.0 && o.warnings.is_empty(), "{:?}", o.after);

    let mut s = Screen::new();
    s.glitch = (96, 99);
    assert!(
        run(s, WhiteTarget::D65, Some(CAMERA), false)
            .0
            .unwrap_err()
            .contains("dynamic contrast")
    );
}

fn wide(card: Card, white: WhiteTarget) -> (Outcome, Arc<Mutex<Screen>>) {
    let mut s = Screen::new();
    (s.panel, s.card) = (WIDE, card);
    // Left over from an earlier calibration; must not be measured along.
    s.mix = Some([[0.5, 0.5, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    let (out, screen) = run(s, white, Some(CAMERA), false);
    (out.unwrap(), screen)
}

#[test]
fn strong_colours_are_toned_down_to_srgb() {
    for white in [WhiteTarget::D65, WhiteTarget::Native] {
        let (o, screen) = wide(Card::Mixes, white);
        assert!(o.warnings.is_empty(), "{:?}", o.warnings);
        let before = o.strength.unwrap();
        assert!(before[0] > 1.1 && before[1] > 1.15, "{before:?}");
        let p = o.profile.unwrap();
        assert!(p.primaries.is_none(), "is sRGB now");
        let mix = p.mix.unwrap();
        for row in mix {
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-9, "greys must not change");
            assert!(row.iter().all(|x| (0.0..=1.0).contains(x)), "nothing may clip");
        }
        // Against the simulated panel's truth.
        let mut s = screen.lock().unwrap();
        s.ambient = 0.0;
        assert!(s.mix.is_some() && s.ramp == o.ramp);
        for (c, patch) in [[255, 0, 0], [0, 255, 0], [0, 0, 255]].into_iter().enumerate() {
            s.patch = patch;
            let now = math::strength(c, s.xyz()).unwrap();
            assert!((now - 1.0).abs() < 0.05, "{white:?} {c}: {now}");
        }
    }
}

#[test]
fn a_mix_that_does_not_work_is_removed() {
    for card in [Card::Ignores, Card::Refuses, Card::Garbles] {
        let (o, screen) = wide(card, WhiteTarget::D65);
        assert!(o.toned.is_none());
        assert!(o.warnings[0].contains("stronger than sRGB"), "{:?}", o.warnings);
        let p = o.profile.unwrap();
        assert!(p.mix.is_none() && p.primaries.is_some(), "still strong");
        assert!(o.after.total() < 1.0);
        let s = screen.lock().unwrap();
        assert!(s.mix.is_none() && s.ramp == o.ramp);
    }
}

#[test]
fn toning_down_can_be_turned_off() {
    let mut s = Screen::new();
    s.panel = WIDE;
    let o = Options {
        colours: Colours::Own,
        curve: Curve::Gamma22,
        white: WhiteTarget::D65,
    };
    let (out, _) = run_with(s, o, Some(CAMERA), false);
    let out = out.unwrap();
    let p = out.profile.as_ref().unwrap();
    assert!(p.mix.is_none());
    // The panel as it is, seen through the simulated camera.
    for (c, xyz) in p.primaries.unwrap().into_iter().enumerate() {
        let own = math::strength(c, [WIDE[0][c], WIDE[1][c], WIDE[2][c]]).unwrap();
        assert!((math::strength(c, xyz).unwrap() - own).abs() < 0.03);
    }
    assert!(out.warnings.is_empty() && out.strength.unwrap()[1] > 1.15);
}

/// Runs with Display P3 as the goal and gives the strength of the panel's red,
/// green and blue afterwards, against its truth.
fn for_p3(panel: Mat3) -> (Outcome, [f64; 3]) {
    let mut s = Screen::new();
    s.panel = panel;
    let o = Options {
        colours: Colours::P3,
        ..Options::default()
    };
    let (out, screen) = run_with(s, o, Some(CAMERA), false);
    let mut s = screen.lock().unwrap();
    s.ambient = 0.0;
    let now = std::array::from_fn(|c| {
        s.patch = std::array::from_fn(|i| if i == c { 255 } else { 0 });
        math::strength(c, s.xyz()).unwrap()
    });
    (out.unwrap(), now)
}

#[test]
fn mac_colours_keep_what_belongs_to_them() {
    let aim = Colours::P3.strength();
    assert!(aim[0] > 1.1 && aim[1] > 1.2 && (aim[2] - 1.0).abs() < 0.01, "{aim:?}");
    // A panel with just these colours stays as it is.
    let (o, now) = for_p3(WIDE);
    assert!(o.warnings.is_empty() && o.toned.is_none(), "{:?}", o.warnings);
    assert!(o.profile.unwrap().primaries.is_some(), "other apps must know");
    assert!((0..3).all(|c| (now[c] - aim[c]).abs() < 0.03), "{now:?}");
    // BT.2020 is far wider and is brought back to them.
    let (o, now) = for_p3([
        [0.6370, 0.1446, 0.1689],
        [0.2627, 0.6780, 0.0593],
        [0.0, 0.0281, 1.0610],
    ]);
    println!("aim {aim:.3?} was {:.3?} now {now:.3?}", o.strength.unwrap());
    assert!(o.warnings.is_empty() && o.toned.is_some(), "{:?}", o.warnings);
    assert!((0..3).all(|c| (now[c] - aim[c]).abs() < 0.06), "{now:?}");
    let p = o.profile.unwrap();
    assert!(p.mix.is_some());
    for (c, xyz) in p.primaries.unwrap().into_iter().enumerate() {
        assert!((math::strength(c, xyz).unwrap() - now[c]).abs() < 0.05, "{c}");
    }
    // One that only shows sRGB cannot do it, and says so.
    let (o, _) = for_p3(PANEL);
    assert!(o.warnings[0].contains("no wide colours"), "{:?}", o.warnings);
}

/// Largest error of the corrected greys (red, green, blue separately), in
/// percent of signal, against the simulated panel's truth.
fn true_error(screen: &Arc<Mutex<Screen>>) -> f64 {
    let mut s = screen.lock().unwrap();
    let light = |s: &mut Screen, level: u8| -> Vec3 {
        s.patch = [level; 3];
        let v = s.ramp.at([level as f64 / 255.0; 3]);
        std::array::from_fn(|c| s.tint[c] * s.light(c, v[c]))
    };
    let w = light(&mut s, 255);
    (16..=248u8)
        .step_by(8)
        .flat_map(|l| {
            let v = light(&mut s, l);
            (0..3)
                .map(|c| ((v[c] / w[c]).powf(1.0 / 2.2) - l as f64 / 255.0).abs() * 100.0)
                .collect::<Vec<_>>()
        })
        .fold(0.0, f64::max)
}

#[test]
fn greys_are_right_and_not_just_in_our_own_score() {
    let (out, screen) = run(Screen::new(), WhiteTarget::D65, Some(CAMERA), false);
    let after = out.unwrap().after.total();
    let e = true_error(&screen);
    println!("own score {after:.3}, largest true error {e:.3}");
    assert!(e < 0.4, "{e}");
}

/// A panel that does not react to the correction quite as measured before.
#[test]
fn more_rounds_fix_what_the_first_left() {
    let mut s = Screen::new();
    s.wave = 0.12;
    let (out, screen) = run(s, WhiteTarget::D65, Some(CAMERA), false);
    let after = out.unwrap().after.total();
    let e = true_error(&screen);
    println!("uneven panel: own score {after:.3}, largest true error {e:.3}");
    assert!(after < 0.5 && e < 1.0, "{after} {e}");
}

#[test]
fn one_odd_colour_reading_changes_nothing() {
    let strength = |odd| {
        let mut s = Screen::new();
        s.odd = odd;
        let o = run(s, WhiteTarget::D65, Some(CAMERA), false).0.unwrap();
        assert!(o.after.total() < 0.6, "{:?}", o.after);
        o.ramp.0.map(|c| c[128] as f64)
    };
    let good = strength(None);
    for odd in [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]] {
        let r = strength(Some(odd));
        assert!(
            (0..3).all(|c| (r[c] / good[c] - 1.0).abs() < 0.01),
            "{odd:?}: {r:?} {good:?}"
        );
    }
}

#[test]
fn the_monitors_own_colours_correct_the_camera() {
    let own = [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]];
    let truth = [0, 1, 2].map(|c| math::strength(c, [WIDE[0][c], WIDE[1][c], WIDE[2][c]]).unwrap());
    let run = |says, error| {
        let mut s = Screen::new();
        (s.panel, s.says, s.error) = (WIDE, says, error);
        let (o, _) = run(s, WhiteTarget::D65, Some(CAMERA), false);
        let o = o.unwrap();
        let got = o.strength.unwrap();
        (
            (0..3).map(|c| (got[c] - truth[c]).abs()).fold(0.0, f64::max),
            o.after.white_cct.unwrap(),
        )
    };
    let error = [1.04, 1.0, 0.97];
    let (alone, white) = run(None, error);
    let (helped, white2) = run(Some(own), error);
    println!("strength off by {alone:.3} alone, {helped:.3} with the monitor's colours; white {white:.0} {white2:.0}");
    assert!(helped < 0.02 && helped < alone / 1.5);
    assert!((white - white2).abs() < 60.0, "white is not touched");
    // Many monitors just claim to be sRGB. That is not believed.
    let srgb = [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]];
    let (fooled, _) = run(Some(srgb), [1.0; 3]);
    assert!(fooled < 0.03, "{fooled}");
}

/// Alone, because the other tests use memory too:
/// `cargo test --test end_to_end -- --ignored`
#[test]
#[ignore]
fn repeated_calibrations_need_no_more_memory() {
    let mut after = vec![];
    for i in 0..15 {
        // Every third one is cancelled.
        let (out, screen) = run(Screen::new(), WhiteTarget::D65, Some(CAMERA), i % 3 == 2);
        assert_eq!(out.is_ok(), i % 3 != 2);
        drop((out, screen));
        if i % 3 == 2 {
            // The connection is closed in the background.
            std::thread::sleep(Duration::from_millis(400));
            after.push(in_use());
        }
    }
    println!("bytes in use after every third calibration: {after:?}");
    assert!(after[4] - after[2] < 5_000);
}
