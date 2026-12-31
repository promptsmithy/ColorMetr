//! The single screen of the app: camera on top, instructions below.

use crate::camera::Camera;
use crate::signal::{self, Signal};
use block2::RcBlock;
use colormetr_core::calib::Quality;
use colormetr_core::handover::give_log;
use colormetr_core::link::{Link, Pairing};
use colormetr_core::log;
use colormetr_core::session::{Finished, PhoneEvent, run_phone};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_av_foundation::{AVCaptureDevice, AVCaptureVideoPreviewLayer, AVMediaTypeVideo};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSDictionary, NSObjectProtocol, NSProcessInfo, NSSet, NSString, NSURL};
use objc2_quartz_core::{CAShapeLayer, kCACornerCurveContinuous, kCALineCapRound};
use objc2_ui_kit::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};

#[derive(Clone, PartialEq)]
enum Screen {
    Scan,
    NoCamera,
    Connecting,
    Align,
    Measuring {
        step: u32,
        steps: u32,
        again: bool,
    },
    Aim {
        display: String,
        problem: Option<String>,
    },
    Matching {
        by_hand: bool,
    },
    Done {
        text: String,
        /// Of a calibration: before and after.
        values: Option<(Quality, Quality)>,
    },
    Failed(String),
}

/// Covers the camera picture when there is nothing to aim at. Never while
/// measuring, because the user has to see whether the phone still points right.
struct Stage {
    view: Retained<UIView>,
    /// Soft disc behind the icon.
    disc: Retained<UIView>,
    icon: Retained<UIImageView>,
    busy: Retained<UIActivityIndicatorView>,
    tiles: [Tile; 2],
}

/// One result: its name, the new value and the old one.
struct Tile {
    view: Retained<UIView>,
    value: Retained<UILabel>,
    was: Retained<UILabel>,
}

/// The target box. Its outline fills up while measuring.
struct Progress {
    track: Retained<CAShapeLayer>,
    done: Retained<CAShapeLayer>,
    text: Retained<UILabel>,
}

struct Ui {
    window: Retained<UIWindow>,
    share: Retained<UIButton>,
    preview: Retained<UIView>,
    layer: RefCell<Option<Retained<AVCaptureVideoPreviewLayer>>>,
    target: Retained<UIView>,
    /// Holds the text, and the bars that show how far along this is.
    card: Retained<UIView>,
    bars: Vec<Retained<UIView>>,
    title: Retained<UILabel>,
    detail: Retained<UILabel>,
    stage: Stage,
    progress: Progress,
    button: Retained<UIButton>,
    cancel: Retained<UIButton>,
    camera: RefCell<Option<Camera>>,
    screen: RefCell<Screen>,
    /// Last step shown, and whether the PC is already checking its result.
    step: Cell<(u32, bool)>,
    /// Pressing Start sends `true` to the session thread.
    begin: RefCell<Option<Sender<bool>>>,
    stop: RefCell<Arc<AtomicBool>>,
    /// Increases per session, so late messages from an old one are ignored.
    run: Cell<u32>,
}

thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
}

fn with_ui(f: impl FnOnce(&Ui)) {
    UI.with(|u| {
        if let Some(u) = u.get() {
            f(u)
        }
    });
}

fn on_main(f: impl FnOnce(&Ui) + Send + 'static) {
    DispatchQueue::main().exec_async(move || with_ui(f));
}

define_class!(
    #[unsafe(super(UIResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "CMAppDelegate"]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}
    unsafe impl UIApplicationDelegate for AppDelegate {}
);

define_class!(
    #[unsafe(super(UIResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "CMSceneDelegate"]
    struct SceneDelegate;

    unsafe impl NSObjectProtocol for SceneDelegate {}

    unsafe impl UISceneDelegate for SceneDelegate {
        #[unsafe(method(scene:willConnectToSession:options:))]
        fn connect(&self, scene: &UIScene, _: &UISceneSession, options: &UISceneConnectionOptions) {
            let Some(scene) = scene.downcast_ref::<UIWindowScene>() else {
                return;
            };
            build(self.mtm(), scene);
            // The generated binding wrongly assumes this is never nil.
            let links: Option<Retained<NSSet<UIOpenURLContext>>> = unsafe { msg_send![options, URLContexts] };
            if let Some(links) = links {
                open_links(&links);
            }
        }

        #[unsafe(method(scene:openURLContexts:))]
        fn open(&self, _: &UIScene, contexts: &NSSet<UIOpenURLContext>) {
            open_links(contexts);
        }

        #[unsafe(method(sceneDidBecomeActive:))]
        fn active(&self, _: &UIScene) {
            with_ui(|ui| {
                if *ui.screen.borrow() == Screen::NoCamera {
                    request_camera();
                }
            });
        }
    }

    unsafe impl UIWindowSceneDelegate for SceneDelegate {}
);

