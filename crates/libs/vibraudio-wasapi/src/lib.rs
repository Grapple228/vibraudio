mod backend;
mod com;
mod devices;
mod error;
pub mod ffi;

pub use backend::FRAMES;
pub use backend::WasapiBackend;
pub use devices::{default_device, list_devices};

#[cfg(target_os = "windows")]
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(
    _hinst: *mut std::ffi::c_void,
    _reason: u32,
    _reserved: *mut std::ffi::c_void,
) -> u32 {
    unsafe {
        let _ = ffi::CoInitializeEx(std::ptr::null_mut(), 0x0);
    }
    1
}
