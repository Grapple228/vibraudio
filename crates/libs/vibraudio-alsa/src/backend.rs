use vibraudio_core::{
    AudioConfig, AudioFormatInfo, Backend, Channels, Error, Result, StreamDirection, sample::Sample,
};

use crate::{
    error::FromAlsa,
    ffi::{self, SndPcmFormatT},
};
use std::{ffi::CString, marker::PhantomData};

unsafe impl<S: Sample> Send for AlsaBackend<S> {}
unsafe impl<S: Sample> Sync for AlsaBackend<S> {}

pub struct AlsaBackend<S: Sample> {
    handle: *mut ffi::SndPcm,
    c_name: CString,
    _phantom: PhantomData<S>,
}

pub const FRAMES: usize = 128;

/// Сколько раз подряд пытаемся восстановить поток после xrun в одном write.
const MAX_RECOVERIES: u32 = 8;

impl<S: Sample> Backend<S> for AlsaBackend<S> {
    fn open(name: &str, direction: StreamDirection) -> Result<Self> {
        let c_name = CString::new(name).map_err(|_| Error::DeviceNotFound)?;
        let mut handle: *mut ffi::SndPcm = std::ptr::null_mut();

        let err = unsafe {
            ffi::snd_pcm_open(
                &mut handle,
                c_name.as_ptr(),
                ffi::SndPcmStreamT::from_direction(direction),
                0,
            )
        };

        if err < 0 {
            return Err(Error::from_alsa(err));
        }

        Ok(AlsaBackend {
            handle,
            c_name,
            _phantom: PhantomData,
        })
    }

    fn supported_formats(&self) -> Result<Vec<AudioFormatInfo>> {
        // ALSA поддерживает практически любые форматы
        let formats = vec![
            AudioFormatInfo::new(Channels::Mono, 44100, 16, 1),
            AudioFormatInfo::new(Channels::Stereo, 44100, 16, 1),
            AudioFormatInfo::new(Channels::Mono, 48000, 16, 1),
            AudioFormatInfo::new(Channels::Stereo, 48000, 16, 1),
            AudioFormatInfo::new(Channels::Mono, 44100, 24, 1),
            AudioFormatInfo::new(Channels::Stereo, 44100, 24, 1),
            AudioFormatInfo::new(Channels::Mono, 48000, 24, 1),
            AudioFormatInfo::new(Channels::Stereo, 48000, 24, 1),
        ];
        Ok(formats)
    }

    fn configure(&mut self, config: &AudioConfig) -> Result<()> {
        let err = unsafe {
            crate::ffi::snd_pcm_set_params(
                self.handle,
                SndPcmFormatT::from_sample_format(S::sample_format()),
                crate::ffi::SndPcmAccessT::RwInterleaved,
                config.channels as u32,
                config.sample_rate,
                1,
                config.latency,
            )
        };

        if err < 0 {
            return Err(Error::from_alsa(err));
        }

        Ok(())
    }

    fn write_frames(&mut self, buffer: &[S], channels: Channels) -> Result<usize> {
        let frames = buffer.len() / channels.as_usize();
        let mut written = 0;
        // Ограничение попыток восстановления: раньше цикл мог крутиться бесконечно.
        let mut recoveries = 0u32;

        while written < frames {
            let remaining = frames - written;
            let offset = written * channels.as_usize();

            let result: crate::ffi::SndPcmSframesT = unsafe {
                crate::ffi::snd_pcm_writei(
                    self.handle,
                    buffer[offset..].as_ptr() as *const _,
                    remaining as crate::ffi::SndPcmUframesT,
                )
            };

            if result < 0 {
                let recovered =
                    unsafe { crate::ffi::snd_pcm_recover(self.handle, result as i32, 1) };

                recoveries += 1;
                if recovered < 0 || recoveries > MAX_RECOVERIES {
                    return Err(Error::from_alsa(if recovered < 0 {
                        recovered
                    } else {
                        result as i32
                    }));
                }

                continue;
            }

            written += result as usize;
        }

        Ok(written)
    }

    fn read_frames(&self, buffer: &mut [S], channels: Channels) -> Result<usize> {
        let frames = buffer.len() / channels as usize;
        let result: crate::ffi::SndPcmSframesT = unsafe {
            crate::ffi::snd_pcm_readi(
                self.handle,
                buffer.as_mut_ptr() as *mut _,
                frames as crate::ffi::SndPcmUframesT,
            )
        };

        if result < 0 {
            let recovered = unsafe { crate::ffi::snd_pcm_recover(self.handle, result as i32, 1) };
            if recovered < 0 {
                return Err(Error::from_alsa(recovered));
            }
            return Ok(0);
        }

        Ok(result as usize)
    }

    fn reset(&mut self) -> Result<()> {
        let err = unsafe { ffi::snd_pcm_reset(self.handle) };
        if err < 0 {
            return Err(Error::from_alsa(err));
        }
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        // Идемпотентно: повторный close (явный + Drop) не должен закрывать хэндл дважды.
        if self.handle.is_null() {
            return Ok(());
        }
        unsafe {
            ffi::snd_pcm_drain(self.handle);
            ffi::snd_pcm_close(self.handle);
        }
        self.handle = std::ptr::null_mut();
        Ok(())
    }
}

impl<S: Sample> Drop for AlsaBackend<S> {
    fn drop(&mut self) {
        _ = self.close();

        tracing::debug!(
            "Device {} is dropped",
            self.c_name.to_str().unwrap_or("undefined")
        );
    }
}
