//! A short sound and a vibration, because the phone's screen is hard to see
//! while it faces the monitor. The silent switch mutes the sound only.

use objc2_foundation::{NSString, NSURL};
use std::ffi::c_void;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Signal {
    Done,
    Problem,
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioServicesCreateSystemSoundID(file: *const c_void, sound: *mut u32) -> i32;
    fn AudioServicesPlaySystemSound(sound: u32);
}

/// `kSystemSoundID_Vibrate`
const VIBRATE: u32 = 0xFFF;
const RATE: u32 = 44_100;

pub fn play(signal: Signal) {
    static SOUNDS: [OnceLock<Option<u32>>; 2] = [const { OnceLock::new() }; 2];
    let sound = SOUNDS[signal as usize].get_or_init(|| load(signal));
    colormetr_core::log!("signal: {signal:?}, sound ready: {}", sound.is_some());
    // SAFETY: both numbers are valid sounds.
    unsafe {
        if let Some(s) = sound {
            AudioServicesPlaySystemSound(*s);
        }
        AudioServicesPlaySystemSound(VIBRATE);
    }
}

fn load(signal: Signal) -> Option<u32> {
    // Rising for good news, falling for bad.
    let notes = match signal {
        Signal::Done => [784.0, 1174.7],
        Signal::Problem => [440.0, 329.6],
    };
    let path = std::env::temp_dir().join(format!("{signal:?}.wav"));
    std::fs::write(&path, wav(notes)).ok()?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
    let mut id = 0;
    // SAFETY: an NSURL can be used as the CFURL expected here.
    let status = unsafe { AudioServicesCreateSystemSoundID((&raw const *url).cast(), &mut id) };
    (status == 0).then_some(id)
}

/// Two soft bell-like notes as a mono 16-bit WAV file.
fn wav(notes: [f64; 2]) -> Vec<u8> {
    const GAP: f64 = 0.16;
    let count = (RATE as f64 * 0.8) as u32;
    let bytes = count * 2;
    let mut out = Vec::with_capacity(44 + bytes as usize);
    out.extend(b"RIFF");
    out.extend((36 + bytes).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // uncompressed
    out.extend(1u16.to_le_bytes()); // one channel
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(bytes.to_le_bytes());
    for i in 0..count {
        let t = i as f64 / RATE as f64;
        let mut v = 0.0;
        for (n, hz) in notes.iter().enumerate() {
            let t = t - n as f64 * GAP;
            if t > 0.0 {
                // A quick start and slow fade avoid clicks.
                v += (t / 0.008).min(1.0) * (-7.0 * t).exp() * (std::f64::consts::TAU * hz * t).sin();
            }
        }
        let end = ((count - i) as f64 / 2000.0).min(1.0);
        let sample = (v * end * 0.45).clamp(-1.0, 1.0) * i16::MAX as f64;
        out.extend((sample as i16).to_le_bytes());
    }
    out
}