fn log_path() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Documents/ColorMetr-iPhone-log.txt")
}

/// Outside Documents, so it does not show up in the Files app.
/// Versions before 0.4.15 kept the log code here.
fn old_code_path() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Library/log-code.txt")
}

/// Model and system version, such as "iPhone16,2, iOS 26.1". Not the phone's name.
fn device() -> String {
    // SAFETY: `uname` fills the struct with NUL-terminated text.
    let model = unsafe {
        let mut u: libc::utsname = std::mem::zeroed();
        libc::uname(&mut u);
        std::ffi::CStr::from_ptr(u.machine.as_ptr())
            .to_string_lossy()
            .into_owned()
    };
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    format!("{model}, iOS {}.{}.{}", v.majorVersion, v.minorVersion, v.patchVersion)
}

pub fn launch() {
    use objc2::ClassType;
    let mtm = MainThreadMarker::new().expect("starts on the main thread");
    log::init(
        log_path(),
        &format!("ColorMetr {} on {}", env!("CARGO_PKG_VERSION"), device()),
    );
    let _ = std::fs::remove_file(old_code_path());
    // The class is looked up by name from Info.plist, so register it first.
    let _ = SceneDelegate::class();
    UIApplication::main(None, Some(&NSString::from_class(AppDelegate::class())), mtm);
}

/// The system Camera app can open pairing codes too.
fn open_links(contexts: &NSSet<UIOpenURLContext>) {
    for c in contexts.iter() {
        if let Some(url) = c.URL().absoluteString() {
            let url = url.to_string();
            // Any website can have such a link.
            if Pairing::parse(&url).is_some_and(|p| p.nearby()) {
                on_main(move |ui| ui.found(&url));
            } else {
                log!("a link was ignored, it does not lead to a device nearby");
            }
        }
    }
}

fn request_camera() {
    // The Simulator has no camera to ask for.
    if cfg!(target_abi = "sim") {
        return on_main(|ui| ui.open_camera());
    }
    let answer = RcBlock::new(|ok: Bool| {
        let ok = ok.as_bool();
        on_main(move |ui| {
            if ok {
                ui.open_camera()
            } else {
                ui.show(Screen::NoCamera)
            }
        });
    });
    if let Some(video) = unsafe { AVMediaTypeVideo } {
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(video, &answer) };
    }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
}

fn gray(white: f64, alpha: f64) -> Retained<UIColor> {
    UIColor::colorWithWhite_alpha(white, alpha)
}

// The same colours as on Windows.
const BACK: f64 = 21.0 / 255.0;
const CARD: f64 = 31.0 / 255.0;
const RAISED: f64 = 42.0 / 255.0;
const LINE: f64 = 58.0 / 255.0;
const TEXT: f64 = 238.0 / 255.0;
const MUTED: f64 = 160.0 / 255.0;

/// Room around the text in the card.
const PAD: f64 = 16.0;
/// Height of a button, and the room between things.
const HIGH: f64 = 50.0;
const GAP: f64 = 10.0;

fn accent() -> Retained<UIColor> {
    UIColor::colorWithRed_green_blue_alpha(74.0 / 255.0, 122.0 / 255.0, 1.0, 1.0)
}

fn round(view: &UIView, radius: f64) {
    view.layer().setCornerRadius(radius);
    view.layer().setCornerCurve(unsafe { kCACornerCurveContinuous });
}

fn good() -> Retained<UIColor> {
    UIColor::colorWithRed_green_blue_alpha(98.0 / 255.0, 200.0 / 255.0, 130.0 / 255.0, 1.0)
}

fn warn() -> Retained<UIColor> {
    UIColor::colorWithRed_green_blue_alpha(240.0 / 255.0, 184.0 / 255.0, 80.0 / 255.0, 1.0)
}

fn label(mtm: MainThreadMarker, font: &UIFont, color: &UIColor) -> Retained<UILabel> {
    let l = UILabel::new(mtm);
    unsafe {
        l.setFont(Some(font));
        l.setTextColor(Some(color));
    }
    l.setNumberOfLines(0);
    l.setAdjustsFontForContentSizeCategory(true);
    l
}

