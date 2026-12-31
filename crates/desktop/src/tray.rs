//! The helper near the clock. It is a second copy of the program without a
//! window: it puts corrections back when Windows or a game drops them, and
//! switches between saved ones. While the window is open it leaves everything
//! to that.

use crate::screen::Monitor;
use crate::store::{self, All};
use colormetr_core::log;
use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime};

/// Between two looks at the monitors.
const PAUSE: Duration = Duration::from_secs(2);
/// The same while colours are being changed, when Windows drops them at once.
const QUICK: Duration = Duration::from_millis(100);
const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 4000 });
/// Something else wants other colours if they are gone this often in a minute.
const FIGHT: usize = 8;
const TRUCE: Duration = Duration::from_secs(300);

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    /// Use this one of the saved calibrations of a monitor.
    Use(String, Option<usize>),
    /// Correction on or off.
    Turn(String),
}

/// A line in the menu of a monitor.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Entry {
    pub text: String,
    pub ticked: bool,
    pub action: Do,
}

#[derive(Default)]
pub struct Keeper {
    all: All,
    /// When the saved calibrations were last written.
    written: Option<SystemTime>,
    changed: Option<Instant>,
    /// Monitors at the last look, and whether HDR was in the way.
    seen: BTreeMap<String, bool>,
    /// Looks left at whether the colour profile is right. Windows sets profiles
    /// in its own time after signing in or leaving HDR.
    tries: BTreeMap<String, u32>,
    fixes: Vec<Instant>,
    truce: Option<Instant>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Keeper {
    pub fn new() -> Self {
        // At first everything is put in place, whatever is there.
        Keeper {
            changed: Some(Instant::now()),
            ..Self::default()
        }
    }

    /// The window may have saved something new.
    pub fn reload(&mut self) {
        let written = store::written();
        if written != self.written || written.is_none() {
            self.all = store::load();
            self.written = written;
        }
    }

    /// Puts back what is missing. Returns when to look again.
    pub fn look(&mut self, monitors: &[Monitor]) -> Duration {
        for m in monitors {
            if !m.hdr && self.seen.get(&m.id) != Some(&false) {
                self.tries.insert(m.id.clone(), 5);
            }
        }
        self.seen = monitors.iter().map(|m| (m.id.clone(), m.hdr)).collect();
        if self.changed.is_some_and(|t| t.elapsed() < SETTLE) {
            store::repair(monitors, &self.all, None);
            return QUICK;
        }
        if self.truce.is_some_and(|t| t.elapsed() < TRUCE) {
            return PAUSE;
        }
        if store::undo_resets(monitors, &self.all) {
            self.fixes.retain(|t| t.elapsed() < Duration::from_secs(60));
            self.fixes.push(Instant::now());
            if self.fixes.len() >= FIGHT {
                log!("colours are reset again and again, leaving them alone for a while");
                self.fixes.clear();
                self.truce = Some(Instant::now());
            }
        }
        for m in monitors {
            let Some(left) = self.tries.remove(&m.id) else { continue };
            if left > 1 {
                self.tries.insert(m.id.clone(), left - 1);
            }
            let Some(s) = self.all.get(&m.id).filter(|s| s.on) else {
                continue;
            };
            // Other colours may have been set by another app on purpose.
            let ours = m.ramp().is_ok_and(|r| store::same(&r, &s.wanted()));
            if m.hdr || !ours || m.has_profile(s.wanted_profile()) {
                continue;
            }
            let result = m.set_profile(s.wanted_profile());
            log!("colour profile for {}: {result:?}, looks left: {left}", m.name);
            // Also after a failure: Windows may have changed something.
            self.changed = Some(Instant::now());
        }
        if self.changed.is_some_and(|t| t.elapsed() < SETTLE) {
            QUICK
        } else {
            PAUSE
        }
    }

    /// The window is open and takes care of everything.
    pub fn rest(&mut self) {
        self.changed = None;
        self.truce = None;
    }

    /// The saved calibrations of a monitor.
    pub fn menu(&self, m: &Monitor) -> Vec<Entry> {
        let Some(s) = self.all.get(&m.id) else { return vec![] };
        let kept = s.all().into_iter().map(|(i, k)| Entry {
            text: match &k.result {
                Some(r) => format!("{}, {}", k.name(), r.age()),
                None => k.name(),
            },
            ticked: i.is_none(),
            action: Do::Use(m.id.clone(), i),
        });
        let turn = Entry {
            text: "Colour correction".into(),
            ticked: s.on,
            action: Do::Turn(m.id.clone()),
        };
        std::iter::once(turn).chain(kept).collect()
    }

    /// Does what was clicked. The caller saves it.
    pub fn act(&mut self, action: &Do, monitors: &[Monitor]) {
        let (Do::Use(id, _) | Do::Turn(id)) = action;
        let (Some(s), Some(m)) = (self.all.get_mut(id), monitors.iter().find(|m| m.id == *id)) else {
            return;
        };
        match action {
            Do::Use(_, index) => {
                if let Some(i) = index {
                    s.choose(*i);
                }
                s.on = true;
            }
            Do::Turn(_) => s.on = !s.on,
        }
        let k = s.current();
        // The profile first, because it may reset the table.
        let profile = m.set_profile(s.wanted_profile());
        let ramp = m.set_ramp(&s.wanted());
        log!(
            "from the menu: {} on {}, on: {}: {profile:?} {ramp:?}",
            k.name(),
            m.name,
            s.on
        );
        self.tries.insert(id.clone(), 5);
        self.changed = Some(Instant::now());
        self.truce = None;
    }

    pub fn save(&mut self, action: &Do) {
        let mut result = store::save(&self.all);
        self.written = store::written();
        // The next calibration should aim for the same, as in the window.
        if let Do::Use(id, _) = action
            && let Some(o) = self.all.get(id).and_then(|s| s.result.as_ref()?.options)
        {
            let mut choices = store::load_choices();
            choices.insert(id.clone(), o);
            result = result.and(store::save_choices(&choices));
        }
        if let Err(e) = result {
            log!("{e}");
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Do, Keeper};
    use crate::{instance, screen};
    use colormetr_core::log;
    use std::cell::RefCell;
    use std::mem::{size_of, zeroed};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    use windows_sys::core::w;

    const CLASS: windows_sys::core::PCWSTR = w!("ColorMetr-helper");
    const CLICKED: u32 = WM_APP + 1;
    /// Numbers of the menu's lines. Those of the monitors come after these.
    const OPEN: usize = 1;
    const QUIT: usize = 2;
    const FIRST: usize = 10;

    struct State {
        keeper: Keeper,
        /// The icon is there. It cannot be before the taskbar is.
        shown: bool,
        /// Sent when the taskbar starts again, which forgets all icons.
        taskbar: u32,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    /// Nothing if it is in use further up, which can happen while a menu is open.
    fn with<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
        STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// The version is in it, so that an update replaces the helper too.
    fn title() -> Vec<u16> {
        wide(concat!("ColorMetr helper ", env!("CARGO_PKG_VERSION")))
    }

    unsafe fn icon(window: HWND) -> NOTIFYICONDATAW {
        unsafe {
            let mut d: NOTIFYICONDATAW = zeroed();
            d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            d.hWnd = window;
            d.uID = 1;
            d
        }
    }

    unsafe fn add_icon(window: HWND) -> bool {
        unsafe {
            let mut d = icon(window);
            d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            d.uCallbackMessage = CLICKED;
            let size = GetSystemMetrics(SM_CXSMICON);
            // The program's own icon has the number 1.
            d.hIcon = LoadImageW(GetModuleHandleW(null()), 1 as _, IMAGE_ICON, size, size, LR_SHARED) as _;
            for (to, c) in d.szTip.iter_mut().zip(wide("ColorMetr")) {
                *to = c;
            }
            Shell_NotifyIconW(NIM_ADD, &d) != 0
        }
    }

    unsafe fn tick(window: HWND) {
        let next = with(|s| {
            if !s.shown {
                s.shown = unsafe { add_icon(window) };
            }
            if instance::window_open() {
                s.keeper.rest();
                return super::PAUSE;
            }
            s.keeper.reload();
            s.keeper.look(&screen::monitors())
        });
        let next = next.unwrap_or(super::PAUSE);
        unsafe { SetTimer(window, 1, next.as_millis() as u32, None) };
    }

    fn open() {
        // At once if it is open; starting another copy takes a moment.
        if instance::window_open() && instance::show_other() {
            return;
        }
        // The new window may come to the front, although it is another program.
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let result = std::env::current_exe().and_then(|e| std::process::Command::new(e).spawn());
        if let Err(e) = result {
            log!("the window could not be opened: {e}");
        }
    }

    unsafe fn menu(window: HWND) {
        let busy = instance::window_open();
        let monitors = screen::monitors();
        let mut actions: Vec<Do> = Vec::new();
        unsafe {
            let menu = CreatePopupMenu();
            AppendMenuW(menu, MF_STRING, OPEN, w!("Open ColorMetr"));
            SetMenuDefaultItem(menu, OPEN as u32, 0);
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            for m in monitors.iter().filter(|_| !busy) {
                let entries = with(|s| {
                    s.keeper.reload();
                    s.keeper.menu(m)
                });
                let entries = entries.unwrap_or_default();
                if entries.is_empty() {
                    continue;
                }
                // A `&` would underline the next letter.
                let clean = |t: &str| wide(&t.replace('&', "&&"));
                // Destroyed together with the menu it is in.
                let sub = CreatePopupMenu();
                for (i, e) in entries.into_iter().enumerate() {
                    if i == 1 {
                        AppendMenuW(sub, MF_SEPARATOR, 0, null());
                    }
                    let flags = if e.ticked { MF_CHECKED } else { MF_UNCHECKED };
                    AppendMenuW(sub, MF_STRING | flags, FIRST + actions.len(), clean(&e.text).as_ptr());
                    actions.push(e.action);
                }
                let (name, flags) = match m.hdr {
                    true => (format!("{} (HDR is on)", m.name), MF_GRAYED),
                    false => (m.name.clone(), 0),
                };
                AppendMenuW(menu, MF_POPUP | flags, sub as usize, clean(&name).as_ptr());
            }
            if busy {
                // It would not know about the change.
                let why = w!("Close the window to switch calibrations here");
                AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, why);
            }
            if busy || !actions.is_empty() {
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
            }
            AppendMenuW(menu, MF_STRING, QUIT, w!("Quit"));
            let mut at = POINT { x: 0, y: 0 };
            GetCursorPos(&mut at);
            // Otherwise a click elsewhere does not close the menu.
            SetForegroundWindow(window);
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                at.x,
                at.y,
                0,
                window,
                null(),
            ) as usize;
            PostMessageW(window, WM_NULL, 0, 0);
            DestroyMenu(menu);
            match picked {
                0 => {}
                OPEN => open(),
                QUIT => {
                    log!("the helper was closed from its menu");
                    DestroyWindow(window);
                }
                n => {
                    // The window may have been opened meanwhile.
                    if let Some(a) = actions.get(n - FIRST).filter(|_| !instance::window_open()) {
                        with(|s| {
                            s.keeper.act(a, &screen::monitors());
                            s.keeper.save(a);
                        });
                        tick(window);
                    }
                }
            }
        }
    }

    unsafe extern "system" fn on_message(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_TIMER => tick(window),
                CLICKED if l as u32 == WM_LBUTTONUP => open(),
                CLICKED if l as u32 == WM_RBUTTONUP => menu(window),
                WM_DESTROY => {
                    Shell_NotifyIconW(NIM_DELETE, &icon(window));
                    PostQuitMessage(0);
                }
                _ => {
                    if with(|s| s.taskbar == msg && msg != 0) == Some(true) {
                        with(|s| s.shown = add_icon(window));
                    }
                    return DefWindowProcW(window, msg, w, l);
                }
            }
        }
        0
    }

    /// Runs until it is told to stop.
    pub fn run() {
        // The helper of the previous version may just be closing.
        let start = Instant::now();
        let _only = loop {
            if let Some(only) = instance::take("Local\\ColorMetr-helper") {
                break only;
            }
            if start.elapsed() > Duration::from_secs(5) {
                return log!("the helper is already running");
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        unsafe {
            // Otherwise the menu is blurry on a scaled display.
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let class = WNDCLASSW {
                lpfnWndProc: Some(on_message),
                hInstance: GetModuleHandleW(null()),
                lpszClassName: CLASS,
                ..zeroed()
            };
            RegisterClassW(&class);
            STATE.with(|s| {
                *s.borrow_mut() = Some(State {
                    keeper: Keeper::new(),
                    shown: false,
                    taskbar: RegisterWindowMessageW(w!("TaskbarCreated")),
                })
            });
            // Never shown, but a normal window, so it hears about the taskbar.
            let window = CreateWindowExW(
                0,
                CLASS,
                title().as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                class.hInstance,
                null(),
            );
            if window.is_null() {
                return log!("the helper could not start: {}", std::io::Error::last_os_error());
            }
            tick(window);
            log!("the helper is running, icon shown: {:?}", with(|s| s.shown));
            crate::graphics::memory("of the helper");
            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        log!("the helper stopped");
    }

    /// Starts the helper, unless the one of this version is running.
    pub fn start() {
        if unsafe { !FindWindowW(CLASS, title().as_ptr()).is_null() } {
            return;
        }
        stop();
        let result = std::env::current_exe().and_then(|e| std::process::Command::new(e).arg("--tray").spawn());
        if let Err(e) = result {
            log!("the helper could not be started: {e}");
        }
    }

    pub fn stop() {
        unsafe {
            let window = FindWindowW(CLASS, null());
            if window.is_null() {
                return;
            }
            PostMessageW(window, WM_CLOSE, 0, 0);
            let start = Instant::now();
            while IsWindow(window) != 0 && start.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn run() {}
    pub fn start() {}
    pub fn stop() {}
}

pub use imp::{run, start, stop};

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use crate::screen;
    use colormetr_core::calib::Ramp;
    use colormetr_core::profile::Profile;

    fn table(strength: f64) -> Ramp {
        let mut r = Ramp::identity();
        r.0[0].iter_mut().for_each(|x| *x = (*x as f64 * strength) as u16);
        r
    }

    /// Looks until nothing is being changed any more.
    fn settle(k: &mut Keeper) {
        let start = Instant::now();
        while k.look(&screen::monitors()) == QUICK {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn corrections_come_back_and_can_be_switched() {
        let _alone = screen::TESTS.write().unwrap();
        let m = screen::monitors()[1].clone();
        let mix = |x: f64| Profile::srgb(Some([[1.0 - x, x, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]));
        let (first, second) = ((table(0.9), Some(mix(0.1))), (table(0.8), Some(mix(0.2))));
        let s = store::combine(None, first.clone(), None, true);
        let s = store::combine(Some(s), second.clone(), None, true);
        let right = |k: &(Ramp, Option<Profile>)| m.ramp().unwrap() == k.0 && m.has_profile(k.1.as_ref());
        // As after signing in: nothing is there yet, and Windows is not ready.
        m.set_profile(None).unwrap();
        m.set_ramp(&Ramp::identity()).unwrap();
        *screen::BUSY.lock().unwrap() = 1;
        let mut k = Keeper::new();
        k.all.insert(m.id.clone(), s);
        settle(&mut k);
        assert!(right(&second));
        // A game or a driver resets it.
        m.set_ramp(&Ramp::identity()).unwrap();
        k.look(&screen::monitors());
        assert!(right(&second));
        // Another app sets its own colours, which is left alone.
        m.set_ramp(&table(0.5)).unwrap();
        k.look(&screen::monitors());
        assert_eq!(m.ramp().unwrap(), table(0.5));
        // From the menu: the other calibration, then off, then on.
        let menu = k.menu(&m);
        assert_eq!(menu.len(), 3);
        let other = menu[1..].iter().find(|e| !e.ticked).unwrap().action.clone();
        k.act(&other, &screen::monitors());
        settle(&mut k);
        assert!(right(&first));
        k.act(&Do::Turn(m.id.clone()), &screen::monitors());
        settle(&mut k);
        assert!(right(&(Ramp::identity(), None)) && !k.menu(&m)[0].ticked);
        k.act(&Do::Turn(m.id.clone()), &screen::monitors());
        settle(&mut k);
        assert!(right(&first));
        // Something that always wins is not fought for ever.
        for _ in 0..FIGHT {
            m.set_ramp(&Ramp::identity()).unwrap();
            k.look(&screen::monitors());
        }
        m.set_ramp(&Ramp::identity()).unwrap();
        k.look(&screen::monitors());
        assert_eq!(m.ramp().unwrap(), Ramp::identity());
        m.set_profile(None).unwrap();
    }
}
