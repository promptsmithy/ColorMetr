//! Makes several displays equally bright: the phone reads white on each, and
//! either the dimmer ones are turned up or the brighter ones down.
//!
//! Only comparisons are needed, so one camera setting is kept for all displays
//! and no absolute brightness is ever claimed.

use crate::handover::LogSink;
use crate::link::Link;
use crate::log;
use crate::math::{self, Mat3, Vec3};
use crate::session::{PROTOCOL, REPLY_TIMEOUT, Task, ToDesktop, ToPhone, net};

/// Differences up to this count as equal. Placing the phone again changes
/// readings by a few percent anyway.
pub const TOLERANCE: f64 = 0.03;
/// Stop turning down once this close.
const CLOSE: f64 = 0.012;
const MAX_TRIES: usize = 8;
/// Matching readings in a row before a hand-adjusted display is accepted.
const HOLD: u32 = 4;
/// Software dimming below this costs too much contrast.
pub const MIN_DIM: f64 = 0.6;

#[derive(Clone, Debug, PartialEq)]
pub enum MatchStage {
    /// Waiting for the user to point the phone at this display.
    Aim { index: usize },
    /// Reading, or turning down by cable.
    Working { index: usize },
    /// The user turns the monitor's own buttons. Positive means too bright.
    ByHand { index: usize, difference: f64, why: String },
}

/// Which displays may change.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Direction {
    /// Turn the dimmer ones up, as far as they go. Nothing gets darker.
    #[default]
    Brighten,
    /// Turn the brighter ones down to the dimmest.
    Dim,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    /// Take it as it is.
    Accept,
    Software,
}

/// The displays to match.
pub trait Displays {
    fn count(&self) -> usize;
    fn name(&self, index: usize) -> String;
    /// Shows the white patch on this display, once it is really visible.
    fn select(&mut self, index: usize) -> Result<(), String>;
    /// The monitor's own brightness setting and its maximum, if it answers.
    fn brightness(&mut self, index: usize) -> Option<(u32, u32)>;
    /// Changes that setting and waits until the light has settled.
    fn set_brightness(&mut self, index: usize, value: u32) -> Result<(), String>;
    /// Software dimming, 1 = none. Applies to the signal, not the light.
    fn dim(&self, index: usize) -> f64;
    fn set_dim(&mut self, index: usize, value: f64) -> Result<(), String>;
    fn progress(&mut self, stage: MatchStage);
    /// A button the user pressed since the last call.
    fn choice(&mut self) -> Option<Choice>;
    fn cancelled(&self) -> bool;
    /// Where to put the phone's log, if it is wanted.
    fn phone_log(&self) -> Option<LogSink> {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Matched {
    pub index: usize,
    /// Difference from the display the others follow; 0.5 means 50% brighter.
    pub before: f64,
    pub after: f64,
    /// Monitor setting before and after, if it was changed.
    pub brightness: Option<(u32, u32)>,
    /// Software dimming before and after, if it was changed.
    pub dim: Option<(f64, f64)>,
}

struct Match<'a, D: Displays> {
    link: &'a mut Link,
    displays: &'a mut D,
    /// Camera RGB -> XYZ, when the phone knows it.
    to_xyz: Option<Mat3>,
    id: u32,
    direction: Direction,
    done: Vec<Option<Matched>>,
}

/// Desktop side. On error every change made so far is undone.
pub fn run_match<D: Displays>(mut link: Link, displays: &mut D, direction: Direction) -> Result<Vec<Matched>, String> {
    let n = displays.count();
    let mut m = Match {
        link: &mut link,
        displays,
        to_xyz: None,
        id: 0,
        direction,
        done: vec![None; n],
    };
    let result = m.run();
    if result.is_err() {
        m.undo();
    }
    let last = match &result {
        Ok(all) => {
            log!("brightness matched: {all:?}");
            ToPhone::Matched {
                difference: all.iter().map(|d| d.after.abs()).fold(0.0, f64::max),
            }
        }
        Err(message) => {
            log!("matching failed: {message}");
            ToPhone::Failed {
                message: message.clone(),
            }
        }
    };
    let _ = link.send(&last);
    link.finish(displays.phone_log());
    result
}

impl<D: Displays> Match<'_, D> {
    /// Whether this light has to change to meet the goal.
    fn off_goal(&self, light: f64, goal: f64) -> bool {
        match self.direction {
            Direction::Brighten => light < goal * (1.0 - TOLERANCE),
            Direction::Dim => light > goal * (1.0 + TOLERANCE),
        }
    }

    /// Whether this light is a better goal than the present one.
    fn sets_goal(&self, light: f64, goal: f64) -> bool {
        match self.direction {
            Direction::Brighten => light > goal * (1.0 + TOLERANCE),
            Direction::Dim => light < goal * (1.0 - TOLERANCE),
        }
    }