fn build(mtm: MainThreadMarker, scene: &UIWindowScene) {
    if UI.with(|u| u.get().is_some()) {
        return with_ui(|ui| ui.window.setWindowScene(Some(scene)));
    }
    let window = UIWindow::initWithWindowScene(UIWindow::alloc(mtm), scene);
    window.setOverrideUserInterfaceStyle(UIUserInterfaceStyle::Dark);
    let controller = UIViewController::new(mtm);
    let root = controller.view().expect("view");
    root.setBackgroundColor(Some(&gray(BACK, 1.0)));
    window.setRootViewController(Some(&controller));
    // The space taken by the camera cutout is only known afterwards.
    window.makeKeyAndVisible();

    #[allow(unused_mut)]
    let mut b = UIView::bounds(&window).size;
    // For pictures of the smallest iPhone, with this one's larger safe areas.
    #[cfg(target_abi = "sim")]
    if std::env::var_os("COLORMETR_SMALL").is_some() {
        b = CGSize::new(375.0, 667.0 + 64.0);
    }
    let safe = window.safeAreaInsets();
    let (w, h, m) = (b.width, b.height, 20.0);
    let top = safe.top.max(20.0) + 6.0;
    let bottom = h - safe.bottom.max(12.0) - 6.0;

    let logo = UIImageView::initWithFrame(UIImageView::alloc(mtm), rect(m, top, 34.0, 34.0));
    logo.setImage(UIImage::imageNamed(&NSString::from_str("AppIcon60x60")).as_deref());
    logo.setClipsToBounds(true);
    round(&logo, 9.0);
    root.addSubview(&logo);
    let name = label(
        mtm,
        &UIFont::systemFontOfSize_weight(20.0, unsafe { UIFontWeightBold }),
        &gray(TEXT, 1.0),
    );
    name.setText(Some(&NSString::from_str("ColorMetr")));
    name.setAdjustsFontForContentSizeCategory(false);
    name.setFrame(rect(m + 44.0, top, 130.0, 34.0));
    root.addSubview(&name);

    let cam_y = top + 46.0;
    // The rest is for the text and both buttons.
    let cam = CGSize::new(w - 2.0 * m, (bottom - cam_y - 324.0).round());
    let preview = UIView::initWithFrame(UIView::alloc(mtm), rect(m, cam_y, cam.width, cam.height));
    // The Simulator has no picture, so pretend to look at a bright display.
    let empty = if cfg!(target_abi = "sim") { 0.85 } else { 0.0 };
    preview.setBackgroundColor(Some(&gray(empty, 1.0)));
    preview.setClipsToBounds(true);
    round(&preview, 24.0);
    preview.layer().setBorderWidth(1.0);
    let edge = unsafe { gray(1.0, 0.1).CGColor() };
    preview.layer().setBorderColor(Some(&edge));
    root.addSubview(&preview);

    let side = 150.0;
    let target = UIView::initWithFrame(
        UIView::alloc(mtm),
        rect((cam.width - side) / 2.0, (cam.height - side) / 2.0, side, side),
    );
    target.setUserInteractionEnabled(false);
    preview.addSubview(&target);
    let progress = progress(mtm, &preview, &target, side);
    let stage = stage(mtm, cam);
    preview.addSubview(&stage.view);

    let wide = w - 2.0 * m;
    let card = UIView::initWithFrame(UIView::alloc(mtm), rect(m, cam_y + cam.height + 12.0, wide, 0.0));
    card.setBackgroundColor(Some(&gray(CARD, 1.0)));
    round(&card, 20.0);
    root.addSubview(&card);
    let inner = wide - 2.0 * PAD;
    let bar = (inner - 3.0 * 6.0) / 4.0;
    let bars: Vec<_> = (0..4)
        .map(|i| {
            let x = PAD + i as f64 * (bar + 6.0);
            let v = UIView::initWithFrame(UIView::alloc(mtm), rect(x, PAD, bar, 4.0));
            round(&v, 2.0);
            card.addSubview(&v);
            v
        })
        .collect();
    let title = label(
        mtm,
        &UIFont::systemFontOfSize_weight(21.0, unsafe { UIFontWeightSemibold }),
        &gray(TEXT, 1.0),
    );
    title.setNumberOfLines(1);
    title.setAdjustsFontSizeToFitWidth(true);
    title.setFrame(rect(PAD, PAD + 14.0, inner, 28.0));
    let body = unsafe { UIFont::preferredFontForTextStyle(UIFontTextStyleSubheadline) };
    let detail = label(mtm, &body, &gray(MUTED, 1.0));
    detail.setFrame(rect(PAD, PAD + 46.0, inner, 0.0));

    let make = |fill: &UIColor, act: fn(&Ui)| {
        let config = UIButtonConfiguration::filledButtonConfiguration(mtm);
        config.setBaseBackgroundColor(Some(fill));
        config.setBaseForegroundColor(Some(&gray(1.0, 1.0)));
        config.setButtonSize(UIButtonConfigurationSize::Large);
        config.setCornerStyle(UIButtonConfigurationCornerStyle::Large);
        let handler = RcBlock::new(move |_: std::ptr::NonNull<UIAction>| with_ui(act));
        let action = unsafe { UIAction::actionWithHandler(&*handler as *const _ as *mut _, mtm) };
        let b = UIButton::buttonWithConfiguration_primaryAction(&config, Some(&action));
        b.setFrame(rect(m, bottom - HIGH, wide, HIGH));
        root.addSubview(&b);
        b
    };
    let button = make(&accent(), Ui::pressed);
    let cancel = make(&gray(RAISED, 1.0), Ui::cancelled);
    for v in [&**title, &**detail] {
        card.addSubview(v);
    }
    let small = |text: &str, x: f64, act: fn(&Ui)| {
        let config = UIButtonConfiguration::filledButtonConfiguration(mtm);
        config.setBaseBackgroundColor(Some(&gray(CARD, 1.0)));
        config.setBaseForegroundColor(Some(&gray(TEXT, 1.0)));
        config.setButtonSize(UIButtonConfigurationSize::Small);
        config.setCornerStyle(UIButtonConfigurationCornerStyle::Capsule);
        config.setTitle(Some(&NSString::from_str(text)));
        let size = UIImageSymbolConfiguration::configurationWithPointSize_weight(12.0, UIImageSymbolWeight::Semibold);
        let image = NSString::from_str("square.and.arrow.up");
        config.setImage(UIImage::systemImageNamed_withConfiguration(&image, Some(&size)).as_deref());
        config.setImagePadding(5.0);
        let handler = RcBlock::new(move |_: std::ptr::NonNull<UIAction>| with_ui(act));
        let action = unsafe { UIAction::actionWithHandler(&*handler as *const _ as *mut _, mtm) };
        let b = UIButton::buttonWithConfiguration_primaryAction(&config, Some(&action));
        b.setFrame(rect(x, top, 112.0, 34.0));
        root.addSubview(&b);
        b
    };
    let share = small("Share log", w - m - 112.0, Ui::share_log);

    let ui = Ui {
        window,
        share,
        preview,
        layer: RefCell::new(None),
        target,
        card,
        bars,
        title,
        detail,
        stage,
        progress,
        button,
        cancel,
        camera: RefCell::new(None),
        screen: RefCell::new(Screen::Scan),
        step: Cell::new((0, false)),
        begin: RefCell::new(None),
        stop: RefCell::new(Arc::new(AtomicBool::new(false))),
        run: Cell::new(0),
    };
    UI.with(|u| {
        let _ = u.set(ui);
    });
    with_ui(|ui| ui.show(Screen::Scan));
    request_camera();
    #[cfg(target_abi = "sim")]
    if let Ok(name) = std::env::var("COLORMETR_SCREEN") {
        on_main(move |ui| {
            ui.show(sample(&name));
            if name == "lost" {
                ui.show(sample("measuring"));
                ui.set_lost(true);
            }
        });
    }
}

