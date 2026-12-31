//! The measurement session: the desktop shows patches, the phone reads them.

use crate::calib::{
    Colours, GRAY_LEVELS, Measurements, Model, Options, Quality, Ramp, SURELY_STRONG, TOO_STRONG, VERIFY_LEVELS,
};
use crate::handover::LogSink;
use crate::link::{Cancel, Link};
use crate::log;
use crate::math::{Mat3, Vec3};
use crate::profile::Profile;
use serde::{Deserialize, Serialize};
use std::io;
use std::time::{Duration, Instant};

pub const PROTOCOL: u32 = 3;
/// Brightness change between white checks that means the phone moved.
const MAX_DRIFT: f64 = 0.10;
/// The same after the phone was moved. More, and it may point past the white.
const MAX_SHIFT: f64 = 0.20;
const UNEVEN: &str = "The brightness changed while measuring, or the phone moved too far. Rest the phone on a stand, \
                      turn off automatic screen brightness, and try again.";
/// White never changes this much between two checks unless something moved.
const JUMP: f64 = 0.03;
/// Degrees between two readings that mean the phone was knocked during the
/// second. A phone at rest stays below 0.2.
const JOLT: f64 = 0.3;
/// So many readings are taken again before a calibration goes on regardless.
const MAX_JOLTS: u32 = 20;
/// Degrees since a part began. Phones on a stand sink by up to one, which does
/// no harm. After more, some panels show dark greys differently.
const TILT: f64 = 3.0;
const WHITE: [u8; 3] = [255; 3];
/// How often one calibration starts a part again because the phone moved.
const MAX_MOVES: u32 = 3;
pub(crate) const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// What the PC wants to do in this session.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub enum Task {
    #[default]
    Calibrate,
    Match,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum ToPhone {
    Hello {
        protocol: u32,
        #[serde(default)]
        task: Task,
        /// Knows how to continue after a lost connection.
        #[serde(default)]
        resume: bool,
        /// Knows the empty messages of a waiting phone.
        #[serde(default)]
        pings: bool,
        /// Asks for the phone's log at the end.
        #[serde(default)]
        logs: bool,
    },
    /// After the last message: this part of the phone's log, or past its end
    /// if the PC has everything.
    Log {
        part: u32,
    },
    /// Matching: have the user point the phone at this display.
    Aim {
        display: String,
    },
    /// Matching: read the white patch now.
    Light {
        id: u32,
        /// The user is pressing the monitor's buttons.
        by_hand: bool,
    },
    Matched {
        /// Largest difference left between the displays.
        difference: f64,
    },
    /// White is on screen; lock exposure on it.
    Prepare,
    /// Read the patch now. `expected` is its rough brightness, 0..1.
    Measure {
        id: u32,
        expected: f64,
        step: u32,
        steps: u32,
        /// The phone moved, so this part is measured again.
        #[serde(default)]
        again: bool,
    },
    Done {
        before: Quality,
        after: Quality,
    },
    Failed {
        message: String,
    },
}

#[derive(Serialize, Deserialize, Debug)]
pub enum ToDesktop {
    Hello {
        protocol: u32,
        device: String,
        #[serde(default)]
        resume: bool,
        /// Can pass on its log at the end.
        #[serde(default)]
        logs: bool,
    },
    Log {
        part: u32,
        parts: u32,
        data: String,
    },
    /// The user lined up the phone and pressed Start.
    Begin,
    Ready {
        camera: Option<Mat3>,
        info: String,
    },
    Reading {
        id: u32,
        raw: Vec3,
        /// Camera details for the log.
        info: String,
        /// Which way is down for the phone, if it can tell.
        #[serde(default)]
        gravity: Option<Vec3>,
    },
    Failed {
        message: String,
    },
}

/// The screen being calibrated.
pub trait Display {
    /// Shows a patch and returns once it is really visible and settled.
    fn show(&mut self, rgb: [u8; 3]) -> Result<(), String>;
    fn set_ramp(&mut self, ramp: &Ramp) -> Result<(), String>;
    /// Gives the display this colour profile, or the one it had before. With a
    /// matrix in it, the graphics card mixes the channels. Returns once that is
    /// visible. May reset the ramp.
    fn set_profile(&mut self, profile: Option<&Profile>) -> Result<(), String> {
        match profile {
            Some(_) => Err("This system cannot mix colours.".into()),
            None => Ok(()),
        }
    }
    /// CIE xy of the red, green and blue the monitor says it has.
    fn own_colours(&self) -> Option<[[f64; 2]; 3]> {
        None
    }
    fn progress(&mut self, stage: Stage);
    fn cancelled(&self) -> bool;
    /// Where to put the phone's log, if it is wanted.
    fn phone_log(&self) -> Option<LogSink> {
        None
    }
}

