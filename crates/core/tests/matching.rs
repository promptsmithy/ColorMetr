//! Brightness matching over a real encrypted link, with simulated monitors
//! that obey, ignore or lack brightness commands.

use colormetr_core::link::{Link, Pairing};
use colormetr_core::matching::*;
use colormetr_core::math::{Mat3, Vec3};
use colormetr_core::session::{Finished, Sensor, run_phone};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq)]
enum Cable {
    Obeys,
    /// Accepts and reports the new value, but the light stays the same.
    Ignored,
    Silent,
}

#[derive(Clone)]
struct Monitor {
    peak: f64,
    setting: u32,
    cable: Cable,
    dim: f64,
    /// Light change made with the monitor's own buttons.
    buttons: f64,
}

fn monitor(peak: f64, cable: Cable) -> Monitor {
    Monitor {
        peak,
        setting: 80,
        cable,
        dim: 1.0,
        buttons: 1.0,
    }
}

impl Monitor {
    fn light(&self) -> f64 {
        let setting = if self.cable == Cable::Obeys { self.setting } else { 80 };
        self.peak * (0.2 + 0.8 * setting as f64 / 80.0) * self.dim.powf(2.3) * self.buttons
    }
}

struct Desk {
    direction: Direction,
    monitors: Vec<Monitor>,
    current: usize,
    visits: Vec<usize>,
    /// What the user does when asked to adjust by hand.
    choice: Option<Choice>,
    presses: bool,
    cancel_after: Option<u32>,
    reads: u32,
    /// The next line-up attempts that fail.
    crooked: u32,
}

struct Wall(Arc<Mutex<Desk>>);
impl Displays for Wall {
    fn count(&self) -> usize {
        self.0.lock().unwrap().monitors.len()
    }
    fn name(&self, i: usize) -> String {
        format!("Monitor {i}")
    }
    fn select(&mut self, i: usize) -> Result<(), String> {
        let mut d = self.0.lock().unwrap();
        d.current = i;
        d.visits.push(i);
        Ok(())
    }
    fn brightness(&mut self, i: usize) -> Option<(u32, u32)> {
        let m = &self.0.lock().unwrap().monitors[i];
        (m.cable != Cable::Silent).then_some((m.setting, 100))
    }
    fn set_brightness(&mut self, i: usize, v: u32) -> Result<(), String> {
        self.0.lock().unwrap().monitors[i].setting = v;
        Ok(())
    }
    fn dim(&self, i: usize) -> f64 {
        self.0.lock().unwrap().monitors[i].dim
    }
    fn set_dim(&mut self, i: usize, v: f64) -> Result<(), String> {
        self.0.lock().unwrap().monitors[i].dim = v;
        Ok(())
    }
    fn progress(&mut self, stage: MatchStage) {
        let mut d = self.0.lock().unwrap();
        if let MatchStage::ByHand { index, difference, .. } = stage
            && d.presses
            && difference != 0.0
        {
            d.monitors[index].buttons *= if difference > 0.0 { 0.97 } else { 1.03 };
        }
    }
    fn choice(&mut self) -> Option<Choice> {
        // The first call only clears old presses.
        self.0.lock().unwrap().choice
    }
    fn cancelled(&self) -> bool {
        let d = self.0.lock().unwrap();
        d.cancel_after.is_some_and(|n| d.reads >= n)
    }
}

struct Camera(Arc<Mutex<Desk>>);
impl Sensor for Camera {
    fn prepare(&mut self) -> Result<Option<Mat3>, String> {
        let mut d = self.0.lock().unwrap();
        if d.crooked > 0 {
            d.crooked -= 1;
            return Err("not straight".into());
        }
        Ok(None)
    }
    fn read(&mut self, _: f64) -> Result<Vec3, String> {
        let mut d = self.0.lock().unwrap();
        d.reads += 1;
        let noise = 1.0 + 0.004 * ((d.reads * 7919 % 13) as f64 / 6.0 - 1.0);
        Ok([d.monitors[d.current].light() * noise * 0.5; 3])
    }
}