/// Any screen by name, for pictures from the Simulator.
#[cfg(target_abi = "sim")]
fn sample(name: &str) -> Screen {
    let display = "MAG 275QF E21, 2560 x 1440".to_string();
    match name {
        "nocamera" => Screen::NoCamera,
        "connecting" => Screen::Connecting,
        "align" => Screen::Align,
        "measuring" => Screen::Measuring {
            step: 14,
            steps: 38,
            again: false,
        },
        "again" => Screen::Measuring {
            step: 2,
            steps: 38,
            again: true,
        },
        "aim" => Screen::Aim { display, problem: None },
        "matching" => Screen::Matching { by_hand: false },
        "byhand" => Screen::Matching { by_hand: true },
        "done" => {
            let q = |tone_error, tint_error| Quality {
                tone_error,
                tint_error,
                white_cct: Some(6500.0),
            };
            calibrated(q(4.33, 2.28), q(0.14, 0.25))
        }
        "matched" => Screen::Done {
            text: "Your displays are equally bright now. Your PC shows the details.".into(),
            values: None,
        },
        "failed" => Screen::Failed(UNREACHABLE.into()),
        _ => Screen::Scan,
    }
}

const UNREACHABLE: &str = "Could not reach your PC. Check that both devices are on the same Wi-Fi, that ColorMetr is \
     allowed through the Windows firewall, and that Local Network is on for ColorMetr in iPhone Settings.";

fn calibrated(before: Quality, after: Quality) -> Screen {
    let text = if after.total() < before.total() {
        "Your display is corrected. Compare before and after on your PC."
    } else {
        "This was no improvement, so it was not switched on. Your PC shows the details."
    };
    Screen::Done {
        text: text.into(),
        values: Some((before, after)),
    }
}

