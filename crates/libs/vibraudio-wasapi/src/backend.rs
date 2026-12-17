// ./src/backend.rs
use crate::com::*;
use crate::error::FromWindows;
use crate::ffi::*;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, Ordering};
use tracing::{debug, error, info};
use vibraudio_core::Channels;
use vibraudio_core::{
    AudioConfig, AudioFormatInfo, Backend, Error, Result, SampleFormat, StreamDirection,
    sample::Sample,
};
use vibraudio_rt::CarryBuf;

pub const FRAMES: usize = 512;

/// Сколько ждём события устройства перед возвратом «ничего не готово».
/// Событие приходит раз в период движка (~10 мс), так что это запас, а не латентность.
const WAIT_MS: u32 = 20;

/// WASAPI shared-режим, event-driven.
///
/// * Формат потока ВСЕГДА равен запрошенному (`AUTOCONVERTPCM`): движок ОС сам
///   приводит его к формату микшера, поэтому устройство с 44.1 кГц или mono-микрофон
///   не меняют формат, который видит приложение.
/// * `write_frames`/`read_frames` блокируются на событии устройства (как `snd_pcm_*i`
///   в ALSA) вместо опроса со сном.
pub struct WasapiBackend<S: Sample> {
    client: *mut IAudioClient,
    render_client: AtomicPtr<IAudioRenderClient>,
    capture_client: AtomicPtr<IAudioCaptureClient>,
    device: *mut IMMDevice,
    event: *mut c_void,
    direction: StreamDirection,
    buffer_size_frames: u32,
    channels: u16,
    sample_rate: u32,
    /// Хвост пакета захвата, не поместившийся в буфер вызывающего.
    carry: Mutex<Option<CarryBuf<S>>>,
    _phantom: PhantomData<S>,
}

impl<S: Sample> WasapiBackend<S> {
    pub fn new() -> Result<Self> {
        ensure_com_initialized();
        Ok(WasapiBackend {
            client: ptr::null_mut(),
            render_client: AtomicPtr::new(ptr::null_mut()),
            capture_client: AtomicPtr::new(ptr::null_mut()),
            device: ptr::null_mut(),
            event: ptr::null_mut(),
            direction: StreamDirection::Playback,
            buffer_size_frames: 0,
            channels: 0,
            sample_rate: 0,
            carry: Mutex::new(None),
            _phantom: PhantomData,
        })
    }

    fn requested_format(config: &AudioConfig) -> Result<WAVEFORMATEX> {
        let (tag, bits) = match S::sample_format() {
            SampleFormat::FloatLe => (3u16, 32u16),
            SampleFormat::S16Le => (1u16, 16u16),
            SampleFormat::S16Be => return Err(Error::InvalidConfig),
        };
        let ch = config.channels.as_u16();
        let bytes = bits / 8;
        Ok(WAVEFORMATEX {
            wFormatTag: tag,
            nChannels: ch,
            nSamplesPerSec: config.sample_rate,
            nAvgBytesPerSec: config.sample_rate * ch as u32 * bytes as u32,
            nBlockAlign: ch * bytes,
            wBitsPerSample: bits,
            cbSize: 0,
        })
    }

    fn wait_event(&self) {
        if !self.event.is_null() {
            // SAFETY: event — валидный event-handle, созданный в configure.
            unsafe { WaitForSingleObject(self.event, WAIT_MS) };
        }
    }

    fn padding(&self) -> Result<u32> {
        let mut padding: u32 = 0;
        // SAFETY: client инициализирован в configure.
        let hr = unsafe { IAudioClient_GetCurrentPadding(self.client, &mut padding) };
        if hr < 0 {
            return Err(Error::from_windows(hr));
        }
        Ok(padding)
    }