/// The camera doing the measuring.
pub trait Sensor {
    /// Locks exposure for the white patch and returns the camera's XYZ matrix.
    fn prepare(&mut self) -> Result<Option<Mat3>, String>;
    /// Linear camera RGB, normalised for exposure.
    fn read(&mut self, expected: f64) -> Result<Vec3, String>;
    /// Lines up with one of several displays. Readings from [`Sensor::light`]
    /// must stay comparable, so the camera settings of the first one are kept.
    fn aim(&mut self) -> Result<Option<Mat3>, String> {
        self.prepare()
    }
    /// Reads white at any brightness.
    fn light(&mut self) -> Result<Vec3, String> {
        self.read(1.0)
    }
    /// Which way is down, to notice when the phone moves.
    fn gravity(&self) -> Option<Vec3> {
        None
    }
    /// Details of the last operation, for the log.
    fn info(&self) -> String {
        String::new()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    Aligning {
        device: String,
    },
    Measuring {
        step: u32,
        steps: u32,
    },
    Verifying {
        step: u32,
        steps: u32,
    },
    /// The phone moved. Returns when the user had time to read that; then the
    /// part is measured again.
    Moved,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Outcome {
    pub ramp: Ramp,
    pub before: Quality,
    pub after: Quality,
    pub warnings: Vec<String>,
    /// Red, green and blue compared with sRGB; 1 is equally strong.
    pub strength: Option<[f64; 3]>,
    /// Describes the corrected display. Contains the matrix that tones down
    /// strong colours, if needed and shown to work.
    pub profile: Option<Profile>,
    /// Strength with that matrix.
    pub toned: Option<[f64; 3]>,
    /// What it was made for.
    pub options: Options,
}

pub(crate) fn net(e: io::Error) -> String {
    use io::ErrorKind::*;
    match e.kind() {
        Interrupted => "Cancelled.".into(),
        TimedOut => {
            "The connection between the phone and the PC was lost and did not come back. Check that both are on the \
             same Wi-Fi and keep ColorMetr open on both, then try again."
                .into()
        }
        UnexpectedEof | ConnectionReset | BrokenPipe | ConnectionAborted => "The other device disconnected.".into(),
        _ => format!("Connection problem: {e}"),
    }
}

struct Pass<'a, D: Display> {
    link: &'a mut Link,
    display: &'a mut D,
    step: u32,
    steps: u32,
    verifying: bool,
    /// Which way was down when the current part began.
    down: Option<Vec3>,
    /// The same at the last reading, and whether it was knocked since.
    last: Option<Vec3>,
    jolt: bool,
    jolts: u32,
    moved: bool,
    /// This part was started again.
    again: bool,
    /// Parts started again so far because the phone moved.
    moves: u32,
    /// It kept moving, so some readings had to be used anyway.
    unsteady: bool,
}

/// Angle between two directions in degrees.
fn angle(a: &Vec3, b: &Vec3) -> f64 {
    let dot = |a: &Vec3, b: &Vec3| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
    let cos = dot(a, b) / (dot(a, a) * dot(b, b)).sqrt();
    cos.clamp(-1.0, 1.0).acos().to_degrees()
}

impl<D: Display> Pass<'_, D> {
    fn ask(&mut self, msg: ToPhone) -> Result<ToDesktop, String> {
        self.link.send(&msg).map_err(net)?;
        let d = &*self.display;
        match self.link.recv(Some(REPLY_TIMEOUT), &|| d.cancelled()).map_err(net)? {
            ToDesktop::Failed { message } => Err(message),
            m => Ok(m),
        }
    }

