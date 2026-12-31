//! Brightness settings of the monitors, read and changed on a thread of their
//! own because each command over the display cable takes a moment.

use crate::screen::Monitor;
use colormetr_core::log;
use eframe::egui;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Quiet time after the last change before asking whether it was obeyed.
const CHECK_AFTER: Duration = Duration::from_millis(700);

/// Setting and its maximum.
type Level = (u32, u32);

enum Job {
    Read(Monitor),
    Set(Monitor, u32),
}

/// The way to talk to a monitor.
trait Cable {
    fn read(&mut self, m: &Monitor) -> Option<Level>;
    fn set(&mut self, m: &Monitor, value: u32) -> Result<(), String>;
}

struct Real;

impl Cable for Real {
    fn read(&mut self, m: &Monitor) -> Option<Level> {
        m.brightness()
    }
    fn set(&mut self, m: &Monitor, value: u32) -> Result<(), String> {
        m.set_brightness(value)
    }
}

/// In the demo nothing real is asked or changed.
#[derive(Default)]
struct Demo(BTreeMap<String, u32>);

impl Cable for Demo {
    fn read(&mut self, m: &Monitor) -> Option<Level> {
        Some((*self.0.get(&m.id).unwrap_or(&50), 100))
    }
    fn set(&mut self, m: &Monitor, value: u32) -> Result<(), String> {
        self.0.insert(m.id.clone(), value);
        Ok(())
    }
}

#[derive(Default)]
struct Known {
    /// `None` for monitors that do not answer.
    levels: BTreeMap<String, Option<Level>>,
    /// Monitors that accepted a change and then did not make it.
    ignoring: BTreeSet<String>,
}

/// A change that still has to be checked.
struct Check {
    monitor: Monitor,
    /// What the monitor itself said before.
    from: u32,
    asked: u32,
}

pub struct Backlight {
    known: Arc<Mutex<Known>>,
    jobs: Sender<Job>,
}

impl Backlight {
    pub fn new(ctx: egui::Context, demo: bool) -> Self {
        if demo {
            Self::with(ctx, Demo::default())
        } else {
            Self::with(ctx, Real)
        }
    }

    fn with(ctx: egui::Context, cable: impl Cable + Send + 'static) -> Self {
        let (jobs, rx) = channel();
        let known: Arc<Mutex<Known>> = Arc::default();
        let k = known.clone();
        std::thread::spawn(move || work(ctx, cable, rx, k));
        Backlight { known, jobs }
    }

    pub fn read(&self, m: &Monitor) {
        let _ = self.jobs.send(Job::Read(m.clone()));
    }

    pub fn set(&self, m: &Monitor, value: u32) {
        if let Some(Some(v)) = self.known.lock().unwrap().levels.get_mut(&m.id) {
            v.0 = value.min(v.1);
        }
        let _ = self.jobs.send(Job::Set(m.clone(), value));
    }

    /// Outer `None` while the monitor has not been asked yet.
    pub fn get(&self, m: &Monitor) -> Option<Option<Level>> {
        self.known.lock().unwrap().levels.get(&m.id).copied()
    }

    /// The monitor did not follow the last change.
    pub fn ignores(&self, m: &Monitor) -> bool {
        self.known.lock().unwrap().ignoring.contains(&m.id)
    }
}

