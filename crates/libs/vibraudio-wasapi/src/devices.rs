//! Перечисление устройств WASAPI: устройство по умолчанию и список активных.

use crate::com::*;
use crate::error::FromWindows;
use crate::ffi::*;
use std::ffi::c_void;
use std::ptr;
use vibraudio_core::{DeviceInfo, Error, NativeFormat, Result, StreamDirection};

/// Устройство по умолчанию для направления.
pub fn default_device(direction: StreamDirection) -> Result<DeviceInfo> {
    let enumerator = create_enumerator()?;
    let device = default_endpoint(&enumerator, direction)?;
    device_info(&device, direction, true)
}

/// Все активные устройства направления; `is_default` выставлен у устройства по умолчанию.
pub fn list_devices(direction: StreamDirection) -> Result<Vec<DeviceInfo>> {
    let enumerator = create_enumerator()?;
    let default_id = default_endpoint(&enumerator, direction)
        .and_then(|d| device_id(&d))
        .ok();

    let mut collection: *mut c_void = ptr::null_mut();
    // SAFETY: enumerator валиден; выходной указатель валиден.
    let hr = unsafe {
        IMMDeviceEnumerator_EnumAudioEndpoints(
            enumerator.as_ptr(),
            flow(direction),
            DEVICE_STATE_ACTIVE,
            &mut collection,
        )
    };
    if hr < 0 {
        return Err(Error::from_windows(hr));
    }
    let collection =
        ComPtr::new(collection as *mut IMMDeviceCollection).ok_or(Error::DeviceNotFound)?;

    let mut count = 0u32;
    // SAFETY: collection валиден.
    let hr = unsafe { IMMDeviceCollection_GetCount(collection.as_ptr(), &mut count) };
    if hr < 0 {
        return Err(Error::from_windows(hr));
    }

    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mut dev: *mut IMMDevice = ptr::null_mut();
        // SAFETY: индекс < count.
        let hr = unsafe { IMMDeviceCollection_Item(collection.as_ptr(), i, &mut dev) };
        let Some(dev) = (if hr >= 0 { ComPtr::new(dev) } else { None }) else {
            continue;
        };
        let is_default = default_id
            .as_deref()
            .is_some_and(|d| device_id(&dev).is_ok_and(|id| id == d));
        if let Ok(info) = device_info(&dev, direction, is_default) {
            out.push(info);
        }
    }
    Ok(out)
}

pub(crate) fn device_id(device: &ComPtr<IMMDevice>) -> Result<String> {
    let mut p: *mut u16 = ptr::null_mut();
    // SAFETY: device валиден.
    let hr = unsafe { IMMDevice_GetId(device.as_ptr(), &mut p) };
    if hr < 0 || p.is_null() {
        return Err(Error::from_windows(hr));
    }
    // SAFETY: GetId вернул NUL-терминированную строку, которую освобождаем CoTaskMemFree.
    let id = unsafe { wide_ptr_to_string(p) };
    unsafe { CoTaskMemFree(p as *mut c_void) };
    Ok(id)
}

fn friendly_name(device: &ComPtr<IMMDevice>) -> Option<String> {
    let mut store: *mut IPropertyStore = ptr::null_mut();
    // SAFETY: device валиден.
    let hr = unsafe { IMMDevice_OpenPropertyStore(device.as_ptr(), STGM_READ, &mut store) };
    if hr < 0 {
        return None;
    }
    let store = ComPtr::new(store)?;
    let mut var = PROPVARIANT::empty();
    // SAFETY: store валиден, var — выходная структура нужного размера.
    let hr =
        unsafe { IPropertyStore_GetValue(store.as_ptr(), &PKEY_Device_FriendlyName, &mut var) };
    if hr < 0 {
        return None;
    }
    let name = if var.vt == VT_LPWSTR {
        // SAFETY: для VT_LPWSTR первое слово объединения — указатель на строку.
        Some(unsafe { wide_ptr_to_string(var.val[0] as *const u16) })
    } else {
        None
    };
    // SAFETY: освобождаем строку, принадлежащую PROPVARIANT.
    unsafe { PropVariantClear(&mut var) };
    name.filter(|n| !n.is_empty())
}

fn native_format(device: &ComPtr<IMMDevice>) -> Option<NativeFormat> {
    let mut client: *mut IAudioClient = ptr::null_mut();
    // SAFETY: device валиден.
    let hr = unsafe {
        IMMDevice_Activate(
            device.as_ptr(),
            &IID_IAudioClient,
            CLSCTX_INPROC_SERVER,
            ptr::null_mut(),
            &mut client as *mut *mut _ as *mut *mut c_void,
        )
    };
    if hr < 0 {
        return None;
    }
    let client = ComPtr::new(client)?;
    let mut mix: *mut WAVEFORMATEX = ptr::null_mut();
    // SAFETY: client валиден.
    let hr = unsafe { IAudioClient_GetMixFormat(client.as_ptr(), &mut mix) };
    if hr < 0 || mix.is_null() {
        return None;
    }
    // SAFETY: GetMixFormat вернул валидную структуру; освобождаем CoTaskMemFree.
    let fmt = unsafe { *mix };
    unsafe { CoTaskMemFree(mix as *mut c_void) };
    Some(NativeFormat {
        sample_rate: fmt.nSamplesPerSec,
        channels: fmt.nChannels,
    })
}

fn device_info(
    device: &ComPtr<IMMDevice>,
    direction: StreamDirection,
    is_default: bool,
) -> Result<DeviceInfo> {
    let id = device_id(device)?;
    let name = friendly_name(device).unwrap_or_else(|| id.clone());
    let native = native_format(device).unwrap_or(NativeFormat {
        sample_rate: 48_000,
        channels: 2,
    });
    Ok(DeviceInfo {
        id,
        name,
        direction,
        is_default,
        native,
    })
}
