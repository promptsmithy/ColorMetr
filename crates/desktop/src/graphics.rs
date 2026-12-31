//! How the window is drawn, and what that costs in memory.

use colormetr_core::log;
use eframe::egui_wgpu::{RenderState, WgpuSetup};
use eframe::wgpu;
use std::sync::Arc;
use std::time::Duration;

/// Settings for the graphics library, chosen to need little memory.
pub fn options() -> eframe::NativeOptions {
    let mut options = eframe::NativeOptions::default();
    load_system_files();
    if let WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        // The library starts every system it is allowed to use, and each one can
        // load a part of the graphics driver. Other platforms keep its choice.
        let chosen = std::env::var_os("WGPU_BACKEND").is_some();
        if cfg!(windows) && !chosen && has_dx12() {
            setup.instance_descriptor.backends = wgpu::Backends::DX12;
        }
        // The other compiler would be looked for next to our EXE, and used from there.
        setup.instance_descriptor.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
        log!("graphics systems to try: {:?}", setup.instance_descriptor.backends);
        // A few flat shapes do not need the large blocks reserved for games.
        let usual = setup.device_descriptor.clone();
        setup.device_descriptor = Arc::new(move |adapter| wgpu::DeviceDescriptor {
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..usual(adapter)
        });
    }
    options
}

/// Logs what draws the window, and the memory in use now and later.
pub fn report(state: Option<&RenderState>) {
    if let Some(s) = state {
        let i = s.adapter.get_info();
        log!("drawn by {} with {:?}, driver {}", i.name, i.backend, i.driver_info);
    }
    memory("window created");
    std::thread::spawn(|| {
        for (wait, when) in [(10, "10 seconds later"), (50, "a minute later")] {
            std::thread::sleep(Duration::from_secs(wait));
            memory(when);
        }
    });
}

#[cfg(not(windows))]
fn has_dx12() -> bool {
    false
}

#[cfg(not(windows))]
pub fn memory(_: &str) {}

/// Our EXE is often in the Downloads folder. Windows looks for its libraries next
/// to it first, so a website could put a false one there. The number tells
/// Windows to take those the EXE lists only from its own folder. It is the field
/// `DependentLoadFlags` of `IMAGE_LOAD_CONFIG_DIRECTORY64`, found by this name.
#[cfg(windows)]
#[used]
#[unsafe(no_mangle)]
pub static _load_config_used: LoadConfig = LoadConfig {
    size: size_of::<LoadConfig>() as u32,
    before: [0; 74],
    dependent_load_flags: windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32 as u16,
    after: [0; 30],
};

#[cfg(windows)]
#[repr(C)]
pub struct LoadConfig {
    size: u32,
    before: [u8; 74],
    dependent_load_flags: u16,
    after: [u64; 30],
}

/// The same for those which the graphics library loads by name later: Windows
/// then uses the ones that are already there.
#[cfg(windows)]
fn load_system_files() {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    for name in [
        "dxgi.dll",
        "d3d12.dll",
        "d3dcompiler_47.dll",
        "dcomp.dll",
        "uxtheme.dll",
        "shcore.dll",
    ] {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // Stays loaded on purpose. Older Windows does not have all of them.
        unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    }
}

#[cfg(not(windows))]
fn load_system_files() {}

/// Whether a graphics card here can use DirectX 12. Creates nothing.
#[cfg(windows)]
fn has_dx12() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows_sys::core::{GUID, HRESULT, w};
    type Create =
        unsafe extern "system" fn(*const std::ffi::c_void, i32, *const GUID, *mut *mut std::ffi::c_void) -> HRESULT;
    const DEVICE: GUID = GUID::from_u128(0x189819f1_1db6_4b57_be54_1821339b85f7);
    const LEVEL_11_0: i32 = 0xb000;
    unsafe {
        let dll = LoadLibraryExW(w!("d3d12.dll"), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if dll.is_null() {
            return false;
        }
        let Some(create) = GetProcAddress(dll, c"D3D12CreateDevice".as_ptr().cast()) else {
            return false;
        };
        // The documented signature. Without a place for the result it only checks.
        let create = std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create);
        create(std::ptr::null(), LEVEL_11_0, &DEVICE, std::ptr::null_mut()) >= 0
    }
}

/// Logs the memory in use and which parts of graphics drivers are loaded.
#[cfg(windows)]
pub fn memory(when: &str) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    use windows_sys::core::w;
    let mut m = PROCESS_MEMORY_COUNTERS_EX2::default();
    let size = size_of_val(&m) as u32;
    m.cb = size;
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut m).cast(), size) } == 0 {
        // Before Windows 10 22H2.
        return;
    }
    let loaded: Vec<_> = [
        ("DirectX 12", w!("d3d12.dll")),
        ("Vulkan", w!("vulkan-1.dll")),
        ("OpenGL", w!("opengl32.dll")),
        ("NVIDIA DirectX", w!("nvwgf2umx.dll")),
        ("NVIDIA OpenGL and Vulkan", w!("nvoglv64.dll")),
        ("software drawing", w!("d3d10warp.dll")),
    ]
    .into_iter()
    .filter(|(_, file)| !unsafe { GetModuleHandleW(*file) }.is_null())
    .map(|(name, _)| name)
    .collect();
    let mb = |x: usize| x >> 20;
    log!(
        "memory, {when}: {} MB as in Task Manager, {} MB with shared, {} MB reserved; loaded: {}",
        mb(m.PrivateWorkingSetSize),
        mb(m.WorkingSetSize),
        mb(m.PrivateUsage),
        loaded.join(", ")
    );
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn windows_can_be_asked() {
        println!("DirectX 12: {}", super::has_dx12());
        super::memory("test");
    }
}