    fn read(&mut self, rgb: [u8; 3]) -> Result<Vec3, String> {
        if self.display.cancelled() {
            return Err("Cancelled.".into());
        }
        self.step += 1;
        let (step, steps) = (self.step, self.steps);
        self.display.progress(match self.verifying {
            true => Stage::Verifying { step, steps },
            false => Stage::Measuring { step, steps },
        });
        let start = Instant::now();
        self.display.show(rgb)?;
        let shown = start.elapsed().as_millis();
        let expected = (*rgb.iter().max().unwrap() as f64 / 255.0).powf(2.2);
        match self.ask(ToPhone::Measure {
            id: step,
            expected,
            step,
            steps,
            again: self.again,
        })? {
            ToDesktop::Reading { id, raw, info, gravity } if id == step && raw.iter().all(|x| x.is_finite()) => {
                let tilt = gravity.map(|g| angle(self.down.get_or_insert(g), &g));
                self.moved |= tilt.is_some_and(|t| t > TILT);
                let last = std::mem::replace(&mut self.last, gravity);
                self.jolt = last.zip(gravity).is_some_and(|(a, b)| angle(&a, &b) > JOLT);
                log!(
                    "{step}/{steps} patch {rgb:?} raw [{:.5} {:.5} {:.5}] tilt {tilt:.2?} {info}; \
                     screen {shown} ms, all {} ms",
                    raw[0],
                    raw[1],
                    raw[2],
                    start.elapsed().as_millis()
                );
                Ok(raw)
            }
            _ => Err("The phone sent an unexpected answer.".into()),
        }
    }

    /// Reads a patch, again if the phone was knocked meanwhile. Says whether it
    /// was, because it may point elsewhere now.
    fn still(&mut self, rgb: [u8; 3]) -> Result<(Vec3, bool), String> {
        let mut moved = false;
        loop {
            let r = self.read(rgb)?;
            if !self.jolt || self.unsteady {
                return Ok((r, moved));
            }
            moved = true;
            self.jolts += 1;
            if self.jolts > MAX_JOLTS {
                log!("the phone does not keep still, using the readings as they are");
                self.unsteady = true;
                return Ok((r, moved));
            }
            log!("the phone was knocked during this reading, taking it again");
            self.steps += 1;
        }
    }

    /// Reads patches from one position. If the phone moves a lot, the readings
    /// before and after do not belong together, so it starts again.
    fn read_steady(&mut self, patches: &[[u8; 3]]) -> Result<(Vec3, Vec<Vec3>), String> {
        let (begin, mut white) = (self.step, None);
        loop {
            (self.down, self.last, self.moved) = (None, None, false);
            if let Some(done) = self.read_once(patches, &mut white)? {
                self.again = false;
                return Ok(done);
            }
            self.again = true;
            self.moves += 1;
            log!(
                "the phone moved, measuring this part again ({} of {MAX_MOVES})",
                self.moves
            );
            self.step = begin;
            self.link.during(|| self.display.progress(Stage::Moved));
        }
    }