fn stage(mtm: MainThreadMarker, size: CGSize) -> Stage {
    let view = UIView::initWithFrame(UIView::alloc(mtm), rect(0.0, 0.0, size.width, size.height));
    view.setBackgroundColor(Some(&gray(CARD, 1.0)));
    let disc = UIView::initWithFrame(UIView::alloc(mtm), rect(0.0, 0.0, DISC, DISC));
    disc.layer().setCornerRadius(DISC / 2.0);
    let icon = UIImageView::new(mtm);
    icon.setContentMode(UIViewContentMode::Center);
    icon.setFrame(disc.bounds());
    disc.addSubview(&icon);
    let busy = UIActivityIndicatorView::initWithActivityIndicatorStyle(
        UIActivityIndicatorView::alloc(mtm),
        UIActivityIndicatorViewStyle::Medium,
    );
    busy.setCenter(CGPoint::new(size.width / 2.0, size.height / 2.0 + DISC / 2.0 + 28.0));
    view.addSubview(&disc);
    view.addSubview(&busy);
    let wide = (size.width - 2.0 * PAD - GAP) / 2.0;
    let tiles = ["Colour cast", "Curve error"].map(|name| {
        let x = if name == "Colour cast" { PAD } else { PAD + wide + GAP };
        let tile = UIView::initWithFrame(UIView::alloc(mtm), rect(x, 0.0, wide, TILE));
        tile.setBackgroundColor(Some(&gray(RAISED, 1.0)));
        round(&tile, 14.0);
        let line = |y: f64, high: f64, font: &UIFont, color: f64| {
            let l = label(mtm, font, &gray(color, 1.0));
            // The tile does not grow with the text.
            l.setAdjustsFontForContentSizeCategory(false);
            l.setNumberOfLines(1);
            l.setFrame(rect(14.0, y, wide - 28.0, high));
            tile.addSubview(&l);
            l
        };
        let small = UIFont::systemFontOfSize(13.0);
        line(11.0, 16.0, &small, MUTED).setText(Some(&NSString::from_str(name)));
        let large = UIFont::monospacedDigitSystemFontOfSize_weight(25.0, unsafe { UIFontWeightSemibold });
        let value = line(29.0, 30.0, &large, TEXT);
        let was = line(61.0, 16.0, &small, MUTED);
        view.addSubview(&tile);
        Tile { view: tile, value, was }
    });
    Stage {
        view,
        disc,
        icon,
        busy,
        tiles,
    }
}

/// Size of the disc and height of a tile.
const DISC: f64 = 104.0;
const TILE: f64 = 88.0;

/// `side` is the size of the target box.
fn progress(mtm: MainThreadMarker, preview: &UIView, target: &UIView, side: f64) -> Progress {
    // Clockwise from the middle of the top edge.
    let (corner, quarter) = (18.0, std::f64::consts::FRAC_PI_2);
    let (near, far) = (corner, side - corner);
    let path = UIBezierPath::bezierPath();
    path.moveToPoint(CGPoint::new(side / 2.0, 0.0));
    for (i, (x, y)) in [(far, near), (far, far), (near, far), (near, near)]
        .into_iter()
        .enumerate()
    {
        let start = (i as f64 - 1.0) * quarter;
        path.addArcWithCenter_radius_startAngle_endAngle_clockwise(
            CGPoint::new(x, y),
            corner,
            start,
            start + quarter,
            true,
        );
    }
    path.closePath();
    let outline = |color: &UIColor, width: f64| {
        let line = CAShapeLayer::new();
        line.setPath(Some(&path.CGPath()));
        line.setLineWidth(width);
        line.setFillColor(None);
        let color = unsafe { color.CGColor() };
        line.setStrokeColor(Some(&color));
        line.setLineCap(unsafe { kCALineCapRound });
        target.layer().addSublayer(&line);
        line
    };
    // The picture behind can be anything from white to black.
    let track = outline(&gray(0.0, 0.6), 12.0);
    let done = outline(&gray(1.0, 1.0), 6.0);
    // Digits of equal width do not jump about while counting.
    let digits = UIFont::monospacedDigitSystemFontOfSize_weight(17.0, unsafe { UIFontWeightSemibold });
    let text = label(mtm, &digits, &gray(1.0, 1.0));
    text.setAdjustsFontForContentSizeCategory(false);
    text.setTextAlignment(NSTextAlignment::Center);
    text.setBackgroundColor(Some(&gray(0.0, 0.6)));
    text.setClipsToBounds(true);
    text.layer().setCornerRadius(17.0);
    let f = target.frame();
    let width = 170.0;
    text.setFrame(rect(
        f.origin.x + (side - width) / 2.0,
        f.origin.y + side + GAP,
        width,
        34.0,
    ));
    preview.addSubview(&text);
    Progress { track, done, text }
}

impl Progress {
    fn show(&self, screen: &Screen) {
        let Screen::Measuring { step, steps, .. } = *screen else {
            // A plain white box with a dark edge.
            self.track.setLineWidth(6.0);
            self.done.setLineWidth(3.0);
            self.done.setHidden(false);
            self.done.setStrokeEnd(1.0);
            return self.text.setHidden(true);
        };
        self.track.setLineWidth(12.0);
        self.done.setLineWidth(6.0);
        self.done.setHidden(step == 0);
        self.text.setHidden(false);
        let part = step as f64 / steps.max(1) as f64;
        self.done.setStrokeEnd(part);
        let text = match step {
            0 => "Setting exposure".into(),
            _ => format!("{:.0}%   {step} of {steps}", part * 100.0),
        };
        self.text.setText(Some(&NSString::from_str(&text)));
    }
}

