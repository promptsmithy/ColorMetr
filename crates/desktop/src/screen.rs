//! Access to the graphics card's gamma table for one monitor, plus the
//! "apply at sign-in" switch. On other systems these are stand-ins so the
//! rest of the app can be developed and tested there.

pub use imp::*;

/// Held for writing by tests that change the pretend displays, and for reading
/// by those that only show them.
#[cfg(test)]
pub static TESTS: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Windows settings that get in the way of a correction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Hdr,
    /// "Automatically manage color for apps".
    Auto,
}

/// Whether each is switched on; `None` where Windows does not offer it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Modes {
    pub hdr: Option<bool>,
    pub auto: Option<bool>,
}

impl Modes {
    pub fn get(&self, mode: Mode) -> Option<bool> {
        match mode {
            Mode::Hdr => self.hdr,
            Mode::Auto => self.auto,
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Mode, Modes};
    use crate::mixer::{self, Target};
    use colormetr_core::calib::Ramp;
    use colormetr_core::profile::Profile;
    use raw_window_handle::RawWindowHandle;
    use std::mem::{size_of, zeroed};
    use std::ptr::null;
    use std::time::Duration;
    use windows_sys::Win32::Devices::Display::*;
    use windows_sys::Win32::Foundation::{HANDLE, LUID, POINT};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::Registry::*;
    use windows_sys::Win32::UI::ColorSystem::{GetDeviceGammaRamp, SetDeviceGammaRamp};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EDD_GET_DEVICE_INTERFACE_NAME, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };
    use windows_sys::core::w;

    #[derive(Clone)]
    pub struct Monitor {
        /// Like `\\.\DISPLAY1`; can change between restarts.
        device: Vec<u16>,
        /// Stable identifier of the physical monitor.
        pub id: String,
        pub name: String,
        /// Resolution in pixels and refresh rate.
        pub size: [u32; 2],
        pub hz: u32,
        pub main: bool,
        /// HDR or automatic colour management, which get in the way of ours.
        pub hdr: bool,
        /// It is automatic colour management and not HDR. Choosing 10 bits per
        /// colour can turn it on.
        pub managed: bool,
        pub modes: Modes,
        /// Adapter and monitor, for changing those.
        target: Option<(LUID, u32)>,
        origin: [i32; 2],
        /// Graphics card and output, for colour profiles.
        output: Option<(LUID, u32)>,
        key: Vec<u16>,
    }

    fn text(s: &[u16]) -> String {
        String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
    }

    struct Details {
        id: String,
        name: String,
        hdr: bool,
        managed: bool,
        modes: Modes,
        target: (LUID, u32),
        output: (LUID, u32),
    }

    /// DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2, which windows-sys does not have.
    #[repr(C)]
    struct ColourInfo2 {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        bits: u32,
        encoding: i32,
        bits_per_channel: u32,
        /// 0 is standard, 1 automatic colour management, 2 HDR.
        mode: i32,
    }