    /// Reads patches with white checks in between, and removes slow drift
    /// (screen warm-up) by scaling to the nearby whites. Nothing if the phone
    /// moved. `earlier` is the white of the first try.
    fn read_once(
        &mut self,
        patches: &[[u8; 3]],
        earlier: &mut Option<Vec3>,
    ) -> Result<Option<(Vec3, Vec<Vec3>)>, String> {
        let sum = |v: &Vec3| v.iter().sum::<f64>();
        // Everything is compared with this one, so it is read twice.
        let mut a = self.still(WHITE)?.0;
        let b = loop {
            match self.still(WHITE)? {
                (b, false) => break b,
                (b, true) => a = b,
            }
        };
        let first = if differ(&a, &b) <= ODD_WHITE {
            mean(a, b)
        } else {
            self.steps += 1;
            log!("the first white differed by {:.1}%, once more", differ(&a, &b) * 100.0);
            closest(a, b, self.still(WHITE)?.0)
        };
        let now = sum(&first) / sum(earlier.get_or_insert(first));
        if !(0.8..1.25).contains(&now) {
            log!("white is {:.0}% of what it was before the phone moved", now * 100.0);
            return Err(UNEVEN.into());
        }
        let mut prev = first;
        let mut out = Vec::with_capacity(patches.len());
        // Scales readings to the whites around them.
        let scale = |raws: &mut Vec<Vec3>, before: &Vec3, after: &Vec3, out: &mut Vec<Vec3>| {
            let all = raws.len() + 1;
            for (i, r) in raws.drain(..).enumerate() {
                let t = (i + 1) as f64 / all as f64;
                let here = sum(before) * (1.0 - t) + sum(after) * t;
                out.push(r.map(|x| x * sum(&first) / here));
            }
        };
        let mut chunks = patches.chunks(CHUNK);
        let mut chunk = chunks.next();
        while let Some(patches) = chunk {
            let done = out.len();
            // Not scaled yet.
            let mut raws = Vec::with_capacity(patches.len());
            for p in patches {
                loop {
                    let (r, moved) = self.still(*p)?;
                    if !moved {
                        raws.push(r);
                        break;
                    }
                    // White from the new position. The readings so far go with
                    // the white from the old one.
                    scale(&mut raws, &prev, &prev, &mut out);
                    self.steps += 1;
                    let (white, again) = self.still(WHITE)?;
                    prev = white;
                    if !again {
                        raws.push(r);
                        break;
                    }
                }
            }
            let (mut next, moved) = self.still(WHITE)?;
            if moved {
                scale(&mut raws, &prev, &prev, &mut out);
                prev = next;
            }
            let off = |v: &Vec3| (sum(v) / sum(&prev) - 1.0).abs();
            // One odd white would spoil all readings around it.
            if off(&next) > ODD_WHITE {
                self.steps += 1;
                let again = self.still(WHITE)?.0;
                log!(
                    "white changed by {:.1}%, now {:.1}%",
                    off(&next) * 100.0,
                    off(&again) * 100.0
                );
                if off(&again) < off(&next) {
                    next = again;
                }
            }
            if self.moved && !self.unsteady {
                if self.moves < MAX_MOVES {
                    return Ok(None);
                }
                log!("the phone moved a lot again, using the readings as they are");
                self.unsteady = true;
            }
            // Moved without a tilt, or the phone cannot tell. It is not known
            // when, so all readings since the last white are taken again.
            if off(&next) > JUMP && self.moves < MAX_MOVES {
                log!("white jumped, taking the last {} readings again", patches.len());
                self.moves += 1;
                self.steps += patches.len() as u32 + 1;
                out.truncate(done);
                prev = next;
                continue;
            }
            let ratio = sum(&next) / sum(&first);
            log!("white check: {:.1}% of the first white", ratio * 100.0);
            let limit = if self.jolts + self.moves > 0 {
                MAX_SHIFT
            } else {
                MAX_DRIFT
            };
            if !ratio.is_finite() || (ratio - 1.0).abs() > limit {
                return Err(UNEVEN.into());
            }
            scale(&mut raws, &prev, &next, &mut out);
            prev = next;
            chunk = chunks.next();
        }
        Ok(Some((first, out)))
    }
}

/// White readings that differ more than this are repeated.
const ODD_WHITE: f64 = 0.015;
/// Readings of the same colour may differ this much.
const ODD_COLOUR: f64 = 0.02;

/// Largest difference of two readings, relative to the strongest channel.
fn differ(a: &Vec3, b: &Vec3) -> f64 {
    let top = a.iter().chain(b).fold(1e-9, |m: f64, x| m.max(*x));
    a.iter().zip(b).map(|(x, y)| (x - y).abs() / top).fold(0.0, f64::max)
}

fn mean(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| (a[i] + b[i]) / 2.0)
}

/// The average of the two that agree best.
fn closest(a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let mut pairs = [(a, b), (a, c), (b, c)];
    pairs.sort_by(|p, q| differ(&p.0, &p.1).total_cmp(&differ(&q.0, &q.1)));
    mean(pairs[0].0, pairs[0].1)
}

/// Greys below this are too close to black to judge.
const JUDGE_FROM: u8 = 64;

/// Pairs of neighbouring greys (brightest first) that look wrong. The flag says
/// whether the pair is impossible: a grey darker than the one below it.
fn doubtful(levels: &[u8], raws: &[Vec3]) -> Vec<(usize, bool)> {
    let sum = |v: &Vec3| v.iter().sum::<f64>().max(1e-9);
    (1..levels.len())
        .filter_map(|i| {
            let ratio = sum(&raws[i - 1]) / sum(&raws[i]);
            // Local gamma between the two greys; about 2.2 on a normal display.
            let slope = ratio.ln() / (levels[i - 1] as f64 / levels[i] as f64).ln();
            let odd = levels[i] >= JUDGE_FROM && !(1.0..3.6).contains(&slope);
            (odd || ratio < 0.98).then_some((i, ratio < 0.98))
        })
        .collect()
}

