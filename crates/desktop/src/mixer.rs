//! Gives Windows the colour profile of a calibrated display. What was set before
//! is remembered and put back.

use colormetr_core::log;
use colormetr_core::profile::{self, Profile};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{LUID, LocalFree};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::UI::ColorSystem::*;
use windows_sys::core::{BOOL, HRESULT, PCWSTR, PWSTR, w};

const USER: WCS_PROFILE_MANAGEMENT_SCOPE = WCS_PROFILE_MANAGEMENT_SCOPE_CURRENT_USER;
/// 'mntr', the profile class of displays.
const DISPLAYS: u32 = 0x6D6E_7472;
/// All our profiles start with this, so leftovers can be recognised.
const PREFIX: &str = "ColorMetr-";

/// The display as the profile functions want it.
pub struct Target<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub adapter: LUID,
    pub source: u32,
    /// Registry key of the monitor, which older functions use as its name.
    pub key: &'a [u16],
}

type Scope = WCS_PROFILE_MANAGEMENT_SCOPE;
type Add = unsafe extern "system" fn(Scope, PCWSTR, LUID, u32, BOOL, BOOL) -> HRESULT;
type Remove = unsafe extern "system" fn(Scope, PCWSTR, LUID, u32, BOOL) -> HRESULT;
type SetDefault = unsafe extern "system" fn(Scope, PCWSTR, COLORPROFILETYPE, COLORPROFILESUBTYPE, LUID, u32) -> HRESULT;
type GetDefault =
    unsafe extern "system" fn(Scope, LUID, u32, COLORPROFILETYPE, COLORPROFILESUBTYPE, *mut PWSTR) -> HRESULT;
type GetList = unsafe extern "system" fn(Scope, LUID, u32, *mut *mut PWSTR, *mut u32) -> HRESULT;
type GetScope = unsafe extern "system" fn(LUID, u32, *mut Scope) -> HRESULT;

/// Missing before Windows 11, so they are looked up instead of linked: the
/// app would not even start there otherwise.
struct Api {
    add: Add,
    remove: Remove,
    set_default: SetDefault,
    get_default: GetDefault,
    get_list: GetList,
    get_scope: GetScope,
}

#[allow(clippy::missing_transmute_annotations)]
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let dll = LoadLibraryExW(w!("mscms.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if dll.is_null() {
            return None;
        }
        let find = |name: &std::ffi::CStr| GetProcAddress(dll, name.as_ptr().cast());
        // The types above are the documented ones.
        Some(Api {
            add: std::mem::transmute::<_, Add>(find(c"ColorProfileAddDisplayAssociation")?),
            remove: std::mem::transmute::<_, Remove>(find(c"ColorProfileRemoveDisplayAssociation")?),
            set_default: std::mem::transmute::<_, SetDefault>(find(c"ColorProfileSetDisplayDefaultAssociation")?),
            get_default: std::mem::transmute::<_, GetDefault>(find(c"ColorProfileGetDisplayDefault")?),
            get_list: std::mem::transmute::<_, GetList>(find(c"ColorProfileGetDisplayList")?),
            get_scope: std::mem::transmute::<_, GetScope>(find(c"ColorProfileGetDisplayUserScope")?),
        })
    })
    .as_ref()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// File name of a string Windows returned.
unsafe fn name(s: PWSTR) -> String {
    unsafe {
        let len = (0..).take_while(|i| *s.add(*i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
        text.rsplit(['\\', '/']).next().unwrap_or_default().to_string()
    }
}

fn ours(name: &str) -> bool {
    name.get(..PREFIX.len()).is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
}

impl Api {
    fn default(&self, t: &Target) -> Option<String> {
        let mut out = null_mut();
        unsafe {
            let sub = CPST_STANDARD_DISPLAY_COLOR_MODE;
            let code = (self.get_default)(USER, t.adapter, t.source, CPT_ICC, sub, &mut out);
            if code < 0 || out.is_null() {
                return None;
            }
            let n = name(out);
            LocalFree(out.cast());
            Some(n)
        }
    }

    fn list(&self, t: &Target) -> Vec<String> {
        let (mut list, mut n) = (null_mut(), 0);
        unsafe {
            if (self.get_list)(USER, t.adapter, t.source, &mut list, &mut n) < 0 || list.is_null() {
                return Vec::new();
            }
            let names = (0..n as usize).map(|i| name(*list.add(i))).collect();
            LocalFree(list.cast());
            names
        }
    }

    fn scope(&self, t: &Target) -> Option<Scope> {
        let mut scope = 0;
        (unsafe { (self.get_scope)(t.adapter, t.source, &mut scope) } >= 0).then_some(scope)
    }

    /// Takes all our profiles away except `keep`.
    fn clean(&self, t: &Target, keep: Option<&str>) {
        for n in self.list(t).iter().filter(|n| ours(n)) {
            if keep.is_some_and(|k| k.eq_ignore_ascii_case(n)) {
                continue;
            }
            let file = wide(n);
            let code = unsafe { (self.remove)(USER, file.as_ptr(), t.adapter, t.source, 0) };
            let deleted = unsafe { UninstallColorProfileW(null(), file.as_ptr(), 1) };
            log!("removed colour profile {n}: {code:#x}, file deleted {}", deleted != 0);
        }
    }
}

/// How Windows was set up before we changed it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Before {
    default: Option<String>,
    /// The user had no settings of their own for this display.
    system_wide: bool,
}

type Notes = BTreeMap<String, Before>;

fn notes_file() -> Result<PathBuf, String> {
    Ok(crate::store::folder()
        .ok_or("No folder to save in.")?
        .join("windows-profiles.json"))
}

fn read_notes() -> Notes {
    let read = || serde_json::from_slice(&std::fs::read(notes_file().ok()?).ok()?).ok();
    read().unwrap_or_default()
}

fn write_notes(notes: &Notes) -> Result<(), String> {
    let write = |p: &Path| {
        std::fs::create_dir_all(p.parent().unwrap_or(p))?;
        std::fs::write(p, serde_json::to_vec(notes)?)
    };
    write(&notes_file()?).map_err(|e| format!("Could not save the old colour profile: {e}"))
}

fn contents(t: &Target, p: &Profile) -> Vec<u8> {
    profile::icc(p, &format!("ColorMetr {}", t.name))
}

/// Differs for every monitor and every content.
fn file_name(t: &Target, p: &Profile) -> String {
    let bytes = t.id.bytes().chain(contents(t, p));
    let hash = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    });
    format!("{PREFIX}{hash:016x}.icm")
}

