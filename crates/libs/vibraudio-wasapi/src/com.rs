//! Небольшие COM-помощники: RAII-указатель, инициализация COM, строки UTF-16.

use crate::error::FromWindows;
use crate::ffi::*;
use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;
use tracing::{debug, error};
use vibraudio_core::{Error, Result, StreamDirection};

const COINIT_MULTITHREADED: u32 = 0x0;

static COM_INITIALIZED: OnceLock<()> = OnceLock::new();

pub(crate) fn ensure_com_initialized() {
    COM_INITIALIZED.get_or_init(|| unsafe {
        let hr = CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED);
        if hr < 0 {
            error!("CoInitializeEx failed with code: {}", hr);
        } else {
            debug!("COM initialized successfully");
        }
    });
}

/// Владеющий COM-указатель: `Release` в `Drop`.
pub(crate) struct ComPtr<T>(*mut T);

impl<T> ComPtr<T> {
    pub(crate) fn new(p: *mut T) -> Option<Self> {
        if p.is_null() { None } else { Some(Self(p)) }
    }

    pub(crate) fn as_ptr(&self) -> *mut T {
        self.0
    }

    /// Забрать указатель, не вызывая `Release`.
    pub(crate) fn into_raw(self) -> *mut T {
        let p = self.0;
        std::mem::forget(self);
        p
    }
}

impl<T> Drop for ComPtr<T> {
    fn drop(&mut self) {
        // SAFETY: указатель получен от COM и принадлежит нам.
        unsafe { com_release(self.0 as *mut c_void) };
    }
}

pub(crate) fn flow(direction: StreamDirection) -> EDataFlow {
    match direction {
        StreamDirection::Playback => EDataFlow::eRender,
        StreamDirection::Capture => EDataFlow::eCapture,
    }
}

pub(crate) fn create_enumerator() -> Result<ComPtr<IMMDeviceEnumerator>> {
    ensure_com_initialized();
    let mut enumerator: *mut IMMDeviceEnumerator = ptr::null_mut();
    // SAFETY: валидные GUID и выходной указатель.
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MMDeviceEnumerator,
            ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IMMDeviceEnumerator,
            &mut enumerator as *mut *mut _ as *mut *mut c_void,
        )
    };
    if hr < 0 {
        error!("Failed to create MMDeviceEnumerator: {}", hr);
        return Err(Error::from_windows(hr));
    }
    ComPtr::new(enumerator).ok_or(Error::DeviceNotFound)
}

/// Конечная точка по умолчанию (роль Console).
pub(crate) fn default_endpoint(
    enumerator: &ComPtr<IMMDeviceEnumerator>,
    direction: StreamDirection,
) -> Result<ComPtr<IMMDevice>> {
    let mut device: *mut IMMDevice = ptr::null_mut();
    // SAFETY: enumerator валиден, выходной указатель валиден.
    let hr = unsafe {
        IMMDeviceEnumerator_GetDefaultAudioEndpoint(
            enumerator.as_ptr(),
            flow(direction),
            ERole::eConsole,
            &mut device,
        )
    };
    if hr < 0 {
        error!("Failed to get default audio endpoint: {}", hr);
        return Err(Error::from_windows(hr));
    }
    ComPtr::new(device).ok_or(Error::DeviceNotFound)
}

/// Конечная точка по идентификатору (`IMMDevice::GetId`).
pub(crate) fn endpoint_by_id(
    enumerator: &ComPtr<IMMDeviceEnumerator>,
    id: &str,
) -> Result<ComPtr<IMMDevice>> {
    let wide = to_wide(id);
    let mut device: *mut IMMDevice = ptr::null_mut();
    // SAFETY: wide — валидная NUL-терминированная строка UTF-16.
    let hr =
        unsafe { IMMDeviceEnumerator_GetDevice(enumerator.as_ptr(), wide.as_ptr(), &mut device) };
    if hr < 0 {
        return Err(Error::DeviceNotFound);
    }
    ComPtr::new(device).ok_or(Error::DeviceNotFound)
}

pub(crate) fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// # Safety
/// `p` — NUL-терминированная строка UTF-16 или null.
pub(crate) unsafe fn wide_ptr_to_string(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: контракт функции.
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_roundtrip() {
        let w = to_wide("Микрофон (USB) é");
        assert_eq!(*w.last().unwrap(), 0);
        assert_eq!(
            unsafe { wide_ptr_to_string(w.as_ptr()) },
            "Микрофон (USB) é"
        );
        assert_eq!(unsafe { wide_ptr_to_string(std::ptr::null()) }, "");
    }
}