impl<D: Display> Pass<'_, D> {
    /// The average of two readings of a colour. If they differ, a third decides
    /// which one was wrong.
    fn agree(&mut self, white: Vec3, patch: [u8; 3], a: Vec3, b: Vec3) -> Result<Vec3, String> {
        if differ(&a, &b) <= ODD_COLOUR {
            return Ok(mean(a, b));
        }
        log!(
            "{patch:?} read differently twice ({:.1}%), once more",
            differ(&a, &b) * 100.0
        );
        self.steps += steps_for(1);
        let (white2, r) = self.read_steady(&[patch])?;
        let scale = white.iter().sum::<f64>() / white2.iter().sum::<f64>();
        Ok(closest(a, b, r[0].map(|x| x * scale)))
    }

    /// Shows a correction and measures how good it is.
    fn check(&mut self, model: &Model, ramp: Ramp) -> Result<Checked, String> {
        self.display.set_ramp(&ramp)?;
        self.verifying = true;
        self.step = 0;
        self.steps = steps_for(VERIFY_LEVELS.len());
        let (white, mut r) = self.read_steady(&VERIFY_LEVELS.map(|l| [l; 3]))?;
        self.recheck(white, &VERIFY_LEVELS, &mut r)?;
        let greys: Vec<_> = VERIFY_LEVELS.into_iter().zip(r).collect();
        let quality = model.quality(white, &greys);
        Ok(Checked {
            ramp,
            white,
            greys,
            quality,
        })
    }

    /// Measures greys that do not fit their neighbours a second time.
    fn recheck(&mut self, white: Vec3, levels: &[u8], raws: &mut [Vec3]) -> Result<(), String> {
        let bad = doubtful(levels, raws);
        if bad.is_empty() {
            return Ok(());
        }
        // Either one of a pair may be the wrong one.
        let mut again: Vec<usize> = bad.iter().flat_map(|(i, _)| [i - 1, *i]).collect();
        again.dedup();
        log!(
            "greys that do not fit: {:?}, measuring again",
            again.iter().map(|i| levels[*i]).collect::<Vec<_>>()
        );
        self.steps += steps_for(again.len());
        let patches: Vec<_> = again.iter().map(|i| [levels[*i]; 3]).collect();
        let (white2, new) = self.read_steady(&patches)?;
        let scale = white.iter().sum::<f64>() / white2.iter().sum::<f64>();
        for (i, raw) in again.into_iter().zip(new) {
            raws[i] = raw.map(|x| x * scale);
        }
        let left = doubtful(levels, raws);
        if left.iter().any(|(_, impossible)| *impossible) {
            return Err(
                "Some greys measured darker than the ones below them, twice. Turn off dynamic contrast on \
                        the monitor, keep the phone still, and try again."
                    .into(),
            );
        }
        if !left.is_empty() {
            log!("still unusual after measuring again, using them as they are");
        }
        Ok(())
    }
}

/// A correction and how it measured.
struct Checked {
    ramp: Ramp,
    white: Vec3,
    greys: Vec<(u8, Vec3)>,
    quality: Quality,
}

/// More rounds than this only follow the noise.
const MAX_ROUNDS: u32 = 3;
/// Percent. The camera cannot see less.
const GOOD_ENOUGH: f64 = 0.2;

/// Greys measured again with the mixing matrix, to see they did not change.
const MIX_GREYS: [u8; 3] = [192, 128, 64];

impl<D: Display> Pass<'_, D> {
    /// Turns the matrix on and measures whether it does what it should. Windows
    /// reports success even where the graphics card ignores it. The inner error
    /// says why it must not be used.
    fn try_mix(
        &mut self,
        model: &Model,
        ramp: &Ramp,
        profile: &Profile,
        (before, aim): ([f64; 3], [f64; 3]),
        (white, greys): (Vec3, &[(u8, Vec3)]),
    ) -> Result<Result<[f64; 3], String>, String> {
        if let Err(e) = self.link.during(|| self.display.set_profile(Some(profile))) {
            return Ok(Err(e));
        }
        self.display.set_ramp(ramp)?;
        self.step = 0;
        self.steps = steps_for(3 + MIX_GREYS.len());
        let mut patches = vec![[255, 0, 0], [0, 255, 0], [0, 0, 255]];
        patches.extend(MIX_GREYS.map(|l| [l; 3]));
        let (white2, r) = self.read_steady(&patches)?;
        let Some(after) = model.strength(&[r[0], r[1], r[2]]) else {
            return Ok(Err("The check could not be read.".into()));
        };
        let old: Vec<_> = greys.iter().copied().filter(|g| MIX_GREYS.contains(&g.0)).collect();
        let new: Vec<_> = MIX_GREYS.into_iter().zip(r[3..].iter().copied()).collect();
        let (old, new) = (model.quality(white, &old).total(), model.quality(white2, &new).total());
        log!("strength {before:.3?} became {after:.3?}, grey error {old:.2} became {new:.2}");
        // At least half of the excess has to go.
        let worked = (0..3).all(|c| before[c] < TOO_STRONG * aim[c] || after[c] - aim[c] < (before[c] - aim[c]) * 0.5);
        Ok(if !worked {
            Err("This PC's graphics card did not apply the change.".into())
        } else if new > old + 1.5 || (0..3).any(|c| after[c] < before[c].min(aim[c]) - 0.1) {
            Err("Toning them down made other colours worse.".into())
        } else {
            Ok(after)
        })
    }
}