    fn undo(&mut self) {
        for d in self.done.iter().flatten() {
            if let Some((was, _)) = d.brightness {
                log!(
                    "brightness of {} back to {was}: {:?}",
                    self.displays.name(d.index),
                    self.link.during(|| self.displays.set_brightness(d.index, was))
                );
            }
            if let Some((was, _)) = d.dim {
                let _ = self.displays.set_dim(d.index, was);
            }
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.displays.cancelled() {
            return Err("Cancelled.".into());
        }
        Ok(())
    }

    fn ask(&mut self, msg: ToPhone, patient: bool) -> Result<ToDesktop, String> {
        self.check()?;
        self.link.send(&msg).map_err(net)?;
        let d = &*self.displays;
        let limit = (!patient).then_some(REPLY_TIMEOUT);
        match self.link.recv(limit, &|| d.cancelled()).map_err(net)? {
            ToDesktop::Failed { message } => Err(message),
            m => Ok(m),
        }
    }

    /// Light from the white patch, comparable between displays.
    fn light(&mut self, by_hand: bool) -> Result<f64, String> {
        self.id += 1;
        let id = self.id;
        match self.ask(ToPhone::Light { id, by_hand }, false)? {
            ToDesktop::Reading { id: got, raw, info, .. } if got == id => {
                let y = luminance(self.to_xyz.as_ref(), raw);
                log!("light {y:.5} raw {raw:.5?} {info}");
                (y.is_finite() && y > 1e-5)
                    .then_some(y)
                    .ok_or("The phone sees no light. Point it at the white square and try again.".into())
            }
            _ => Err("The phone sent an unexpected answer.".into()),
        }
    }

    /// Asks the user to line up the phone with a display, then reads it.
    fn visit(&mut self, index: usize) -> Result<f64, String> {
        self.check()?;
        self.link.during(|| self.displays.select(index))?;
        self.displays.progress(MatchStage::Aim { index });
        let display = self.displays.name(index);
        log!("waiting for the phone at {display}");
        let ToDesktop::Ready { camera, info } = self.ask(ToPhone::Aim { display }, true)? else {
            return Err("The phone sent an unexpected answer.".into());
        };
        log!("lined up: {info}");
        if self.to_xyz.is_none() {
            self.to_xyz = camera.as_ref().and_then(math::invert);
        }
        self.displays.progress(MatchStage::Working { index });
        Ok((self.light(false)? + self.light(false)?) / 2.0)
    }

    fn run(&mut self) -> Result<Vec<Matched>, String> {
        let hello = ToPhone::Hello {
            protocol: PROTOCOL,
            task: Task::Match,
            resume: true,
            pings: true,
            logs: true,
        };
        match self.ask(hello, false)? {
            ToDesktop::Hello {
                protocol: PROTOCOL,
                device,
                resume,
                logs,
            } => {
                self.link.set_resumable(resume);
                self.link.set_logs(logs);
                log!("phone connected for matching: {device:.60}")
            }
            _ => return Err("The two apps are different versions. Update both.".into()),
        }
        let n = self.displays.count();
        let mut first = vec![None; n];
        let mut now = vec![0.0; n];
        let mut accepted = vec![false; n];
        let mut goal = match self.direction {
            Direction::Brighten => 0.0,
            Direction::Dim => f64::INFINITY,
        };
        // Each display is visited once, and once more if a later one sets a new goal.
        for _ in 0..3 * n {
            let next = (0..n)
                .find(|i| first[*i].is_none())
                .or_else(|| (0..n).find(|i| !accepted[*i] && self.off_goal(now[*i], goal)));
            let Some(i) = next else { break };
            now[i] = self.visit(i)?;
            first[i].get_or_insert(now[i]);
            self.done[i].get_or_insert(Matched {
                index: i,
                before: 0.0,
                after: 0.0,
                brightness: None,
                dim: None,
            });
            if self.sets_goal(now[i], goal) {
                log!("{} sets the goal ({:?})", self.displays.name(i), self.direction);
                goal = now[i];
                accepted.fill(false);
            } else if self.off_goal(now[i], goal) {
                now[i] = self.adjust(i, now[i], goal)?;
                accepted[i] = true;
            }
        }
        for (i, d) in self.done.iter_mut().enumerate() {
            if let (Some(d), Some(f)) = (d, first[i]) {
                d.before = f / goal - 1.0;
                d.after = now[i] / goal - 1.0;
            }
        }
        Ok(self.done.iter().flatten().cloned().collect())
    }

    fn adjust(&mut self, i: usize, light: f64, goal: f64) -> Result<f64, String> {
        log!(
            "{} is {:+.0}% from the goal",
            self.displays.name(i),
            (light / goal - 1.0) * 100.0
        );
        let (light, why) = match self.by_cable(i, light, goal)? {
            Ok(done) => return Ok(done),
            Err(why) => why,
        };
        log!("not by cable: {why}");
        self.by_hand(i, light, goal, why.to_string())
    }

    fn set(&mut self, i: usize, value: u32) -> Result<(), String> {
        // Remember it first, so that a failure half-way is undone too.
        if let Some(d) = &mut self.done[i] {
            d.brightness = d.brightness.map(|(was, _)| (was, value));
        }
        self.link.during(|| self.displays.set_brightness(i, value))
    }

    /// Changes the monitor's own brightness. The inner error means it has to be
    /// done another way, with the light reached so far.
    #[allow(clippy::type_complexity)]
    fn by_cable(&mut self, i: usize, light: f64, goal: f64) -> Result<Result<f64, (f64, &'static str)>, String> {
        const SILENT: &str = "This monitor does not take brightness commands from the PC.";
        const LOCKED: &str = "This monitor ignores brightness commands. Its picture mode may lock the setting.";
        const LOWEST: &str = "This monitor is at its lowest brightness.";
        let up = self.direction == Direction::Brighten;
        let Some((start, max)) = self
            .link
            .during(|| self.displays.brightness(i))
            .filter(|(_, max)| *max > 0)
        else {
            return Ok(Err((light, SILENT)));
        };
        log!("monitor brightness {start} of {max}");
        if up && start >= max {
            log!("already as bright as it goes");
            return Ok(Ok(light));
        }
        if !up && start == 0 {
            return Ok(Err((light, LOWEST)));
        }
        if let Some(d) = &mut self.done[i]
            && d.brightness.is_none()
        {
            d.brightness = Some((start, start));
        }
        // A change this big must be visible if the monitor obeys.
        let clear = (max / 20).max(1);
        let unmoved = |l: f64| if up { l < light * 1.015 } else { l > light * 0.985 };
        let mut tried = vec![(start, light)];
        let mut at = start;
        for _ in 0..MAX_TRIES {
            let next = next_setting(&tried, goal, max);
            if tried.iter().any(|t| t.0 == next) {
                break;
            }
            if let Err(e) = self.set(i, next) {
                log!("could not set brightness {next}: {e}");
                let _ = self.set(i, start);
                self.forget_if_unchanged(i);
                return Ok(Err((light, SILENT)));
            }
            at = next;
            let l = self.light(false)?;
            log!("brightness {next}: {:+.1}% from the goal", (l / goal - 1.0) * 100.0);
            tried.push((next, l));
            if (l / goal - 1.0).abs() <= CLOSE {
                break;
            }
            if start.abs_diff(next) >= clear && unmoved(l) {
                // Some monitors fade slowly, so look once more before giving up.
                let l = self.light(false)?;
                if unmoved(l) {
                    let _ = self.set(i, start);
                    self.forget_if_unchanged(i);
                    return Ok(Err((l, LOCKED)));
                }
                tried.pop();
                tried.push((next, l));
            }
        }
        let off = |l: f64| (l / goal - 1.0).abs();
        let best = tried.iter().copied().min_by(|a, b| off(a.1).total_cmp(&off(b.1)));
        let (value, mut l) = best.unwrap_or((start, light));
        if value != at {
            self.set(i, value)?;
            l = self.light(false)?;
        }
        self.forget_if_unchanged(i);
        Ok(match off(l) <= TOLERANCE {
            true => Ok(l),
            // Nothing more can be done, and nothing else may get darker.
            false if up && value >= max => Ok(l),
            false if value == 0 => Err((l, LOWEST)),
            false => Err((l, "The brightness steps of this monitor are too coarse.")),
        })
    }

    fn forget_if_unchanged(&mut self, i: usize) {
        if let Some(d) = &mut self.done[i] {
            d.brightness = d.brightness.filter(|(was, now)| was != now);
        }
    }

    /// Live reading while the user presses the monitor's buttons.
    fn by_hand(&mut self, i: usize, mut light: f64, goal: f64, mut why: String) -> Result<f64, String> {
        let mut hold = 0;
        self.displays.choice();
        loop {
            let difference = light / goal - 1.0;
            self.displays.progress(MatchStage::ByHand {
                index: i,
                difference,
                why: why.clone(),
            });
            hold = if difference.abs() <= TOLERANCE { hold + 1 } else { 0 };
            if hold >= HOLD {
                return Ok(light);
            }
            match self.displays.choice() {
                // Software can only take light away.
                Some(Choice::Software) if difference <= 0.0 => {}
                Some(Choice::Accept) => {
                    log!("accepted at {:+.1}%", difference * 100.0);
                    return Ok(light);
                }
                Some(Choice::Software) => {
                    self.displays.progress(MatchStage::Working { index: i });
                    match self.in_software(i, light, goal)? {
                        Ok(l) => return Ok(l),
                        Err(e) => why = e,
                    }
                }
                None => {}
            }
            light = self.light(true)?;
        }
    }

    fn in_software(&mut self, i: usize, mut light: f64, goal: f64) -> Result<Result<f64, String>, String> {
        let start = self.displays.dim(i);
        let mut at = start;
        for _ in 0..4 {
            // The signal is about the 2.2th root of the light.
            let next = (at * (goal / light).powf(1.0 / 2.2)).clamp(MIN_DIM, 1.0);
            if (next - at).abs() < 0.002 {
                break;
            }
            if let Some(d) = &mut self.done[i] {
                d.dim = Some((d.dim.map_or(start, |x| x.0), next));
            }
            if let Err(e) = self.link.during(|| self.displays.set_dim(i, next)) {
                log!("software dimming to {next:.3} failed: {e}");
                let _ = self.displays.set_dim(i, start);
                if let Some(d) = &mut self.done[i] {
                    d.dim = d.dim.map(|(was, _)| (was, start)).filter(|(was, now)| was != now);
                }
                return Ok(Err(e));
            }
            at = next;
            light = self.light(false)?;
            log!("dimmed to {at:.3}: {:+.1}% from the goal", (light / goal - 1.0) * 100.0);
            if (light / goal - 1.0).abs() <= CLOSE {
                break;
            }
        }
        Ok(if light / goal - 1.0 <= TOLERANCE {
            Ok(light)
        } else {
            Err("Software dimming alone is not enough. Lower the monitor's own brightness too.".into())
        })
    }
}

/// CIE Y when the camera matrix is known, otherwise green, which is close.
fn luminance(to_xyz: Option<&Mat3>, raw: Vec3) -> f64 {
    match to_xyz {
        Some(m) => math::mul(m, raw)[1],
        None => raw[1],
    }
}

/// The setting to try next, from (setting, light) pairs. The first is the start.
fn next_setting(tried: &[(u32, f64)], goal: f64, max: u32) -> u32 {
    let below = tried.iter().filter(|t| t.1 <= goal).max_by_key(|t| t.0);
    let above = tried.iter().filter(|t| t.1 > goal).min_by_key(|t| t.0);
    let guess = match (below, above) {
        (Some(b), Some(a)) if a.0 > b.0 && a.1 > b.1 => b.0 as f64 + (goal - b.1) / (a.1 - b.1) * (a.0 - b.0) as f64,
        _ => {
            // Continue the line from the start, or assume light follows the setting.
            let (s, last) = (tried[0], *above.or(below).unwrap_or(&tried[0]));
            let slope = (last.1 - s.1) / (last.0 as f64 - s.0 as f64);
            if last.0 != s.0 && slope > 0.0 {
                last.0 as f64 + (goal - last.1) / slope
            } else {
                last.0.max(1) as f64 * goal / last.1
            }
        }
    };
    let mut next = guess.round().clamp(0.0, max as f64) as u32;
    // Always move, but stay between the known settings.
    if let Some(a) = above.filter(|a| next >= a.0) {
        next = a.0.saturating_sub(1);
    }
    if let (Some(b), None) = (below, above)
        && next <= b.0
    {
        next = (b.0 + 1).min(max);
    }
    if let (Some(b), Some(a)) = (below, above)
        && next <= b.0
        && a.0 > b.0 + 1
    {
        next = b.0 + 1;
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_setting_quickly() {
        // Backlights keep some light at zero, and are not quite straight lines.
        for (goal, start) in [
            (0.61, 100u32),
            (0.3, 80),
            (0.95, 100),
            (0.5, 64),
            (0.8, 20),
            (0.95, 50),
            (0.3, 0),
        ] {
            let light = |v: u32| 0.14 + 0.86 * (v as f64 / 100.0).powf(1.15);
            let mut tried = vec![(start, light(start))];
            while (tried.last().unwrap().1 / goal - 1.0).abs() > CLOSE && tried.len() < 20 {
                let v = next_setting(&tried, goal, 100);
                assert!(!tried.iter().any(|t| t.0 == v), "{v} twice: {tried:?}");
                tried.push((v, light(v)));
            }
            assert!(tried.len() <= 6, "{tried:?}");
        }
    }

    #[test]
    fn luminance_uses_the_camera_matrix() {
        let half = [[2.0, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 1.0]];
        assert_eq!(luminance(Some(&half), [9.0, 0.4, 9.0]), 0.2);
        assert_eq!(luminance(None, [9.0, 0.4, 9.0]), 0.4);
    }
}