    /// Real model names and HDR state, which the older GDI calls do not know.
    fn details() -> Vec<Details> {
        let mut out = Vec::new();
        unsafe {
            let (mut np, mut nm) = (0, 0);
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 {
                return out;
            }
            let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![zeroed(); np as usize];
            let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![zeroed(); nm as usize];
            let (p, m) = (paths.as_mut_ptr(), modes.as_mut_ptr());
            if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, p, &mut nm, m, std::ptr::null_mut()) != 0 {
                return out;
            }
            for path in paths.iter().take(np as usize) {
                let header = |kind, size: usize| DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: kind,
                    size: size as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                };
                let mut n: DISPLAYCONFIG_TARGET_DEVICE_NAME = zeroed();
                n.header = header(DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, size_of_val(&n));
                if DisplayConfigGetDeviceInfo(&mut n.header) != 0 {
                    continue;
                }
                let mut new: ColourInfo2 = zeroed();
                new.header = header(15, size_of_val(&new));
                let (hdr, managed, modes) = if DisplayConfigGetDeviceInfo(&mut new.header) == 0 {
                    let offered = |has: u32, on: u32| (new.bits & has != 0).then_some(new.bits & on != 0);
                    let modes = Modes {
                        hdr: offered(1 << 4, 1 << 5),
                        auto: offered(1 << 6, 1 << 7),
                    };
                    (new.mode != 0, new.mode == 1, modes)
                } else {
                    // Before Windows 11 24H2.
                    let mut c: DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO = zeroed();
                    c.header = header(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, size_of_val(&c));
                    let ok = DisplayConfigGetDeviceInfo(&mut c.header) == 0;
                    // Bit 1 is "advanced colour enabled", bit 2 "wide colour enforced".
                    let bits = if ok { c.Anonymous.value } else { 0 };
                    // Bit 0 is "supported", bit 3 "force disabled". Colour management
                    // has no switch of its own there.
                    let modes = Modes {
                        hdr: (bits & 13 == 1).then_some(bits & 2 != 0),
                        auto: None,
                    };
                    (bits & 2 != 0, bits & 6 == 6, modes)
                };
                out.push(Details {
                    id: text(&n.monitorDevicePath),
                    name: text(&n.monitorFriendlyDeviceName),
                    hdr,
                    managed,
                    modes,
                    target: (path.targetInfo.adapterId, path.targetInfo.id),
                    output: (path.targetInfo.adapterId, path.sourceInfo.id),
                });
            }
        }
        out
    }

    pub fn monitors() -> Vec<Monitor> {
        let details = details();
        let mut out = Vec::new();
        for i in 0.. {
            unsafe {
                let mut card: DISPLAY_DEVICEW = zeroed();
                card.cb = size_of::<DISPLAY_DEVICEW>() as u32;
                if EnumDisplayDevicesW(null(), i, &mut card, 0) == 0 {
                    break;
                }
                if card.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
                    continue;
                }
                let mut mode: DEVMODEW = zeroed();
                mode.dmSize = size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(card.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
                    continue;
                }
                let mut d: DISPLAY_DEVICEW = zeroed();
                d.cb = size_of::<DISPLAY_DEVICEW>() as u32;
                let known =
                    EnumDisplayDevicesW(card.DeviceName.as_ptr(), 0, &mut d, EDD_GET_DEVICE_INTERFACE_NAME) != 0;
                // Some virtual displays have no monitor entry; the device still works.
                let id = if known {
                    text(&d.DeviceID)
                } else {
                    text(&card.DeviceName)
                };
                let extra = details.iter().find(|x| x.id.eq_ignore_ascii_case(&id));
                let name = extra.map(|x| x.name.clone()).filter(|n| !n.is_empty());
                let at = mode.Anonymous1.Anonymous2.dmPosition;
                out.push(Monitor {
                    device: card.DeviceName.to_vec(),
                    id,
                    name: name.unwrap_or_else(|| format!("Display {}", out.len() + 1)),
                    size: [mode.dmPelsWidth, mode.dmPelsHeight],
                    hz: mode.dmDisplayFrequency,
                    main: card.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0,
                    hdr: extra.is_some_and(|x| x.hdr),
                    managed: extra.is_some_and(|x| x.managed),
                    modes: extra.map(|x| x.modes).unwrap_or_default(),
                    target: extra.map(|x| x.target),
                    origin: [at.x, at.y],
                    output: extra.map(|x| x.output),
                    key: d.DeviceKey.to_vec(),
                });
            }
        }
        out
    }

    /// Identifier of the monitor a window is on.
    pub fn monitor_of(window: RawWindowHandle) -> Option<String> {
        let RawWindowHandle::Win32(h) = window else { return None };
        unsafe {
            let mut info: MONITORINFOEXW = zeroed();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            let m = MonitorFromWindow(h.hwnd.get() as _, MONITOR_DEFAULTTONEAREST);
            if GetMonitorInfoW(m, &mut info as *mut _ as *mut MONITORINFO) == 0 {
                return None;
            }
            let device = text(&info.szDevice);
            monitors().into_iter().find(|m| text(&m.device) == device).map(|m| m.id)
        }
    }

    /// Windows build number, for the log.
    pub fn system() -> String {
        let mut buf = [0u16; 32];
        let mut size = size_of_val(&buf) as u32;
        let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
        let value = w!("CurrentBuildNumber");
        let out = buf.as_mut_ptr().cast();
        let code = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key,
                value,
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                out,
                &mut size,
            )
        };
        if code == 0 {
            format!("Windows build {}", text(&buf))
        } else {
            "Windows".into()
        }
    }

    /// Command number for the backlight in the monitor control standard.
    const BRIGHTNESS: u8 = 0x10;

    /// Monitors often miss a command, so try a few times.
    fn patiently(mut f: impl FnMut() -> bool) -> bool {
        (0..4).any(|i| {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(80));
            }
            f()
        })
    }

    impl Monitor {
        /// What the monitor says about itself, as Windows stored it.
        pub fn edid(&self) -> Option<Vec<u8>> {
            // `\\?\DISPLAY#GSM1234#5&1a2b&0&UID1#{...}`
            let mut id = self.id.strip_prefix(r"\\?\")?.split('#');
            let path = [id.next()?, id.next()?, id.next()?].join("\\");
            let key = format!("SYSTEM\\CurrentControlSet\\Enum\\{path}\\Device Parameters\0");
            let key: Vec<u16> = key.encode_utf16().collect();
            let mut data = vec![0u8; 1024];
            let mut size = data.len() as u32;
            let code = unsafe {
                RegGetValueW(
                    HKEY_LOCAL_MACHINE,
                    key.as_ptr(),
                    w!("EDID"),
                    RRF_RT_REG_BINARY,
                    std::ptr::null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            data.truncate(size as usize);
            (code == 0).then_some(data)
        }

        /// Moves a window onto this monitor.
        pub fn bring(&self, window: RawWindowHandle) {
            let RawWindowHandle::Win32(h) = window else { return };
            let [x, y] = self.origin;
            let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            unsafe { SetWindowPos(h.hwnd.get() as _, std::ptr::null_mut(), x + 80, y + 60, 0, 0, flags) };
        }

        fn with_dc<R>(&self, f: impl FnOnce(HDC) -> R) -> Result<R, String> {
            unsafe {
                let dc = CreateDCW(null(), self.device.as_ptr(), null(), null());
                if dc.is_null() {
                    return Err("Windows could not open this display.".into());
                }
                let r = f(dc);
                DeleteDC(dc);
                Ok(r)
            }
        }

        fn target(&self) -> Option<Target<'_>> {
            let (adapter, source) = self.output?;
            Some(Target {
                id: &self.id,
                name: &self.name,
                adapter,
                source,
                key: &self.key,
            })
        }

        /// Switches a Windows setting and waits until it is so. The picture may
        /// go black for a moment.
        pub fn switch(&self, mode: Mode, on: bool) -> Result<(), String> {
            let (adapter, id) = self.target.ok_or("Windows does not know this monitor.")?;
            let set = |kind| unsafe {
                // All of these are the header and one number, whose first bit is the switch.
                let mut state: DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE = zeroed();
                state.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: kind,
                    size: size_of_val(&state) as u32,
                    adapterId: adapter,
                    id,
                };
                state.Anonymous.value = on as u32;
                DisplayConfigSetDeviceInfo(&state.header)
            };
            let mut code = set(match mode {
                Mode::Hdr => 16,
                Mode::Auto => 17,
            });
            if code != 0 && mode == Mode::Hdr {
                // Before Windows 11 24H2.
                code = set(DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE);
            }
            if code != 0 {
                let error = std::io::Error::from_raw_os_error(code);
                return Err(format!("Windows did not change the setting: {error}"));
            }
            for _ in 0..25 {
                let now = details().into_iter().find(|d| d.id.eq_ignore_ascii_case(&self.id));
                if now.is_some_and(|d| d.modes.get(mode) == Some(on)) {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err("Windows accepted the change but did not make it. Try it in Windows' display settings.".into())
        }

        /// Whether Windows uses any profile of ours.
        pub fn profiled(&self) -> bool {
            self.target().is_some_and(|t| mixer::active(&t))
        }

        /// Whether Windows uses exactly this profile of ours, or none.
        pub fn has_profile(&self, p: Option<&Profile>) -> bool {
            // With HDR on, Windows wants a different kind of profile.
            let p = p.filter(|p| !self.hdr || p.mix.is_some());
            self.target()
                .map_or(p.is_none_or(|p| p.mix.is_none()), |t| mixer::is(&t, p))
        }

        /// Sets our profile, or puts back the one from before. Does nothing if
        /// it is so already. Windows may reset the colour tables of all
        /// monitors, so set those afterwards.
        pub fn set_profile(&self, p: Option<&Profile>) -> Result<(), String> {
            let mixes = p.is_some_and(|p| p.mix.is_some());
            match self.target() {
                Some(_) if self.managed && mixes => {
                    Err("Windows manages this monitor's colours itself. Turn that off first.".into())
                }
                Some(_) if self.hdr && mixes => Err("Turn off HDR first.".into()),
                Some(t) => mixer::set(&t, p.filter(|_| !self.hdr)),
                None if !mixes => Ok(()),
                None => Err("Windows does not say which graphics card this display is on.".into()),
            }
        }

        /// Runs `f` with the handle for commands over the display cable (DDC/CI).
        fn with_cable<R>(&self, f: impl FnOnce(HANDLE) -> Option<R>) -> Option<R> {
            unsafe {
                let inside = POINT {
                    x: self.origin[0] + 1,
                    y: self.origin[1] + 1,
                };
                let m = MonitorFromPoint(inside, MONITOR_DEFAULTTONULL);
                let mut n = 0;
                if m.is_null() || GetNumberOfPhysicalMonitorsFromHMONITOR(m, &mut n) == 0 || n == 0 {
                    return None;
                }
                let mut list = vec![PHYSICAL_MONITOR::default(); n as usize];
                if GetPhysicalMonitorsFromHMONITOR(m, n, list.as_mut_ptr()) == 0 {
                    return None;
                }
                // Mirrored monitors share one picture; matching those makes no sense.
                let r = if n == 1 { f(list[0].hPhysicalMonitor) } else { None };
                DestroyPhysicalMonitors(n, list.as_ptr());
                r
            }
        }

        /// The monitor's own brightness setting and its maximum.
        pub fn brightness(&self) -> Option<(u32, u32)> {
            self.with_cable(|h| {
                let mut answer = None;
                patiently(|| {
                    let (mut kind, mut now, mut max) = (0, 0, 0);
                    let ok = unsafe { GetVCPFeatureAndVCPFeatureReply(h, BRIGHTNESS, &mut kind, &mut now, &mut max) };
                    if ok != 0 && max > 0 && now <= max {
                        answer = Some((now, max));
                    }
                    answer.is_some()
                });
                answer
            })
        }

        pub fn set_brightness(&self, value: u32) -> Result<(), String> {
            self.with_cable(|h| patiently(|| unsafe { SetVCPFeature(h, BRIGHTNESS, value) != 0 }).then_some(()))
                .ok_or("The monitor did not accept the brightness command.".into())
        }

        pub fn ramp(&self) -> Result<Ramp, String> {
            let mut raw = [[0u16; 256]; 3];
            if self.with_dc(|dc| unsafe { GetDeviceGammaRamp(dc, raw.as_mut_ptr().cast()) })? == 0 {
                return Err(
                    "This display does not support colour correction through Windows. Remote \
                            desktops and some virtual displays do not."
                        .into(),
                );
            }
            Ok(Ramp(raw.map(|c| c.to_vec())))
        }

        pub fn set_ramp(&self, ramp: &Ramp) -> Result<(), String> {
            let mut raw = [[0u16; 256]; 3];
            for (dst, src) in raw.iter_mut().zip(&ramp.0) {
                if src.len() != 256 {
                    return Err("The saved correction is damaged.".into());
                }
                dst.copy_from_slice(src);
            }
            if self.with_dc(|dc| unsafe { SetDeviceGammaRamp(dc, raw.as_ptr().cast()) })? == 0 {
                return Err(
                    "Windows refused this correction. Its safety limit allows only moderate \
                            changes: first adjust colour temperature on the monitor itself, and check \
                            that HDR is off."
                        .into(),
                );
            }
            Ok(())
        }
    }

    const RUN: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const VALUE: *const u16 = w!("ColorMetr");

    pub fn autostart() -> bool {
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN,
                VALUE,
                RRF_RT_REG_SZ,
                null::<u32>() as _,
                null::<u8>() as _,
                null::<u32>() as _,
            ) == 0
        }
    }

    pub fn set_autostart(on: bool) -> Result<(), String> {
        let code = unsafe {
            if on {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                let cmd: Vec<u16> = format!("\"{}\" --tray\0", exe.display()).encode_utf16().collect();
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    RUN,
                    VALUE,
                    REG_SZ,
                    cmd.as_ptr().cast(),
                    (cmd.len() * 2) as u32,
                )
            } else {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, VALUE)
            }
        };
        if code == 0 {
            Ok(())
        } else {
            Err(format!("Windows could not change the sign-in setting (error {code})."))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Asks every monitor; virtual ones do not answer, which must be fine.
        #[test]
        fn brightness_can_be_asked_for() {
            for m in monitors() {
                println!("{}: brightness {:?}", m.name, m.brightness());
            }
        }

        /// Asks for what is already so, which must be accepted and change nothing.
        #[test]
        fn windows_settings_can_be_reached() {
            for m in monitors() {
                println!("{}: {:?}, hdr {}, managed {}", m.name, m.modes, m.hdr, m.managed);
                for mode in [Mode::Hdr, Mode::Auto] {
                    if let Some(on) = m.modes.get(mode) {
                        m.switch(mode, on).unwrap();
                    }
                }
                let after = monitors().into_iter().find(|x| x.id == m.id).unwrap();
                assert_eq!(after.modes, m.modes);
            }
        }

        /// Uses the real Windows calls and must leave everything as it was.
        #[test]
        fn colour_profile_round_trips() {
            for m in monitors() {
                if !m.has_profile(None) {
                    println!("{}: in use, left alone", m.name);
                    continue;
                }
                let mix = Profile::srgb(Some([[0.9, 0.1, 0.0], [0.02, 0.98, 0.0], [0.0, 0.05, 0.95]]));
                // Without a matrix, like most calibrations.
                let other = Profile::srgb(None);
                let state = || m.target().and_then(|t| mixer::state(&t));
                let before = state();
                println!("{}: before {before:?}", m.name);
                if before.is_none() {
                    // Older Windows: must be refused, not crash.
                    assert!(m.set_profile(Some(&mix)).is_err());
                    continue;
                }
                let set = m.set_profile(Some(&mix));
                println!("set: {set:?}, now {:?}", state());
                let right = m.has_profile(Some(&mix)) && !m.has_profile(None) && !m.has_profile(Some(&other));
                let again = m.set_profile(Some(&other));
                println!("replaced: {again:?}, now {:?}", state());
                let replaced = m.has_profile(Some(&other));
                let cleared = m.set_profile(None);
                println!(
                    "cleared: {cleared:?}, now {:?}\n{}",
                    state(),
                    colormetr_core::log::text()
                );
                set.unwrap();
                again.unwrap();
                cleared.unwrap();
                assert!(right && replaced && m.has_profile(None));
                assert_eq!(state(), before, "must be as it was");
            }
        }

        /// Exercises the real Windows calls; skips where the display has no gamma table.
        #[test]
        fn gamma_table_round_trips() {
            for m in monitors() {
                let Ok(original) = m.ramp() else {
                    println!("{}: no gamma table", m.name);
                    continue;
                };
                let mut r = Ramp::identity();
                r.0[2].iter_mut().for_each(|x| *x = (*x as f64 * 0.95) as u16);
                let set = m.set_ramp(&r);
                let got = m.ramp();
                m.set_ramp(&original).ok();
                println!(
                    "{} {:?}@{} hdr {}: set {set:?}, matches {}",
                    m.name,
                    m.size,
                    m.hz,
                    m.hdr,
                    got == Ok(r)
                );
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Mode, Modes};
    use colormetr_core::calib::Ramp;
    use colormetr_core::profile::Profile;
    use raw_window_handle::RawWindowHandle;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    static RAMPS: Mutex<BTreeMap<String, Ramp>> = Mutex::new(BTreeMap::new());

    static PROFILES: Mutex<BTreeMap<String, Profile>> = Mutex::new(BTreeMap::new());

    /// Of the first pretend display; the second offers neither.
    static MODES: Mutex<(bool, bool)> = Mutex::new((false, false));

    /// How many profile changes fail before one works, as Windows does after
    /// its own colour management was switched off.
    pub static BUSY: Mutex<u32> = Mutex::new(0);

    #[derive(Clone)]
    pub struct Monitor {
        pub id: String,
        pub name: String,
        pub size: [u32; 2],
        pub hz: u32,
        pub main: bool,
        pub hdr: bool,
        pub managed: bool,
        pub modes: Modes,
    }

    /// Two pretend displays, so choosing between them can be tested.
    pub fn monitors() -> Vec<Monitor> {
        let (hdr, auto) = *MODES.lock().unwrap();
        let make = |n: u32, main, size| Monitor {
            id: format!("development-{n}"),
            name: format!("Development display {n}"),
            size,
            hz: 60,
            main,
            hdr: main && (hdr || auto),
            managed: main && auto && !hdr,
            modes: Modes {
                hdr: main.then_some(hdr),
                auto: main.then_some(auto),
            },
        };
        vec![make(1, true, [2560, 1440]), make(2, false, [1920, 1080])]
    }

    pub fn monitor_of(_: RawWindowHandle) -> Option<String> {
        Some("development-1".into())
    }

    pub fn system() -> String {
        format!("{} (development)", std::env::consts::OS)
    }

    impl Monitor {
        pub fn edid(&self) -> Option<Vec<u8>> {
            None
        }

        pub fn bring(&self, _: RawWindowHandle) {}
        pub fn brightness(&self) -> Option<(u32, u32)> {
            None
        }
        pub fn set_brightness(&self, _: u32) -> Result<(), String> {
            Err("Only available on Windows.".into())
        }
        pub fn switch(&self, mode: Mode, on: bool) -> Result<(), String> {
            let mut modes = MODES.lock().unwrap();
            match mode {
                Mode::Hdr => modes.0 = on,
                Mode::Auto => modes.1 = on,
            }
            // Changing it costs the correction, as on Windows.
            RAMPS.lock().unwrap().remove(&self.id);
            PROFILES.lock().unwrap().remove(&self.id);
            Ok(())
        }
        pub fn profiled(&self) -> bool {
            PROFILES.lock().unwrap().contains_key(&self.id)
        }
        pub fn has_profile(&self, p: Option<&Profile>) -> bool {
            PROFILES.lock().unwrap().get(&self.id) == p
        }
        pub fn set_profile(&self, p: Option<&Profile>) -> Result<(), String> {
            let mut busy = BUSY.lock().unwrap();
            if *busy > 0 && p.is_some() {
                *busy -= 1;
                return Err("Windows did not switch to the colour profile.".into());
            }
            let mut all = PROFILES.lock().unwrap();
            if all.get(&self.id) != p {
                RAMPS.lock().unwrap().clear();
            }
            match p {
                Some(p) => all.insert(self.id.clone(), p.clone()),
                None => all.remove(&self.id),
            };
            Ok(())
        }
        pub fn ramp(&self) -> Result<Ramp, String> {
            Ok(RAMPS
                .lock()
                .unwrap()
                .get(&self.id)
                .cloned()
                .unwrap_or_else(Ramp::identity))
        }
        pub fn set_ramp(&self, ramp: &Ramp) -> Result<(), String> {
            RAMPS.lock().unwrap().insert(self.id.clone(), ramp.clone());
            Ok(())
        }
    }

    pub fn autostart() -> bool {
        false
    }

    pub fn set_autostart(_: bool) -> Result<(), String> {
        Err("Only available on Windows.".into())
    }
}