/// What Windows says now: default profile, all profiles, whose settings.
#[cfg(test)]
pub fn state(t: &Target) -> Option<(Option<String>, Vec<String>, Option<Scope>)> {
    let api = api()?;
    Some((api.default(t), api.list(t), api.scope(t)))
}

/// Whether one of our profiles is in use.
pub fn active(t: &Target) -> bool {
    api().and_then(|a| a.default(t)).is_some_and(|n| ours(&n))
}

/// Whether the display has exactly this profile, or none of ours.
pub fn is(t: &Target, p: Option<&Profile>) -> bool {
    if api().is_none() {
        // Older Windows gets no profile, and only misses it for mixing.
        return p.is_none_or(|p| p.mix.is_none());
    }
    let now = api().and_then(|a| a.default(t)).filter(|n| ours(n));
    match (now, p) {
        (Some(n), Some(p)) => n.eq_ignore_ascii_case(&file_name(t, p)),
        (None, None) => true,
        _ => false,
    }
}

pub fn set(t: &Target, p: Option<&Profile>) -> Result<(), String> {
    match p {
        _ if is(t, p) => Ok(()),
        Some(p) => {
            let result = apply(t, p);
            if result.is_err() {
                let _ = clear(t);
            }
            result
        }
        None => clear(t),
    }
}

fn apply(t: &Target, p: &Profile) -> Result<(), String> {
    let api = api().ok_or("Mixing colours needs Windows 11.")?;
    let scope = api.scope(t);
    let mut notes = read_notes();
    if !notes.contains_key(t.id) {
        let before = Before {
            default: api.default(t).filter(|n| !ours(n)),
            system_wide: scope == Some(WCS_PROFILE_MANAGEMENT_SCOPE_SYSTEM_WIDE),
        };
        log!("colour profile before: {before:?}");
        notes.insert(t.id.into(), before);
        // Without this note it could not be undone, so stop if it fails.
        write_notes(&notes)?;
    }
    let file = file_name(t, p);
    let path = notes_file()?.with_file_name(&file);
    std::fs::write(&path, contents(t, p)).map_err(|e| format!("Could not write the colour profile: {e}"))?;
    let installed = unsafe { InstallColorProfileW(null(), wide(&path.to_string_lossy()).as_ptr()) } != 0;
    let error = std::io::Error::last_os_error();
    let _ = std::fs::remove_file(&path);
    if !installed {
        return Err(format!("Windows did not accept the colour profile: {error}"));
    }
    if scope != Some(USER) {
        let ok = unsafe { WcsSetUsePerUserProfiles(t.key.as_ptr(), DISPLAYS, 1) };
        log!("own colour settings for this display: {}", ok != 0);
    }
    let code = unsafe { (api.add)(USER, wide(&file).as_ptr(), t.adapter, t.source, 1, 0) };
    log!(
        "colour profile {file}: {code:#x}, default is now {:?}, scope {:?}",
        api.default(t),
        api.scope(t)
    );
    if code < 0 || !is(t, Some(p)) {
        return Err("Windows did not switch to the colour profile.".into());
    }
    api.clean(t, Some(&file));
    Ok(())
}

fn clear(t: &Target) -> Result<(), String> {
    // Never used on systems without these functions.
    let Some(api) = api() else { return Ok(()) };
    api.clean(t, None);
    let mut notes = read_notes();
    if let Some(before) = notes.get(t.id).cloned() {
        if let Some(d) = &before.default {
            let sub = CPST_STANDARD_DISPLAY_COLOR_MODE;
            let code = unsafe { (api.set_default)(USER, wide(d).as_ptr(), CPT_ICC, sub, t.adapter, t.source) };
            log!("put back colour profile {d}: {code:#x}");
        }
        if before.system_wide {
            let ok = unsafe { WcsSetUsePerUserProfiles(t.key.as_ptr(), DISPLAYS, 0) };
            log!("back to the settings for all users: {}", ok != 0);
        }
        notes.remove(t.id);
        write_notes(&notes)?;
    }
    if is(t, None) {
        Ok(())
    } else {
        Err("Windows did not remove ColorMetr's colour profile. Remove it in Settings > System > Display > Color management.".into())
    }
}