    fn lock_carry(&self) -> std::sync::MutexGuard<'_, Option<CarryBuf<S>>> {
        self.carry.lock().unwrap_or_else(|e| e.into_inner())
    }

    unsafe fn enumerate_formats(&self) -> Result<Vec<AudioFormatInfo>> {
        if self.client.is_null() {
            return Err(Error::InvalidConfig);
        }

        let mut formats = Vec::new();

        // Get mix format
        let mut mix_format: *mut WAVEFORMATEX = ptr::null_mut();
        let hr = unsafe { IAudioClient_GetMixFormat(self.client, &mut mix_format) };
        if hr >= 0 && !mix_format.is_null() {
            let f = unsafe { &*mix_format };

            if let Some(channels) = Channels::from_u16(f.nChannels) {
                formats.push(AudioFormatInfo::new(
                    channels,
                    f.nSamplesPerSec,
                    f.wBitsPerSample,
                    f.wFormatTag,
                ));
            }

            unsafe { CoTaskMemFree(mix_format as *mut c_void) };
        }

        // Test common formats
        let test_formats = [
            (1, 44100, 16),
            (1, 44100, 24),
            (1, 48000, 16),
            (1, 48000, 24),
            (2, 44100, 16),
            (2, 44100, 24),
            (2, 48000, 16),
            (2, 48000, 24),
            (2, 44100, 32),
            (2, 48000, 32),
            (2, 96000, 24),
        ];

        for (ch, rate, bits) in test_formats {
            let bytes = (bits / 8) as u32;
            let fmt = WAVEFORMATEX {
                wFormatTag: if bits == 32 { 3 } else { 1 },
                nChannels: ch,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * ch as u32 * bytes,
                nBlockAlign: ch * bytes as u16,
                wBitsPerSample: bits,
                cbSize: 0,
            };

            let mut closest: *mut WAVEFORMATEX = ptr::null_mut();
            let hr = unsafe {
                IAudioClient_IsFormatSupported(
                    self.client,
                    AUDCLNT_SHAREMODE_SHARED,
                    &fmt,
                    &mut closest,
                )
            };

            let Some(channels) = Channels::from_u16(ch) else {
                continue;
            };

            if hr == 0 {
                let info = AudioFormatInfo::new(channels, rate, bits, fmt.wFormatTag);
                if !formats.contains(&info) {
                    formats.push(info);
                }
            } else if hr == 1 && !closest.is_null() {
                let f = unsafe { &*closest };
                if let Some(channels) = Channels::from_u16(f.nChannels) {
                    let info = AudioFormatInfo::new(
                        channels,
                        f.nSamplesPerSec,
                        f.wBitsPerSample,
                        f.wFormatTag,
                    );
                    if !formats.contains(&info) {
                        formats.push(info);
                    }
                }
                unsafe { CoTaskMemFree(closest as *mut c_void) };
            }
        }

        formats.sort_by(|a, b| {
            a.channels
                .cmp(&b.channels)
                .then(a.sample_rate.cmp(&b.sample_rate))
                .then(a.bits_per_sample.cmp(&b.bits_per_sample))
        });
        formats.dedup();

        Ok(formats)
    }
}

impl<S: Sample> Backend<S> for WasapiBackend<S> {
    /// `name`: пусто или `"default"` — устройство по умолчанию, иначе идентификатор
    /// из [`crate::list_devices`].
    fn open(name: &str, direction: StreamDirection) -> Result<Self> {
        let mut backend = Self::new()?;
        backend.direction = direction;

        let enumerator = create_enumerator()?;
        let device = if name.is_empty() || name == "default" {
            default_endpoint(&enumerator, direction)?
        } else {
            endpoint_by_id(&enumerator, name)?
        };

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
        if hr < 0 || client.is_null() {
            error!("Failed to activate audio client: {}", hr);
            return Err(Error::from_windows(hr));
        }
        backend.client = client;
        backend.device = device.into_raw();

        info!("✅ WASAPI device opened for {:?}", direction);
        Ok(backend)
    }