const CHUNK: usize = 7;

fn steps_for(patches: usize) -> u32 {
    (patches + 2 + patches.div_ceil(CHUNK)) as u32
}

/// Desktop side. On success the new ramp is active; on error the caller must
/// restore whatever was active before.
pub fn run_desktop<D: Display>(mut link: Link, display: &mut D, opts: Options) -> Result<Outcome, String> {
    let result = desktop_inner(&mut link, display, opts);
    match &result {
        Ok(o) => log!(
            "finished: before {:?}, after {:?}, warnings {:?}",
            o.before,
            o.after,
            o.warnings
        ),
        Err(e) => log!("session failed: {e}"),
    }
    let _ = match &result {
        Ok(o) => link.send(&ToPhone::Done {
            before: o.before,
            after: o.after,
        }),
        Err(message) => link.send(&ToPhone::Failed {
            message: message.clone(),
        }),
    };
    link.finish(display.phone_log());
    result
}

fn desktop_inner<D: Display>(link: &mut Link, display: &mut D, opts: Options) -> Result<Outcome, String> {
    const COLOURS: [[u8; 3]; 3] = [[255, 0, 0], [0, 255, 0], [0, 0, 255]];
    // The colours come twice, some time apart, to notice a bad reading.
    const FIRST: usize = 6;
    let mut patches: Vec<[u8; 3]> = COLOURS.to_vec();
    patches.extend(GRAY_LEVELS[..FIRST].iter().map(|l| [*l; 3]));
    patches.extend(COLOURS);
    patches.extend(GRAY_LEVELS[FIRST..].iter().map(|l| [*l; 3]));
    // Black needs the same long exposure as the darkest greys, and changing
    // the exposure takes the camera a few seconds.
    patches.push([0; 3]);
    let steps = steps_for(patches.len());
    let mut pass = Pass {
        link,
        display,
        step: 0,
        steps,
        verifying: false,
        down: None,
        last: None,
        jolt: false,
        jolts: 0,
        moved: false,
        again: false,
        moves: 0,
        unsteady: false,
    };

    let hello = ToPhone::Hello {
        protocol: PROTOCOL,
        task: Task::Calibrate,
        resume: true,
        pings: true,
        logs: true,
    };
    let device = match pass.ask(hello)? {
        ToDesktop::Hello {
            protocol: PROTOCOL,
            device,
            resume,
            logs,
        } => {
            pass.link.set_resumable(resume);
            pass.link.set_logs(logs);
            device.chars().take(60).collect::<String>()
        }
        _ => return Err("The two apps are different versions. Update both.".into()),
    };
    log!("phone connected: {device}; options {opts:?}");
    pass.display.progress(Stage::Aligning { device });
    pass.link.during(|| pass.display.set_profile(None))?;
    pass.display.set_ramp(&Ramp::identity())?;
    pass.display.show([255; 3])?;
    // The user may take as long as they like to line up the phone.
    let d = &*pass.display;
    match pass.link.recv(None, &|| d.cancelled()).map_err(net)? {
        ToDesktop::Begin => {}
        ToDesktop::Failed { message } => return Err(message),
        _ => return Err("The phone sent an unexpected answer.".into()),
    }
    let ToDesktop::Ready { camera, info } = pass.ask(ToPhone::Prepare)? else {
        return Err("The phone sent an unexpected answer.".into());
    };

    log!("camera ready: {info}; colour matrix {camera:.4?}");

    let (white, mut r) = pass.read_steady(&patches)?;
    let black = r.pop().ok_or("No readings.")?;
    let second: Vec<Vec3> = r.drain(3 + FIRST..6 + FIRST).collect();
    let mut primaries = [r[0], r[1], r[2]];
    for c in 0..3 {
        primaries[c] = pass.agree(white, COLOURS[c], r[c], second[c])?;
    }
    pass.recheck(white, &GRAY_LEVELS, &mut r[3..])?;
    let grays: Vec<_> = GRAY_LEVELS.into_iter().zip(r[3..].iter().copied()).collect();
    let m = Measurements {
        black,
        white,
        primaries,
        grays,
        camera,
    };
    let mut model = Model::new(&m, opts)?;
    if let Some(own) = pass.display.own_colours() {
        match model.use_known(&m, own) {
            Ok(()) => log!("the monitor's own colours {own:.3?} fit and are used"),
            Err(e) => log!("the monitor's own colours {own:.3?} are not used: {e}"),
        }
    }
    let model = model;
    let ramp = model.ramp();
    let sample = |c: usize| [0, 32, 64, 128, 192, 255].map(|i| ramp.0[c][i]);
    log!(
        "correction at 0/32/64/128/192/255: red {:?} green {:?} blue {:?}",
        sample(0),
        sample(1),
        sample(2)
    );
    if !ramp.is_valid() {
        return Err("The readings did not give a usable correction. Try again in a darker room.".into());
    }
    let compare: Vec<_> = m
        .grays
        .iter()
        .copied()
        .filter(|g| VERIFY_LEVELS.contains(&g.0))
        .collect();
    let before = model.quality(white, &compare);
    let strength = model.strength(&m.primaries);
    log!("red, green and blue compared with sRGB: {strength:.3?}");

    let mut best = pass.check(&model, ramp)?;
    log!("round 1: {:.3?}", best.quality);
    for round in 2..=MAX_ROUNDS {
        if best.quality.total() < GOOD_ENOUGH {
            break;
        }
        let Some(next) = model.refine(&best.ramp, best.white, &best.greys) else {
            break;
        };
        let next = pass.check(&model, next)?;
        log!("round {round}: {:.3?}", next.quality);
        let (new, old) = (next.quality.total(), best.quality.total());
        if new < old {
            best = next;
        } else {
            pass.display.set_ramp(&best.ramp)?;
        }
        // Not worth another one.
        if new > old * 0.85 {
            break;
        }
    }
    let Checked {
        ramp,
        white: white2,
        greys,
        quality: after,
    } = best;

    let mut warnings = Vec::new();
    if pass.unsteady {
        warnings.push(
            "The phone kept moving, so this may be less exact. Rest it on something steady and calibrate again.".into(),
        );
    }
    if after.total() >= before.total() {
        warnings
            .push("The check did not show an improvement, so this calibration was saved but not switched on.".into());
    }
    if opts.white == crate::calib::WhiteTarget::D65 && !model.has_camera_matrix() {
        warnings.push("This phone gave no colour data, so the white tint was left unchanged.".into());
    }
    if model.gain_limited {
        warnings.push(
            "The white tint was too strong to remove fully. Set the monitor's own colour \
                       temperature to 6500K first."
                .into(),
        );
    }
    let (mut profile, mut toned) = (model.profile(&m, None), None);
    // A monitor in its sRGB mode cannot show more than that.
    if opts.colours == Colours::P3 && strength.is_some_and(|s| s[0] < SURELY_STRONG && s[1] < SURELY_STRONG) {
        warnings.push(
            "This monitor shows no wide colours now. If its picture mode is sRGB, choose another one and calibrate \
             again. Otherwise choose sRGB in Settings."
                .into(),
        );
    }
    let aim = opts.colours.strength();
    let wanted = model.tone_down(&m);
    if let Some(wanted) = wanted {
        log!("toning down strong colours with {wanted:.4?}");
        let with = model.profile(&m, Some(wanted));
        match pass.try_mix(&model, &ramp, &with, (strength.unwrap_or(aim), aim), (white2, &greys))? {
            Ok(s) => (profile, toned) = (with, Some(s)),
            Err(why) => {
                log!("strong colours left as they are: {why}");
                pass.link.during(|| pass.display.set_profile(None))?;
                pass.display.set_ramp(&ramp)?;
                warnings.push(format!(
                    "Some colours are stronger than {} and were left that way. {why}",
                    opts.colours.name()
                ));
            }
        }
    }
    log!("profile: {profile:.4?}");
    Ok(Outcome {
        ramp,
        before,
        after,
        warnings,
        strength,
        profile: Some(profile),
        toned,
        options: opts,
    })
}

