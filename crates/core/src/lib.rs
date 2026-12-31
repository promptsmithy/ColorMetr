//! Platform-independent parts of ColorMetr: calibration maths, the encrypted
//! link between the two apps, and the measurement session itself.

pub mod calib;
pub mod edid;
pub mod handover;
pub mod link;
pub mod log;
pub mod matching;
pub mod math;
pub mod profile;
pub mod relay;
pub mod session;
