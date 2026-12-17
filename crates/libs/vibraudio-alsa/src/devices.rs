//! Устройства ALSA. Через `default` (PulseAudio/PipeWire-плагин или `hw`) реальные
//! параметры железа скрыты, поэтому «родной» формат берётся из возможностей PCM
//! `default`: 48 кГц, если поддерживается, и 2 канала, если их максимум >= 2.

use crate::{error::FromAlsa, ffi};
use std::ffi::CString;
use vibraudio_core::{DeviceInfo, Error, NativeFormat, Result, StreamDirection};

/// Выбрать «родной» формат по возможностям PCM (чистая функция, покрыта тестами).
pub(crate) fn native_from_caps(channels_max: u32, rate_48k_ok: bool) -> NativeFormat {
    NativeFormat {
        sample_rate: if rate_48k_ok { 48_000 } else { 44_100 },
        channels: if channels_max >= 2 { 2 } else { 1 },
    }
}

/// Устройство по умолчанию (`"default"`).
pub fn default_device(direction: StreamDirection) -> Result<DeviceInfo> {
    let name = CString::new("default").map_err(|_| Error::DeviceNotFound)?;
    let mut pcm: *mut ffi::SndPcm = std::ptr::null_mut();
    // SAFETY: валидные указатели; хэндл закрывается ниже в любом случае.
    let err = unsafe {
        ffi::snd_pcm_open(
            &mut pcm,
            name.as_ptr(),
            ffi::SndPcmStreamT::from_direction(direction),
            0,
        )
    };
    if err < 0 {
        return Err(Error::from_alsa(err));
    }

    let result = query_caps(pcm);
    // SAFETY: pcm открыт выше и не использован после закрытия.
    unsafe { ffi::snd_pcm_close(pcm) };
    let (channels_max, rate_ok) = result?;

    Ok(DeviceInfo {
        id: "default".to_string(),
        name: "default (ALSA)".to_string(),
        direction,
        is_default: true,
        native: native_from_caps(channels_max, rate_ok),
    })
}

/// Список устройств. Полное перечисление карт (`snd_device_name_hint`) — позже;
/// пока возвращается только устройство по умолчанию.
pub fn list_devices(direction: StreamDirection) -> Result<Vec<DeviceInfo>> {
    Ok(vec![default_device(direction)?])
}

fn query_caps(pcm: *mut ffi::SndPcm) -> Result<(u32, bool)> {
    let mut params: *mut ffi::SndPcmHwParams = std::ptr::null_mut();
    // SAFETY: выделяем и освобождаем hw_params; pcm валиден.
    unsafe {
        let err = ffi::snd_pcm_hw_params_malloc(&mut params);
        if err < 0 || params.is_null() {
            return Err(Error::from_alsa(err));
        }
        let mut out = Err(Error::DeviceNotFound);
        if ffi::snd_pcm_hw_params_any(pcm, params) >= 0 {
            let mut max: u32 = 0;
            if ffi::snd_pcm_hw_params_get_channels_max(params, &mut max) >= 0 {
                let rate_ok = ffi::snd_pcm_hw_params_test_rate(pcm, params, 48_000, 0) == 0;
                out = Ok((max, rate_ok));
            }
        }
        ffi::snd_pcm_hw_params_free(params);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_format_follows_capabilities() {
        assert_eq!(
            native_from_caps(32, true),
            NativeFormat {
                sample_rate: 48_000,
                channels: 2
            }
        );
        assert_eq!(
            native_from_caps(1, true),
            NativeFormat {
                sample_rate: 48_000,
                channels: 1
            }
        );
        assert_eq!(
            native_from_caps(2, false),
            NativeFormat {
                sample_rate: 44_100,
                channels: 2
            }
        );
        assert_eq!(native_from_caps(0, false).channels, 1);
    }

    #[test]
    fn default_device_does_not_crash_without_sound_card() {
        // В CI звуковой карты может не быть: допустим и Ok, и Err, но не паника/UB.
        for d in [StreamDirection::Playback, StreamDirection::Capture] {
            if let Ok(info) = default_device(d) {
                assert!(info.is_default);
                assert!(info.native.channels >= 1);
            }
        }
    }
}