fn desk(monitors: Vec<Monitor>) -> Desk {
    Desk {
        direction: Direction::Dim,
        monitors,
        current: 0,
        visits: vec![],
        choice: None,
        presses: false,
        cancel_after: None,
        reads: 0,
        crooked: 0,
    }
}

fn run(desk: Desk) -> (Result<Vec<Matched>, String>, Desk) {
    let direction = desk.direction;
    let desk = Arc::new(Mutex::new(desk));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let p = Pairing::generate(vec!["127.0.0.1".parse().unwrap()], l.local_addr().unwrap().port()).unwrap();
    let (q, mut cam) = (p.clone(), Camera(desk.clone()));
    let phone = std::thread::spawn(move || {
        let mut link = Link::connect(&q, &|| false).unwrap();
        run_phone(&mut link, &mut cam, "Test", || true, |_| {}, &|| false)
    });
    let link = Link::accept(&l, &p.key, &|| false).unwrap();
    let out = run_match(link, &mut Wall(desk.clone()), direction);
    let phone = phone.join().unwrap();
    assert_eq!(phone.is_ok(), out.is_ok());
    assert!(phone.is_err() || matches!(phone, Ok(Finished::Matched { .. })));
    (out, Arc::into_inner(desk).unwrap().into_inner().unwrap())
}

fn spread(d: &Desk) -> f64 {
    let l: Vec<_> = d.monitors.iter().map(|m| m.light()).collect();
    l.iter().copied().fold(0.0, f64::max) / l.iter().copied().fold(f64::MAX, f64::min) - 1.0
}

#[test]
fn turns_down_the_brighter_one_by_cable() {
    // The user's two monitors: one 64% brighter, dimmer one measured first.
    let (out, d) = run(desk(vec![monitor(1.0, Cable::Obeys), monitor(1.64, Cable::Obeys)]));
    let out = out.unwrap();
    assert!(spread(&d) < TOLERANCE, "{out:?}");
    assert_eq!(d.visits, [0, 1]);
    assert_eq!(d.monitors[0].setting, 80, "the dimmest one must not change");
    assert!((out[1].before - 0.64).abs() < 0.03 && out[1].after.abs() < TOLERANCE);
    assert!(d.reads < 14, "{} readings", d.reads);
}

#[test]
fn goes_back_when_a_dimmer_display_follows() {
    let (out, d) = run(desk(vec![
        monitor(1.5, Cable::Obeys),
        monitor(1.0, Cable::Obeys),
        monitor(1.2, Cable::Obeys),
    ]));
    out.unwrap();
    assert!(spread(&d) < 2.0 * TOLERANCE);
    assert_eq!(d.visits, [0, 1, 2, 0]);
}

#[test]
fn equal_displays_are_left_alone() {
    let (out, d) = run(desk(vec![monitor(1.0, Cable::Obeys), monitor(1.01, Cable::Obeys)]));
    assert!(out.unwrap().iter().all(|m| m.brightness.is_none() && m.dim.is_none()));
    assert!(d.monitors.iter().all(|m| m.setting == 80));
}

#[test]
fn locked_and_silent_monitors_are_adjusted_by_hand() {
    for cable in [Cable::Ignored, Cable::Silent] {
        let mut s = desk(vec![monitor(1.0, Cable::Obeys), monitor(1.4, cable)]);
        s.presses = true;
        let (out, d) = run(s);
        let out = out.unwrap();
        assert!(spread(&d) < 0.05, "{out:?}");
        assert_eq!(d.monitors[1].setting, 80, "a locked setting is put back");
        assert_eq!(out[1].brightness, None);
    }
}

