//! Camera control: QR scanning, locked exposure and RAW measurements.

use crate::raw::{Bayer, CLIP_LEVEL, DARK, Shot, center_stats, exposure, middle, stale_for, steady};
use block2::RcBlock;
use colormetr_core::log;
use colormetr_core::math::{Mat3, Vec3};
use colormetr_core::session::Sensor;
use dispatch2::{DispatchQueue, DispatchQueueAttr};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_av_foundation::*;
use objc2_core_media::CMTime;
use objc2_core_motion::CMMotionManager;
use objc2_core_video::*;
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Longer than any exposure plus processing.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
/// Where the brightest colour should sit on white: bright but far from clipping.
const TARGET_LEVEL: f64 = 0.5;
/// Brightest part of the target area divided by the darkest. Lens shading and a
/// slight angle give about 1.2; a half-covered target is far above this.
const MAX_SPREAD: f64 = 1.5;
/// Base exposure. A multiple of 60, 120 and 240 Hz frames, so refresh and
/// backlight flicker average out.
const BASE_EXPOSURE: f64 = 1.0 / 30.0;
const MAX_EXPOSURE: f64 = 0.5;

struct PhotoIvars {
    done: Mutex<Sender<Result<Shot, String>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "CMPhotoDelegate"]
    #[ivars = PhotoIvars]
    struct PhotoDelegate;

    unsafe impl NSObjectProtocol for PhotoDelegate {}

    unsafe impl AVCapturePhotoCaptureDelegate for PhotoDelegate {
        #[unsafe(method(captureOutput:didFinishProcessingPhoto:error:))]
        fn finished(&self, _output: &AVCapturePhotoOutput, photo: &AVCapturePhoto, error: Option<&NSError>) {
            let result = match error {
                Some(e) => {
                    log!("photo failed: {} {} {}", e.domain(), e.code(), e.localizedDescription());
                    Err(format!(
                        "The camera could not take a reading: {}",
                        e.localizedDescription()
                    ))
                }
                None => read_photo(photo),
            };
            let _ = self.ivars().done.lock().unwrap().send(result);
        }
    }
);

struct ScanIvars {
    found: Box<dyn Fn(String) + Send>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "CMScanDelegate"]
    #[ivars = ScanIvars]
    struct ScanDelegate;

    unsafe impl NSObjectProtocol for ScanDelegate {}

    unsafe impl AVCaptureMetadataOutputObjectsDelegate for ScanDelegate {
        #[unsafe(method(captureOutput:didOutputMetadataObjects:fromConnection:))]
        fn scanned(&self, _: &AVCaptureMetadataOutput, objects: &NSArray<AVMetadataObject>, _: &AVCaptureConnection) {
            for o in objects.iter() {
                if let Some(code) = o.downcast_ref::<AVMetadataMachineReadableCodeObject>()
                    && let Some(text) = unsafe { code.stringValue() }
                {
                    (self.ivars().found)(text.to_string());
                }
            }
        }
    }
);

type Dict = NSDictionary<AnyObject, AnyObject>;

fn entry(d: &Dict, key: &str) -> Option<Retained<AnyObject>> {
    d.objectForKey(&NSString::from_str(key))
}

/// A number, or a list of numbers.
fn numbers(v: Option<Retained<AnyObject>>) -> Vec<f64> {
    let Some(v) = v else { return Vec::new() };
    if let Some(n) = v.downcast_ref::<NSNumber>() {
        return vec![n.doubleValue()];
    }
    v.downcast_ref::<NSArray>()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.downcast_ref::<NSNumber>().map(|n| n.doubleValue()))
                .collect()
        })
        .unwrap_or_default()
}