impl Stage {
    fn show(&self, screen: &Screen) {
        let plain = || gray(MUTED, 1.0);
        let icon = match screen {
            Screen::NoCamera => Some(("camera.fill", plain())),
            Screen::Connecting => Some(("wifi", plain())),
            Screen::Done { .. } => Some(("checkmark", good())),
            Screen::Failed(_) => Some(("exclamationmark", warn())),
            Screen::Scan | Screen::Align | Screen::Aim { .. } | Screen::Measuring { .. } | Screen::Matching { .. } => {
                None
            }
        };
        self.view.setHidden(icon.is_none());
        if let Some((name, color)) = icon {
            let size =
                UIImageSymbolConfiguration::configurationWithPointSize_weight(44.0, UIImageSymbolWeight::Semibold);
            let image = UIImage::systemImageNamed_withConfiguration(&NSString::from_str(name), Some(&size));
            self.icon.setImage(image.as_deref());
            unsafe { self.icon.setTintColor(Some(&color)) };
            self.disc.setBackgroundColor(Some(&color.colorWithAlphaComponent(0.14)));
        }
        let values = match screen {
            Screen::Done { values, .. } => *values,
            _ => None,
        };
        let size = self.view.bounds().size;
        let below = if values.is_some() { 20.0 + TILE } else { 0.0 };
        let top = (size.height - DISC - below) / 2.0;
        self.disc.setCenter(CGPoint::new(size.width / 2.0, top + DISC / 2.0));
        for (i, t) in self.tiles.iter().enumerate() {
            t.view.setHidden(values.is_none());
            let Some((before, after)) = values else { continue };
            let mut f = t.view.frame();
            f.origin.y = top + DISC + 20.0;
            t.view.setFrame(f);
            let part = |q: &Quality| if i == 0 { q.tint_error } else { q.tone_error };
            t.value
                .setText(Some(&NSString::from_str(&format!("{:.1}%", part(&after)))));
            t.was
                .setText(Some(&NSString::from_str(&format!("was {:.1}%", part(&before)))));
        }
        if *screen == Screen::Connecting {
            self.busy.startAnimating();
        } else {
            self.busy.stopAnimating();
        }
    }
}

impl Ui {
    fn open_camera(&self) {
        if self.camera.borrow().is_some() {
            return;
        }
        match Camera::open(|text| on_main(move |ui| ui.found(&text))) {
            Ok(cam) => {
                if let Some(layer) = cam.preview() {
                    layer.setFrame(self.preview.bounds());
                    self.preview.layer().insertSublayer_atIndex(&layer, 0);
                    *self.layer.borrow_mut() = Some(layer);
                }
                cam.start();
                *self.camera.borrow_mut() = Some(cam);
                if *self.screen.borrow() == Screen::NoCamera {
                    self.show(Screen::Scan);
                }
            }
            Err(e) => self.show(Screen::Failed(e)),
        }
    }

    /// Opens the share sheet with the log file.
    fn share_log(&self) {
        let mtm = self.window.mtm();
        let Some(root) = self.window.rootViewController() else {
            return;
        };
        if root.presentedViewController().is_some() {
            return;
        }
        let url = NSURL::fileURLWithPath(&NSString::from_str(&log_path().to_string_lossy()));
        let items = NSArray::from_slice(&[url.as_ref() as &AnyObject]);
        let sheet = unsafe {
            UIActivityViewController::initWithActivityItems_applicationActivities(
                UIActivityViewController::alloc(mtm),
                &items,
                None,
            )
        };
        root.presentViewController_animated_completion(&sheet, true, None);
    }