fn work(ctx: egui::Context, mut cable: impl Cable, rx: Receiver<Job>, known: Arc<Mutex<Known>>) {
    // Last setting each monitor reported itself.
    let mut told: BTreeMap<String, u32> = BTreeMap::new();
    let mut checks: BTreeMap<String, Check> = BTreeMap::new();
    loop {
        let first = if checks.is_empty() {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(CHECK_AFTER)
        };
        let first = match first {
            Ok(job) => job,
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                for (id, c) in std::mem::take(&mut checks) {
                    let mut now = cable.read(&c.monitor);
                    if now.is_some_and(|n| n.0 != c.asked) {
                        // Some report the old value for a moment.
                        std::thread::sleep(CHECK_AFTER);
                        now = cable.read(&c.monitor);
                    }
                    let Some(level) = now else { continue };
                    let ignored = level.0 == c.from && c.asked != c.from;
                    log!(
                        "brightness of {}: asked for {}, is {} (was {}), ignored: {ignored}",
                        c.monitor.name,
                        c.asked,
                        level.0,
                        c.from
                    );
                    told.insert(id.clone(), level.0);
                    let mut k = known.lock().unwrap();
                    k.levels.insert(id.clone(), now);
                    if ignored {
                        k.ignoring.insert(id);
                    } else if level.0 != c.from {
                        k.ignoring.remove(&id);
                    }
                }
                ctx.request_repaint();
                continue;
            }
        };
        // While a slider is dragged only the newest value matters.
        let mut reads: BTreeMap<String, Monitor> = BTreeMap::new();
        let mut sets: BTreeMap<String, (Monitor, u32)> = BTreeMap::new();
        for job in std::iter::once(first).chain(rx.try_iter()) {
            match job {
                Job::Read(m) => reads.insert(m.id.clone(), m).map(|_| ()),
                Job::Set(m, v) => sets.insert(m.id.clone(), (m, v)).map(|_| ()),
            };
        }
        for (id, (m, v)) in sets {
            let result = cable.set(&m, v);
            log!("brightness of {} set to {v}: {result:?}", m.name);
            if result.is_err() {
                // A refused change must not stay on the slider.
                reads.insert(id, m);
            } else if let Some(from) = told.get(&id).copied() {
                let c = checks.entry(id).or_insert(Check {
                    monitor: m,
                    from,
                    asked: v,
                });
                c.asked = v;
            }
        }
        for (id, m) in reads {
            let now = cable.read(&m);
            if let Some(n) = now {
                told.insert(id.clone(), n.0);
            }
            let mut k = known.lock().unwrap();
            if k.levels.insert(id, now) != Some(now) {
                log!("brightness of {}: {now:?}", m.name);
            }
        }
        ctx.request_repaint();
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// The first monitor obeys slowly, the second says yes and does nothing.
    #[derive(Default)]
    struct Fake {
        levels: BTreeMap<String, u32>,
        late: u32,
    }

    impl Cable for Fake {
        fn read(&mut self, m: &Monitor) -> Option<Level> {
            if self.late > 0 {
                self.late -= 1;
                return Some((48, 100));
            }
            Some((*self.levels.get(&m.id).unwrap_or(&48), 100))
        }
        fn set(&mut self, m: &Monitor, value: u32) -> Result<(), String> {
            if m.main {
                self.levels.insert(m.id.clone(), value);
                self.late = 1;
            }
            Ok(())
        }
    }

    fn wait(what: impl Fn() -> bool) {
        let start = Instant::now();
        while !what() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_monitor_that_ignores_changes_is_noticed() {
        let b = Backlight::with(egui::Context::default(), Fake::default());
        let all = crate::screen::monitors();
        let Some(m) = all.first() else { return };
        let (mut obeys, mut locked) = (m.clone(), m.clone());
        (obeys.id, obeys.main) = ("obeys".into(), true);
        (locked.id, locked.main) = ("locked".into(), false);
        for m in [&obeys, &locked] {
            b.read(m);
            wait(|| b.get(m).is_some());
        }
        for v in [60, 98, 50] {
            b.set(&locked, v);
        }
        wait(|| b.ignores(&locked));
        assert_eq!(b.get(&locked), Some(Some((48, 100))), "the slider must tell the truth");
        b.set(&obeys, 70);
        std::thread::sleep(CHECK_AFTER * 3);
        assert!(!b.ignores(&obeys));
        assert_eq!(b.get(&obeys), Some(Some((70, 100))));
    }
}