fn mean(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// XYZ -> camera matrix for daylight (illuminant 21 is D65).
fn color_matrix(dng: &Dict) -> Option<Mat3> {
    let get = |i: u8| {
        let m = numbers(entry(dng, &format!("ColorMatrix{i}")));
        let light = numbers(entry(dng, &format!("CalibrationIlluminant{i}")))
            .first()
            .copied();
        (m.len() == 9).then(|| (light, std::array::from_fn(|r| std::array::from_fn(|c| m[r * 3 + c]))))
    };
    let (one, two) = (get(1), get(2));
    [&one, &two]
        .into_iter()
        .flatten()
        .find(|m| m.0 == Some(21.0))
        .or(two.as_ref())
        .or(one.as_ref())
        .map(|m| m.1)
}

fn bayer_cell(format: u32) -> Option<[usize; 4]> {
    Some(match format {
        f if f == kCVPixelFormatType_14Bayer_RGGB => [0, 1, 1, 2],
        f if f == kCVPixelFormatType_14Bayer_BGGR => [2, 1, 1, 0],
        f if f == kCVPixelFormatType_14Bayer_GRBG => [1, 0, 2, 1],
        f if f == kCVPixelFormatType_14Bayer_GBRG => [1, 2, 0, 1],
        _ => return None,
    })
}

fn read_photo(photo: &AVCapturePhoto) -> Result<Shot, String> {
    let buffer = unsafe { photo.pixelBuffer() }.ok_or("The camera returned no image data.")?;
    let meta = unsafe { photo.metadata() };
    let dng = meta.objectForKey(&NSString::from_str("{DNG}"));
    let dng = dng
        .as_ref()
        .and_then(|d| d.downcast_ref::<NSDictionary>())
        .ok_or("The camera gave no RAW details.")?;
    if entry(dng, "BlackLevel").is_none() || entry(dng, "WhiteLevel").is_none() {
        let keys: Vec<_> = dng
            .allKeys()
            .iter()
            .filter_map(|k| k.downcast_ref::<NSString>().map(|s| s.to_string()))
            .collect();
        log!("RAW details available: {keys:?}");
    }
    let black = mean(&numbers(entry(dng, "BlackLevel"))).ok_or("The camera gave no black level.")?;
    let white = mean(&numbers(entry(dng, "WhiteLevel"))).ok_or("The camera gave no white level.")?;
    let cell = bayer_cell(CVPixelBufferGetPixelFormatType(&buffer)).ok_or("Unsupported RAW format.")?;
    let (width, height) = (CVPixelBufferGetWidth(&buffer), CVPixelBufferGetHeight(&buffer));
    let stride = CVPixelBufferGetBytesPerRow(&buffer) / 2;

    let flags = CVPixelBufferLockFlags::ReadOnly;
    if unsafe { CVPixelBufferLockBaseAddress(&buffer, flags) } != 0 {
        return Err("The camera image could not be read.".into());
    }
    let base = CVPixelBufferGetBaseAddress(&buffer) as *const u16;
    let stats = if base.is_null() || height == 0 {
        None
    } else {
        // SAFETY: the buffer is locked and holds `height` rows of `stride` 16-bit pixels.
        let data = unsafe { std::slice::from_raw_parts(base, stride * height) };
        center_stats(&Bayer {
            data,
            width,
            height,
            stride,
            cell,
            black,
            white,
        })
    };
    unsafe { CVPixelBufferUnlockBaseAddress(&buffer, flags) };
    let exif = meta.objectForKey(&NSString::from_str("{Exif}"));
    let exif = exif.as_ref().and_then(|d| d.downcast_ref::<NSDictionary>());
    let seconds = exif
        .and_then(|d| numbers(entry(d, "ExposureTime")).first().copied())
        .filter(|t| *t > 0.0);
    Ok(Shot {
        seconds,
        stats: stats.ok_or("The camera image could not be read.")?,
        matrix: color_matrix(dng),
        details: format!("{width}x{height} cell {cell:?} black {black:.0} white {white:.0}"),
    })
}

/// AVFoundation capture objects may be used from any one thread at a time.
#[derive(Clone)]
struct Handles {
    session: Retained<AVCaptureSession>,
    device: Retained<AVCaptureDevice>,
    photo: Retained<AVCapturePhotoOutput>,
    motion: Retained<CMMotionManager>,
}
unsafe impl Send for Handles {}

pub struct Camera {
    h: Handles,
    queue: dispatch2::DispatchRetained<DispatchQueue>,
    // The metadata output keeps only a weak reference.
    _scan: Retained<ScanDelegate>,
}

impl Camera {
    pub fn open(found: impl Fn(String) + Send + 'static) -> Result<Self, String> {
        unsafe {
            let video = AVMediaTypeVideo.ok_or("No camera.")?;
            // A single fixed lens: multi-lens cameras may switch while measuring.
            let device = AVCaptureDevice::defaultDeviceWithDeviceType_mediaType_position(
                AVCaptureDeviceTypeBuiltInWideAngleCamera,
                Some(video),
                AVCaptureDevicePosition::Back,
            )
            .ok_or("This device has no usable camera.")?;
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
                .map_err(|e| e.localizedDescription().to_string())?;
            let session = AVCaptureSession::new();
            let photo = AVCapturePhotoOutput::new();
            let codes = AVCaptureMetadataOutput::new();
            session.beginConfiguration();
            session.setSessionPreset(AVCaptureSessionPresetPhoto);
            let ok = session.canAddInput(&input) && {
                session.addInput(&input);
                session.canAddOutput(&photo) && session.canAddOutput(&codes)
            };
            if !ok {
                session.commitConfiguration();
                return Err("The camera could not be set up.".into());
            }
            session.addOutput(&photo);
            session.addOutput(&codes);
            // Zero shutter lag could hand us a frame from before the patch changed.
            if photo.respondsToSelector(sel!(isZeroShutterLagSupported)) && photo.isZeroShutterLagSupported() {
                photo.setZeroShutterLagEnabled(false);
            }
            let queue = DispatchQueue::new("colormetr.camera", DispatchQueueAttr::SERIAL);
            let scan = ScanDelegate::alloc().set_ivars(ScanIvars { found: Box::new(found) });
            let scan: Retained<ScanDelegate> = msg_send![super(scan), init];
            codes.setMetadataObjectsDelegate_queue(Some(ProtocolObject::from_ref(&*scan)), Some(&queue));
            if codes
                .availableMetadataObjectTypes()
                .containsObject(AVMetadataObjectTypeQRCode)
            {
                codes.setMetadataObjectTypes(Some(&NSArray::from_slice(&[AVMetadataObjectTypeQRCode])));
            }
            session.commitConfiguration();
            Ok(Camera {
                h: Handles {
                    session,
                    device,
                    photo,
                    motion: CMMotionManager::new(),
                },
                queue,
                _scan: scan,
            })
        }
    }

    pub fn preview(&self) -> Option<Retained<AVCaptureVideoPreviewLayer>> {
        unsafe {
            let layer = AVCaptureVideoPreviewLayer::layerWithSession(&self.h.session);
            if let Some(g) = AVLayerVideoGravityResizeAspectFill {
                layer.setVideoGravity(g);
            }
            Some(layer)
        }
    }

    /// Starts in normal automatic mode, for scanning and lining up.
    pub fn start(&self) {
        let h = self.h.clone();
        self.queue.exec_async(move || {
            let h = h;
            unsafe {
                if h.device.lockForConfiguration().is_ok() {
                    if h.device.isFocusModeSupported(AVCaptureFocusMode::ContinuousAutoFocus) {
                        h.device.setFocusMode(AVCaptureFocusMode::ContinuousAutoFocus);
                    }
                    if h.device
                        .isExposureModeSupported(AVCaptureExposureMode::ContinuousAutoExposure)
                    {
                        h.device.setExposureMode(AVCaptureExposureMode::ContinuousAutoExposure);
                    }
                    h.device.unlockForConfiguration();
                }
                h.session.startRunning();
            }
        });
    }

    pub fn stop(&self) {
        let h = self.h.clone();
        self.queue.exec_async(move || {
            let h = h;
            unsafe {
                h.motion.stopDeviceMotionUpdates();
                h.session.stopRunning()
            }
        });
    }

    pub fn sensor(&self) -> CameraSensor {
        CameraSensor {
            h: self.h.clone(),
            iso: 0.0,
            base: BASE_EXPOSURE,
            info: String::new(),
            current: None,
            lined_up: false,
            white_time: BASE_EXPOSURE,
        }
    }
}

pub struct CameraSensor {
    h: Handles,
    iso: f32,
    /// Exposure time used for white, in seconds.
    base: f64,
    info: String,
    /// Exposure time and ISO set last.
    current: Option<(f64, f32)>,
    /// Matching: camera settings are fixed, only the exposure time may change.
    lined_up: bool,
    /// Matching: exposure time that suited the last white.
    white_time: f64,
}

fn wait(rx: Receiver<()>) -> Result<(), String> {
    rx.recv_timeout(CAPTURE_TIMEOUT)
        .map_err(|_| "The camera stopped responding. Keep the app open while measuring.".into())
}

impl CameraSensor {
    fn note(&mut self, shot: &Shot, wanted: f64, shots: u32) {
        let (time, iso) = unsafe { (self.h.device.exposureDuration().seconds(), self.h.device.ISO()) };
        let s = &shot.stats;
        let recorded = shot.seconds.map_or("none".into(), |t| format!("{:.1}ms", t * 1000.0));
        self.info = format!(
            "[exposure asked {:.1}ms photo {recorded} camera {:.1}ms iso {iso:.0} shots {shots} \
             level {:.4} {:.4} {:.4} clipped {:.2}% spread {:.3} {}]",
            wanted * 1000.0,
            time * 1000.0,
            s.mean[0],
            s.mean[1],
            s.mean[2],
            s.clipped * 100.0,
            s.spread,
            shot.details
        );
    }

    /// Takes a trustworthy photo at this exposure. Returns it with the exposure
    /// time it was really taken with.
    fn shoot(&mut self, seconds: f64) -> Result<(Shot, f64), String> {
        let setting = (seconds, self.iso);
        let changed = self.current != Some(setting);
        if changed {
            self.current = None;
            self.expose(seconds, self.iso)?;
        }
        let (shot, shots) = steady(seconds, changed, || self.capture())?;
        self.current = Some(setting);
        self.note(&shot, seconds, shots);
        let actual = exposure(shot.seconds, unsafe { self.h.device.exposureDuration().seconds() });
        Ok((shot, actual))
    }

    /// A well exposed photo of white, changing nothing but the exposure time.
    fn white(&mut self) -> Result<(Shot, f64), String> {
        for _ in 0..8 {
            let (shot, actual) = self.shoot(self.white_time)?;
            let peak = shot.stats.mean.into_iter().fold(0.0, f64::max);
            // Steps of two keep whole frames of 60, 120 and 240 Hz where possible.
            if (shot.stats.clipped >= 0.001 || peak >= CLIP_LEVEL) && self.white_time > BASE_EXPOSURE / 16.5 {
                self.white_time /= 2.0;
            } else if peak < 0.2 && self.white_time < MAX_EXPOSURE / 2.0 {
                self.white_time *= 2.0;
            } else if shot.stats.clipped >= 0.001 || peak >= CLIP_LEVEL {
                break;
            } else {
                return Ok((shot, actual));
            }
        }
        Err(
            "The camera could not find a good exposure for this display. Check that it points at the white square."
                .into(),
        )
    }

    fn configure(&self, f: impl FnOnce(&AVCaptureDevice)) -> Result<(), String> {
        unsafe {
            self.h
                .device
                .lockForConfiguration()
                .map_err(|_| "Another app is using the camera.".to_string())?;
            f(&self.h.device);
            self.h.device.unlockForConfiguration();
        }
        Ok(())
    }

    fn expose(&self, seconds: f64, iso: f32) -> Result<(), String> {
        let (tx, rx) = channel();
        self.configure(|d| unsafe {
            let f = d.activeFormat();
            // Out-of-range values would crash the app.
            let (lo, hi) = (f.minExposureDuration(), f.maxExposureDuration());
            let t = CMTime::with_seconds(seconds, 1_000_000);
            let t = if t.seconds() < lo.seconds() {
                lo
            } else if t.seconds() > hi.seconds() {
                hi
            } else {
                t
            };
            let done = RcBlock::new(move |_: CMTime| {
                let _ = tx.send(());
            });
            d.setExposureModeCustomWithDuration_ISO_completionHandler(
                t,
                iso.clamp(f.minISO(), f.maxISO()),
                Some(&done),
            );
        })?;
        wait(rx)
    }

    fn capture(&self) -> Result<Shot, String> {
        // Frees what iOS made for this photo now, not when the session ends.
        autoreleasepool(|_| self.photo())
    }

    fn photo(&self) -> Result<Shot, String> {
        unsafe {
            let formats = self.h.photo.availableRawPhotoPixelFormatTypes();
            let format = formats
                .iter()
                .map(|n| n.unsignedIntValue())
                .find(|f| bayer_cell(*f).is_some())
                .ok_or_else(|| {
                    let all: Vec<_> = formats
                        .iter()
                        .map(|n| format!("{:08x}", n.unsignedIntValue()))
                        .collect();
                    log!("no usable RAW format, camera offers {all:?}");
                    "This iPhone's camera does not offer RAW capture, which ColorMetr needs.".to_string()
                })?;
            let settings = AVCapturePhotoSettings::photoSettingsWithRawPixelFormatType(format);
            let out = &self.h.photo;
            // iOS 18+, and not in every region.
            if out.respondsToSelector(sel!(isShutterSoundSuppressionSupported))
                && out.isShutterSoundSuppressionSupported()
            {
                settings.setShutterSoundSuppressionEnabled(true);
            }
            let (tx, rx) = channel();
            let delegate = PhotoDelegate::alloc().set_ivars(PhotoIvars { done: Mutex::new(tx) });
            let delegate: Retained<PhotoDelegate> = msg_send![super(delegate), init];
            out.capturePhotoWithSettings_delegate(&settings, ProtocolObject::from_ref(&*delegate));
            let result = rx
                .recv_timeout(CAPTURE_TIMEOUT)
                .unwrap_or_else(|_| Err("The camera stopped responding. Keep the app open while measuring.".into()));
            if result.is_err() && (!self.h.session.isRunning() || self.h.session.isInterrupted()) {
                log!("the camera is not running any more: {:?}", result.as_ref().err());
                return Err(
                    "The iPhone interrupted the camera. This happens when you switch apps or get a call. \
                            Keep ColorMetr open while measuring and try again."
                        .into(),
                );
            }
            result
        }
    }
}

impl Sensor for CameraSensor {
    fn info(&self) -> String {
        self.info.clone()
    }

    fn gravity(&self) -> Option<Vec3> {
        let g = autoreleasepool(|_| Some(unsafe { self.h.motion.deviceMotion()?.gravity() }))?;
        Some([g.x, g.y, g.z])
    }

    fn prepare(&mut self) -> Result<Option<Mat3>, String> {
        // Ends when the app leaves the measurement, see `Camera::stop`.
        unsafe {
            self.h.motion.setDeviceMotionUpdateInterval(0.02);
            self.h.motion.startDeviceMotionUpdates();
        }
        let (tx, rx) = channel();
        self.current = None;
        let mut waiting = false;
        self.configure(|d| unsafe {
            // Focused far away on purpose: the blur hides the pixel grid (moire).
            if d.isLockingFocusWithCustomLensPositionSupported() {
                let done = RcBlock::new(move |_: CMTime| {
                    let _ = tx.send(());
                });
                d.setFocusModeLockedWithLensPosition_completionHandler(1.0, Some(&done));
                waiting = true;
            } else if d.isFocusModeSupported(AVCaptureFocusMode::Locked) {
                d.setFocusMode(AVCaptureFocusMode::Locked);
            }
            if d.isWhiteBalanceModeSupported(AVCaptureWhiteBalanceMode::Locked) {
                d.setWhiteBalanceMode(AVCaptureWhiteBalanceMode::Locked);
            }
        })?;
        if waiting {
            wait(rx)?;
        }

        let f = unsafe { self.h.device.activeFormat() };
        let (min_iso, max_iso) = unsafe { (f.minISO() as f64, f.maxISO() as f64) };
        // Light gathered relative to the base exposure at the lowest ISO.
        let mut gain = 2.0f64;
        for _ in 0..8 {
            // Prefer low ISO; shorten the exposure only when that is still too bright.
            let halvings = if gain < 1.0 {
                (-gain.log2()).ceil().min(3.0)
            } else {
                0.0
            };
            self.base = BASE_EXPOSURE / halvings.exp2();
            self.iso = (min_iso * gain * halvings.exp2()).clamp(min_iso, max_iso) as f32;
            let (shot, _) = self.shoot(self.base)?;
            log!("finding exposure: {}", self.info);
            let peak = shot.stats.mean.into_iter().fold(0.0, f64::max);
            if (0.35..0.65).contains(&peak) && shot.stats.clipped < 0.001 {
                if shot.stats.spread > MAX_SPREAD {
                    return Err("The white square does not fill the target box evenly. Point the phone \
                                straight at the circles and try again."
                        .into());
                }
                return Ok(shot.matrix);
            }
            let step = if peak >= CLIP_LEVEL || shot.stats.clipped >= 0.001 {
                0.3
            } else {
                TARGET_LEVEL / peak.max(0.01)
            };
            gain = (gain * step).clamp(0.125, max_iso / min_iso);
        }
        Err(
            "The camera could not find a good exposure. Check that it points at the white square, 25 to 35 cm away."
                .into(),
        )
    }

    fn aim(&mut self) -> Result<Option<Mat3>, String> {
        if !self.lined_up {
            let matrix = self.prepare()?;
            self.lined_up = true;
            self.white_time = self.base;
            return Ok(matrix);
        }
        // Keep focus and ISO: only then can the displays be compared.
        self.current = None;
        if self.white()?.0.stats.spread > MAX_SPREAD {
            return Err(
                "The white square does not fill the target box evenly. Point the phone straight at the \
                        circles and try again."
                    .into(),
            );
        }
        Ok(None)
    }

    fn light(&mut self) -> Result<Vec3, String> {
        let (shot, actual) = self.white()?;
        Ok(shot.stats.mean.map(|x| x * BASE_EXPOSURE / actual))
    }

    fn read(&mut self, expected: f64) -> Result<Vec3, String> {
        // Dark patches get a longer exposure, in whole multiples of the base.
        let limit = (MAX_EXPOSURE / self.base).floor();
        let mut times = (0.7 / expected.max(1e-3)).floor().clamp(1.0, limit);
        let start = Instant::now();
        loop {
            let seconds = self.base * times;
            // The camera may hand out a photo it already had. With a long
            // exposure that one began while the last patch was still visible.
            if self.current == Some((seconds, self.iso)) {
                std::thread::sleep(stale_for(seconds));
            }
            let (shot, actual) = self.shoot(seconds)?;
            if shot.stats.clipped > 0.001 {
                if times <= 1.0 {
                    return Err(
                        "The screen got brighter while measuring. Turn off automatic brightness and try again.".into(),
                    );
                }
                times = (times / 3.0).floor().max(1.0);
                continue;
            }
            let light = |s: &Shot| s.stats.mean.map(|x| x * self.base / actual);
            let mut all = vec![light(&shot)];
            // There is little light in dark patches, so take the middle of three.
            while seconds >= DARK && all.len() < 3 {
                std::thread::sleep(Duration::from_secs_f64(seconds * 1.1));
                let next = self.capture()?;
                let same = |t: f64| (t / actual - 1.0).abs() < 0.2 || shot.seconds == next.seconds;
                if next.seconds.is_none_or(same) {
                    all.push(light(&next));
                } else {
                    break;
                }
            }
            let result = middle(&all);
            self.info.push_str(&format!(
                " photos {} camera took {} ms",
                all.len(),
                start.elapsed().as_millis()
            ));
            return Ok(result);
        }
    }
}