    fn show(&self, screen: Screen) {
        if let Screen::Failed(e) = &screen {
            log!("shown to user: {e}");
        }
        // The PC counts from the start again when it checks its correction.
        let checking = match screen {
            Screen::Measuring { step, again, .. } => {
                let (last, checking) = self.step.get();
                // Or because the phone moved.
                let checking = step > 0 && (checking || step < last && !again);
                self.step.set((step, checking));
                checking
            }
            _ => {
                self.step.set((0, false));
                false
            }
        };
        let (title, detail, button, cancel) = match &screen {
            Screen::Scan => (
                "Scan the code on your PC",
                "Open ColorMetr on Windows, choose Calibrate or Match brightness, and point the camera at the code. Both devices must be on the same Wi-Fi.".to_string(),
                None,
                None,
            ),
            Screen::NoCamera => (
                "Camera access is off",
                "ColorMetr needs the camera to scan the code and read your display. Pictures never leave this iPhone.".into(),
                Some("Open Settings"),
                None,
            ),
            Screen::Connecting => {
                ("Connecting to your PC", "If iPhone asks, allow ColorMetr to find devices on your local network.".into(), None, Some("Cancel"))
            }
            Screen::Align => (
                "Line up the phone",
                "Rest the phone 25 to 35 cm from the screen, facing it straight on, with white filling the box. If the picture is blurry, move back a little.".into(),
                Some("Start"),
                Some("Cancel"),
            ),
            Screen::Measuring { again: true, .. } => (
                "The phone moved",
                "This part is being measured again. Leave the phone where it is now, with the screen filling the box.".into(),
                None,
                Some("Cancel"),
            ),
            Screen::Measuring { .. } => (
                if checking { "Checking the result" } else { "Measuring your display" },
                "Keep the phone still, with the screen filling the box. A blurry picture that pauses is normal. You will hear a sound when it is finished.".into(),
                None,
                Some("Cancel"),
            ),
            Screen::Aim { display, problem } => (
                "Point at this display",
                match problem {
                    Some(p) => format!("{display}: {p}"),
                    None => format!("Rest the phone 25 to 35 cm from {display}, facing it, with white filling the box. A blurry picture is normal."),
                },
                Some("Start"),
                Some("Cancel"),
            ),
            Screen::Matching { by_hand: false } => {
                ("Comparing brightness", "Keep the phone still, with the screen filling the box.".into(), None, Some("Cancel"))
            }
            Screen::Matching { by_hand: true } => (
                "Adjust the monitor",
                "Keep the phone still. Change the brightness with the monitor's own buttons and follow the reading on that screen.".into(),
                None,
                Some("Cancel"),
            ),
            Screen::Done { text, .. } => ("Finished", text.clone(), Some("Scan another code"), None),
            Screen::Failed(text) => ("Stopped", text.clone(), Some("Try again"), None),
        };
        // A single button sits at the bottom.
        let mut place = self.cancel.frame();
        if cancel.is_some() {
            place.origin.y -= HIGH + GAP;
        }
        self.button.setFrame(place);
        self.say(title, &detail, button.is_some());
        for (b, text) in [(&self.button, button), (&self.cancel, cancel)] {
            b.setHidden(text.is_none());
            if let (Some(t), Some(c)) = (text, b.configuration()) {
                c.setTitle(Some(&NSString::from_str(t)));
                b.setConfiguration(Some(&c));
            }
        }
        self.stage.show(&screen);
        self.progress.show(&screen);
        let along = match screen {
            Screen::NoCamera | Screen::Failed(_) => 0,
            Screen::Scan | Screen::Connecting => 1,
            Screen::Align | Screen::Aim { .. } => 2,
            Screen::Measuring { .. } | Screen::Matching { .. } => 3,
            Screen::Done { .. } => 4,
        };
        for (i, b) in self.bars.iter().enumerate() {
            let color = if i < along { accent() } else { gray(LINE, 1.0) };
            b.setBackgroundColor(Some(&color));
        }
        let covered = !self.stage.view.isHidden();
        if let Some(layer) = &*self.layer.borrow() {
            layer.setHidden(covered);
        }
        let active = matches!(
            screen,
            Screen::Align | Screen::Measuring { .. } | Screen::Aim { .. } | Screen::Matching { .. }
        );
        self.target.setHidden(covered);
        // Locking the screen would cut the connection.
        let busy = active || screen == Screen::Connecting;
        self.share.setHidden(busy);
        UIApplication::sharedApplication(self.window.mtm()).setIdleTimerDisabled(busy);
        *self.screen.borrow_mut() = screen;
    }

    /// Wi-Fi dropped, or came back.
    fn set_lost(&self, lost: bool) {
        let screen = self.screen.borrow().clone();
        self.show(screen);
        if lost {
            self.say(
                "Connection lost, reconnecting",
                "Leave the phone where it is. It carries on by itself as soon as the Wi-Fi is back.",
                false,
            );
        }
    }

    /// Fills in the text and gives it the room it needs.
    fn say(&self, title: &str, detail: &str, button: bool) {
        self.title.setText(Some(&NSString::from_str(title)));
        self.detail.setText(Some(&NSString::from_str(detail)));
        let end = if button { &self.button } else { &self.cancel };
        // Start text at the top of its area instead of the middle.
        let mut f = self.detail.frame();
        let mut card = self.card.frame();
        let room = end.frame().origin.y - 12.0 - card.origin.y - f.origin.y - PAD;
        f.size.height = self
            .detail
            .sizeThatFits(CGSize::new(f.size.width, room))
            .height
            .min(room);
        self.detail.setFrame(f);
        card.size.height = f.origin.y + f.size.height + PAD;
        self.card.setFrame(card);
    }