    fn configure(&mut self, config: &AudioConfig) -> Result<()> {
        if self.client.is_null() {
            return Err(Error::InvalidConfig);
        }
        let requested = Self::requested_format(config)?;
        let buffer_duration = (config.latency as u64) * 10;
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

        // SAFETY: client валиден, requested — корректная WAVEFORMATEX.
        unsafe {
            let hr = IAudioClient_Initialize(
                self.client,
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                buffer_duration,
                0,
                &requested,
                ptr::null(),
            );
            if hr < 0 {
                error!("IAudioClient_Initialize failed: {}", hr);
                return Err(Error::from_windows(hr));
            }

            let mut buffer_size: u32 = 0;
            let hr = IAudioClient_GetBufferSize(self.client, &mut buffer_size);
            if hr < 0 {
                error!("IAudioClient_GetBufferSize failed: {}", hr);
                return Err(Error::from_windows(hr));
            }
            self.buffer_size_frames = buffer_size;
            self.channels = requested.nChannels;
            self.sample_rate = requested.nSamplesPerSec;

            if self.event.is_null() {
                self.event = CreateEventW(ptr::null_mut(), 0, 0, ptr::null());
                if self.event.is_null() {
                    return Err(Error::InvalidConfig);
                }
            }
            let hr = IAudioClient_SetEventHandle(self.client, self.event);
            if hr < 0 {
                error!("IAudioClient_SetEventHandle failed: {}", hr);
                return Err(Error::from_windows(hr));
            }

            match self.direction {
                StreamDirection::Playback => {
                    let mut rc: *mut IAudioRenderClient = ptr::null_mut();
                    let hr = IAudioClient_GetService(
                        self.client,
                        &IID_IAudioRenderClient,
                        &mut rc as *mut *mut _ as *mut *mut c_void,
                    );
                    if hr < 0 || rc.is_null() {
                        error!("Failed to get IAudioRenderClient: {}", hr);
                        return Err(Error::from_windows(hr));
                    }
                    self.render_client.store(rc, Ordering::SeqCst);
                }
                StreamDirection::Capture => {
                    let mut cc: *mut IAudioCaptureClient = ptr::null_mut();
                    let hr = IAudioClient_GetService(
                        self.client,
                        &IID_IAudioCaptureClient,
                        &mut cc as *mut *mut _ as *mut *mut c_void,
                    );
                    if hr < 0 || cc.is_null() {
                        error!("Failed to get IAudioCaptureClient: {}", hr);
                        return Err(Error::from_windows(hr));
                    }
                    self.capture_client.store(cc, Ordering::SeqCst);
                    *self.lock_carry() = Some(CarryBuf::new(
                        buffer_size as usize,
                        requested.nChannels as usize,
                    ));
                }
            }

            let hr = IAudioClient_Start(self.client);
            if hr < 0 {
                error!("IAudioClient_Start failed: {}", hr);
                return Err(Error::from_windows(hr));
            }
        }

        debug!(
            "Configured (event-driven, autoconvert): {}Hz, {}ch, buffer={} frames, latency={}us",
            self.sample_rate, self.channels, self.buffer_size_frames, config.latency
        );
        Ok(())
    }

    fn supported_formats(&self) -> Result<Vec<AudioFormatInfo>> {
        unsafe { self.enumerate_formats() }
    }

    fn configure_with_format(&mut self, format: &AudioFormatInfo, latency_us: u32) -> Result<()> {
        let config = AudioConfig::new(format.sample_rate, format.channels, latency_us);
        self.configure(&config)
    }

    #[inline(never)]
    fn write_frames(&mut self, buffer: &[S], channels: Channels) -> Result<usize> {
        let render_client = self.render_client.load(Ordering::SeqCst);
        if render_client.is_null() {
            return Err(Error::InvalidConfig);
        }
        let ch = channels.as_usize();
        let frames_needed = buffer.len() / ch;
        if frames_needed == 0 {
            return Ok(0);
        }

        let mut available = self.buffer_size_frames.saturating_sub(self.padding()?);
        if available == 0 {
            // Буфер полон: ждём, пока движок заберёт период (блокировка как у snd_pcm_writei).
            self.wait_event();
            available = self.buffer_size_frames.saturating_sub(self.padding()?);
            if available == 0 {
                return Ok(0);
            }
        }
        let frames_to_write = (frames_needed as u32).min(available);

        // SAFETY: render_client инициализирован; копируем ровно frames_to_write кадров формата S.
        unsafe {
            let mut data: *mut u8 = ptr::null_mut();
            let hr = IAudioRenderClient_GetBuffer(render_client, frames_to_write, &mut data);
            if hr < 0 || data.is_null() {
                return Err(Error::from_windows(hr));
            }
            let bytes = frames_to_write as usize * ch * std::mem::size_of::<S>();
            ptr::copy_nonoverlapping(buffer.as_ptr() as *const u8, data, bytes);
            let hr = IAudioRenderClient_ReleaseBuffer(render_client, frames_to_write, 0);
            if hr < 0 {
                return Err(Error::from_windows(hr));
            }
        }
        Ok(frames_to_write as usize)
    }