#[test]
fn software_dimming_is_only_used_when_chosen() {
    let mut s = desk(vec![monitor(1.0, Cable::Obeys), monitor(1.4, Cable::Ignored)]);
    s.choice = Some(Choice::Software);
    let (out, d) = run(s);
    assert!(spread(&d) < TOLERANCE);
    assert!(out.unwrap()[1].dim.is_some_and(|(was, now)| was == 1.0 && now < 0.9));

    let mut s = desk(vec![monitor(1.0, Cable::Obeys), monitor(1.4, Cable::Ignored)]);
    s.choice = Some(Choice::Accept);
    let (out, d) = run(s);
    assert!((out.unwrap()[1].after - 0.4).abs() < 0.03);
    assert_eq!(d.monitors[1].dim, 1.0);
}

#[test]
fn lowest_brightness_that_is_still_too_bright() {
    let mut s = desk(vec![monitor(0.1, Cable::Obeys), monitor(1.0, Cable::Obeys)]);
    s.choice = Some(Choice::Software);
    let (out, d) = run(s);
    let out = out.unwrap();
    assert_eq!(d.monitors[1].setting, 0);
    assert!(out[1].dim.is_some() && spread(&d) < 0.05, "{out:?}");
}

#[test]
fn cancelling_puts_everything_back() {
    let mut s = desk(vec![monitor(1.0, Cable::Obeys), monitor(1.64, Cable::Obeys)]);
    s.cancel_after = Some(5);
    let (out, d) = run(s);
    assert_eq!(out.unwrap_err(), "Cancelled.");
    assert!(d.monitors.iter().all(|m| m.setting == 80 && m.dim == 1.0));
}

#[test]
fn a_crooked_phone_may_try_again() {
    let mut s = desk(vec![monitor(1.0, Cable::Obeys), monitor(1.3, Cable::Obeys)]);
    s.crooked = 2;
    let (out, d) = run(s);
    out.unwrap();
    assert!(spread(&d) < TOLERANCE);
}

fn brighten(monitors: Vec<Monitor>) -> Desk {
    Desk {
        direction: Direction::Brighten,
        ..desk(monitors)
    }
}

#[test]
fn brightening_turns_up_the_dimmer_one_only() {
    let mut dim = monitor(1.0, Cable::Obeys);
    dim.setting = 40;
    let (out, d) = run(brighten(vec![monitor(0.95, Cable::Obeys), dim]));
    let out = out.unwrap();
    assert!(spread(&d) < TOLERANCE, "{out:?}");
    assert_eq!(d.monitors[0].setting, 80);
    assert!(d.monitors[1].setting > 40);
    // A brighter display found later sends us back to the first.
    let mut dim = monitor(1.0, Cable::Obeys);
    dim.setting = 40;
    let (out, d) = run(brighten(vec![dim, monitor(0.95, Cable::Obeys)]));
    out.unwrap();
    assert!(spread(&d) < TOLERANCE);
    assert_eq!(d.visits, [0, 1, 0]);
}

#[test]
fn brightening_never_makes_anything_darker() {
    // The user's case: the dimmer monitor cannot reach the brighter one.
    let (out, d) = run(brighten(vec![monitor(1.64, Cable::Obeys), monitor(1.0, Cable::Obeys)]));
    let out = out.unwrap();
    assert_eq!((d.monitors[0].setting, d.monitors[1].setting), (80, 100));
    assert!(d.monitors.iter().all(|m| m.dim == 1.0));
    assert!(out[1].after < -0.1 && out[1].after > out[1].before, "{out:?}");
    assert_eq!(d.visits, [0, 1]);
}

#[test]
fn brightening_a_locked_monitor_is_done_by_hand() {
    let mut s = brighten(vec![monitor(1.3, Cable::Obeys), monitor(1.0, Cable::Ignored)]);
    s.presses = true;
    s.choice = Some(Choice::Software);
    let (out, d) = run(s);
    out.unwrap();
    assert!(spread(&d) < 0.05);
    assert_eq!(d.monitors[1].dim, 1.0, "software cannot brighten");
}