#[derive(Clone, PartialEq)]
pub enum PhoneEvent {
    /// Connected; show the alignment screen.
    Aligning,
    Measuring {
        step: u32,
        steps: u32,
        /// Not the first try, because the phone moved.
        again: bool,
    },
    /// Matching: point the phone at this display and press Start.
    Aim {
        display: String,
        /// Why the last try did not work.
        problem: Option<String>,
    },
    /// Matching: keep still.
    Matching { by_hand: bool },
}

/// How a session ended on the phone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Finished {
    Calibrated { before: Quality, after: Quality },
    Matched { difference: f64 },
}

/// Phone side. `begin` blocks until the user presses Start (false = cancelled).
pub fn run_phone<S: Sensor>(
    link: &mut Link,
    sensor: &mut S,
    device: &str,
    mut begin: impl FnMut() -> bool,
    mut event: impl FnMut(PhoneEvent),
    cancel: Cancel,
) -> Result<Finished, String> {
    loop {
        let msg = match link.recv::<ToPhone>(Some(Duration::from_secs(60)), cancel) {
            Ok(m) => m,
            Err(e) => {
                if cancel() {
                    // Otherwise the PC would wait for the phone to come back.
                    let _ = link.send(&ToDesktop::Failed {
                        message: "Cancelled on the phone.".into(),
                    });
                }
                return Err(net(e));
            }
        };
        let reply = match msg {
            ToPhone::Hello {
                protocol,
                task,
                resume,
                pings,
                logs,
            } => {
                link.send(&ToDesktop::Hello {
                    protocol: PROTOCOL,
                    device: device.into(),
                    resume: true,
                    logs: true,
                })
                .map_err(net)?;
                link.set_resumable(resume);
                link.set_pings(pings);
                link.set_logs(logs);
                if protocol != PROTOCOL {
                    return Err("The two apps are different versions. Update both.".into());
                }
                log!("connected to PC");
                if task == Task::Match {
                    continue;
                }
                event(PhoneEvent::Aligning);
                if begin() {
                    Ok(ToDesktop::Begin)
                } else {
                    Err("Cancelled on the phone.".into())
                }
            }
            ToPhone::Prepare => sensor.prepare().map(|camera| ToDesktop::Ready {
                camera,
                info: sensor.info(),
            }),
            ToPhone::Measure {
                id,
                expected,
                step,
                steps,
                again,
            } => {
                log!("asked for {step}/{steps}");
                event(PhoneEvent::Measuring { step, steps, again });
                sensor.read(expected).map(|raw| ToDesktop::Reading {
                    id,
                    raw,
                    info: sensor.info(),
                    gravity: sensor.gravity(),
                })
            }
            ToPhone::Aim { display } => {
                let mut problem = None;
                loop {
                    event(PhoneEvent::Aim {
                        display: display.clone(),
                        problem: problem.take(),
                    });
                    if !begin() {
                        break Err("Cancelled on the phone.".into());
                    }
                    event(PhoneEvent::Matching { by_hand: false });
                    match sensor.aim() {
                        Ok(camera) => {
                            break Ok(ToDesktop::Ready {
                                camera,
                                info: sensor.info(),
                            });
                        }
                        // Usually badly lined up, so let the user try again.
                        Err(e) => {
                            log!("not lined up: {e} {}", sensor.info());
                            problem = Some(e);
                        }
                    }
                }
            }
            ToPhone::Light { id, by_hand } => {
                event(PhoneEvent::Matching { by_hand });
                sensor.light().map(|raw| ToDesktop::Reading {
                    id,
                    raw,
                    info: sensor.info(),
                    gravity: None,
                })
            }
            ToPhone::Matched { difference } => {
                log!("brightness matched, largest difference {:.1}%", difference * 100.0);
                return Ok(Finished::Matched { difference });
            }
            ToPhone::Done { before, after } => {
                log!("finished: before {before:?}, after {after:?}");
                return Ok(Finished::Calibrated { before, after });
            }
            ToPhone::Failed { message } => return Err(message),
            // Only comes after the end.
            ToPhone::Log { .. } => continue,
        };
        match reply {
            Ok(m) => {
                link.send(&m).map_err(net)?;
                if let ToDesktop::Reading { id, .. } = m {
                    log!("answered {id}");
                }
            }
            Err(message) => {
                log!("stopping: {message} {}", sensor.info());
                let _ = link.send(&ToDesktop::Failed {
                    message: message.clone(),
                });
                return Err(message);
            }
        }
    }
}