    #[inline(never)]
    fn read_frames(&self, buffer: &mut [S], channels: Channels) -> Result<usize> {
        let capture_client = self.capture_client.load(Ordering::SeqCst);
        if capture_client.is_null() {
            return Err(Error::InvalidConfig);
        }
        let ch = channels.as_usize();
        let max_frames = buffer.len() / ch;
        if max_frames == 0 {
            return Ok(0);
        }

        // Сначала отдаём остаток предыдущего пакета (раньше он терялся).
        if let Some(carry) = self.lock_carry().as_mut()
            && !carry.is_empty()
        {
            return Ok(carry.take(buffer));
        }

        for attempt in 0..2 {
            // SAFETY: capture_client инициализирован в configure.
            unsafe {
                let mut data: *mut u8 = ptr::null_mut();
                let mut frames_available: u32 = 0;
                let mut flags: u32 = 0;
                let hr = IAudioCaptureClient_GetBuffer(
                    capture_client,
                    &mut data,
                    &mut frames_available,
                    &mut flags,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if hr < 0 {
                    return Err(Error::from_windows(hr));
                }
                if hr == AUDCLNT_S_BUFFER_EMPTY || frames_available == 0 || data.is_null() {
                    // Пакета нет: один раз ждём событие устройства, затем сдаёмся.
                    if attempt == 0 {
                        self.wait_event();
                        continue;
                    }
                    return Ok(0);
                }

                let frames = frames_available as usize;
                let n = frames.min(max_frames);
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT != 0;
                if silent {
                    buffer[..n * ch].fill(S::ZERO);
                } else {
                    ptr::copy_nonoverlapping(
                        data,
                        buffer.as_mut_ptr() as *mut u8,
                        n * ch * std::mem::size_of::<S>(),
                    );
                }
                if frames > n
                    && let Some(carry) = self.lock_carry().as_mut()
                {
                    if silent {
                        carry.stash_silence(frames - n);
                    } else {
                        carry.stash_raw(data.add(n * ch * std::mem::size_of::<S>()), frames - n);
                    }
                }

                let hr = IAudioCaptureClient_ReleaseBuffer(capture_client, frames_available);
                if hr < 0 {
                    return Err(Error::from_windows(hr));
                }
                return Ok(n);
            }
        }
        Ok(0)
    }

    fn reset(&mut self) -> Result<()> {
        if !self.client.is_null() {
            // SAFETY: client валиден.
            let hr = unsafe { IAudioClient_Reset(self.client) };
            if hr < 0 {
                return Err(Error::from_windows(hr));
            }
        }
        if let Some(carry) = self.lock_carry().as_mut() {
            carry.stash_silence(0);
        }
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        if !self.client.is_null() {
            // SAFETY: client валиден.
            let hr = unsafe { IAudioClient_Stop(self.client) };
            if hr < 0 {
                return Err(Error::from_windows(hr));
            }
        }
        Ok(())
    }
}

impl<S: Sample> Drop for WasapiBackend<S> {
    fn drop(&mut self) {
        // SAFETY: каждый указатель либо null, либо принадлежит нам; освобождаем по одному разу.
        unsafe {
            if !self.client.is_null() {
                IAudioClient_Stop(self.client);
            }
            let rc = self.render_client.swap(ptr::null_mut(), Ordering::SeqCst);
            if !rc.is_null() {
                com_release(rc as *mut c_void);
            }
            let cc = self.capture_client.swap(ptr::null_mut(), Ordering::SeqCst);
            if !cc.is_null() {
                com_release(cc as *mut c_void);
            }
            if !self.client.is_null() {
                com_release(self.client as *mut c_void);
                self.client = ptr::null_mut();
            }
            if !self.device.is_null() {
                com_release(self.device as *mut c_void);
                self.device = ptr::null_mut();
            }
            if !self.event.is_null() {
                CloseHandle(self.event);
                self.event = ptr::null_mut();
            }
        }
    }
}

unsafe impl<S: Sample> Send for WasapiBackend<S> {}
unsafe impl<S: Sample> Sync for WasapiBackend<S> {}
