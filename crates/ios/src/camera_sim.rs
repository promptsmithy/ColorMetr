//! The iOS Simulator has no camera. This stand-in answers like a phone aimed at
//! a slightly blue display, so pairing and the interface can be tested.
//! It is never part of the real app.

use colormetr_core::math::{self, Mat3, Vec3};
use colormetr_core::session::Sensor;
use objc2::rc::Retained;
use objc2_av_foundation::AVCaptureVideoPreviewLayer;

#[derive(Default)]
pub struct Camera {
    reads: u32,
    /// Displays lined up with so far, when matching brightness.
    aimed: u32,
    bright: f64,
}

impl Camera {
    pub fn open(_: impl Fn(String) + Send + 'static) -> Result<Self, String> {
        Ok(Self::default())
    }
    pub fn preview(&self) -> Option<Retained<AVCaptureVideoPreviewLayer>> {
        None
    }
    pub fn start(&self) {}
    pub fn stop(&self) {}
    pub fn sensor(&self) -> Camera {
        Self::default()
    }
}

impl Sensor for Camera {
    fn prepare(&mut self) -> Result<Option<Mat3>, String> {
        Ok(Some([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]))
    }
    /// The second display is brighter and slowly turned down, as if by hand.
    fn aim(&mut self) -> Result<Option<Mat3>, String> {
        self.aimed += 1;
        self.bright = if self.aimed == 2 { 1.35 } else { 1.0 };
        Ok(None)
    }
    fn light(&mut self) -> Result<Vec3, String> {
        std::thread::sleep(std::time::Duration::from_millis(500));
        self.bright = (self.bright * 0.985).max(1.0);
        Ok([0.4 * self.bright; 3])
    }
    fn read(&mut self, expected: f64) -> Result<Vec3, String> {
        std::thread::sleep(std::time::Duration::from_millis(100));
        self.reads += 1;
        // The desktop always asks for white twice, red, green, blue first, and the colours
        // once more later.
        let lin = match self.reads {
            3 | 13 => [0.9, 0.0, 0.0],
            4 | 14 => [0.0, 0.95, 0.0],
            5 | 15 => [0.0, 0.0, 1.0],
            // First pass has uneven gamma; the check pass is already corrected.
            1..=30 => [
                0.9 * expected.powf(1.12),
                0.95 * expected.powf(1.04),
                expected.powf(0.94),
            ],
            _ => [expected * 0.98, expected * 0.98, expected * 0.98],
        };
        Ok(math::mul(
            &[
                [0.4124, 0.3576, 0.1805],
                [0.2126, 0.7152, 0.0722],
                [0.0193, 0.1192, 0.9505],
            ],
            lin,
        ))
    }
}