    fn pressed(&self) {
        let screen = self.screen.borrow().clone();
        match screen {
            Screen::Align | Screen::Aim { .. } => {
                // Kept for the next display when matching.
                if let Some(tx) = &*self.begin.borrow() {
                    let _ = tx.send(true);
                }
                self.show(if screen == Screen::Align {
                    Screen::Measuring {
                        step: 0,
                        steps: 1,
                        again: false,
                    }
                } else {
                    Screen::Matching { by_hand: false }
                });
            }
            Screen::NoCamera => {
                let app = UIApplication::sharedApplication(self.window.mtm());
                if let Some(url) = NSURL::URLWithString(unsafe { UIApplicationOpenSettingsURLString }) {
                    unsafe { app.openURL_options_completionHandler(&url, &NSDictionary::new(), None) };
                }
            }
            _ => {
                if let Some(c) = &*self.camera.borrow() {
                    c.start();
                }
                self.show(Screen::Scan);
                if self.camera.borrow().is_none() {
                    request_camera();
                }
            }
        }
    }

    fn cancelled(&self) {
        self.stop.borrow().store(true, Ordering::Relaxed);
        self.begin.borrow_mut().take();
        self.run.set(self.run.get() + 1);
        if let Some(c) = &*self.camera.borrow() {
            c.start();
        }
        self.show(Screen::Scan);
    }

    /// A QR code was seen, or a pairing link was opened.
    fn found(&self, text: &str) {
        if *self.screen.borrow() != Screen::Scan {
            return;
        }
        let Some(pairing) = Pairing::parse(text) else { return };
        let hosts: Vec<_> = pairing.addrs.iter().map(log::mask).collect();
        log!("pairing code read, {} address(es): {hosts:?}", hosts.len());
        let Some(mut sensor) = self.camera.borrow().as_ref().map(|c| c.sensor()) else {
            return;
        };
        let run = self.run.get() + 1;
        self.run.set(run);
        let stop = Arc::new(AtomicBool::new(false));
        *self.stop.borrow_mut() = stop.clone();
        let (tx, rx) = channel();
        *self.begin.borrow_mut() = Some(tx);
        self.show(Screen::Connecting);

        let post = move |screen: Screen| {
            on_main(move |ui| {
                if ui.run.get() == run {
                    if matches!(screen, Screen::Done { .. } | Screen::Failed(_))
                        && let Some(c) = &*ui.camera.borrow()
                    {
                        c.stop();
                    }
                    let signal = match screen {
                        Screen::Done { .. } => Some(Signal::Done),
                        Screen::Failed(_) | Screen::Aim { problem: Some(_), .. } => Some(Signal::Problem),
                        _ => None,
                    };
                    ui.show(screen);
                    // The camera has stopped, so this cannot shake a photo.
                    if let Some(s) = signal {
                        signal::play(s);
                    }
                }
            })
        };
        std::thread::spawn(move || {
            let cancel = || stop.load(Ordering::Relaxed);
            let mut link = Link::connect(&pairing, &cancel).map_err(|_| UNREACHABLE.to_string());
            let result = match &mut link {
                Ok(link) => {
                    link.on_lost(move |lost| {
                        on_main(move |ui| {
                            if ui.run.get() == run {
                                ui.set_lost(lost);
                            }
                        })
                    });
                    let events = |e| match e {
                        PhoneEvent::Aligning => post(Screen::Align),
                        PhoneEvent::Measuring { step, steps, again } => post(Screen::Measuring { step, steps, again }),
                        PhoneEvent::Aim { display, problem } => post(Screen::Aim { display, problem }),
                        PhoneEvent::Matching { by_hand } => post(Screen::Matching { by_hand }),
                    };
                    // Dropping the sender (Cancel) also ends this wait.
                    run_phone(
                        link,
                        &mut sensor,
                        &device(),
                        || rx.recv().unwrap_or(false),
                        events,
                        &cancel,
                    )
                }
                Err(e) => Err(e.clone()),
            };
            post(match result {
                Ok(Finished::Calibrated { before, after }) => calibrated(before, after),
                Ok(Finished::Matched { difference }) => Screen::Done {
                    text: if difference < 0.04 {
                        "Your displays are equally bright now. Your PC shows the details.".into()
                    } else {
                        format!(
                            "Your displays still differ by up to {:.0}%. Your PC shows the details.",
                            difference * 100.0
                        )
                    },
                    values: None,
                },
                Err(e) => Screen::Failed(e),
            });
            if let Ok(link) = &mut link {
                // The screen above logs a problem first.
                std::thread::sleep(std::time::Duration::from_millis(200));
                give_log(link, &log::text());
            }
        });
    }
}
