//! ColorMetr for iPhone: pairs with the desktop app and measures its patches.

#[cfg(all(target_os = "ios", not(target_abi = "sim")))]
mod camera;
#[cfg(all(target_os = "ios", target_abi = "sim"))]
#[path = "camera_sim.rs"]
mod camera;
#[cfg(any(test, all(target_os = "ios", not(target_abi = "sim"))))]
mod raw;
#[cfg(target_os = "ios")]
mod signal;
#[cfg(target_os = "ios")]
mod ui;

fn main() {
    #[cfg(target_os = "ios")]
    ui::launch();
    #[cfg(not(target_os = "ios"))]
    eprintln!("This app runs on iPhone. Build it with scripts/build-ipa.sh.");
}
