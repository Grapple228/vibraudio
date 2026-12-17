#[cfg(not(target_arch = "wasm32"))]
use crate::io_loops;
use crate::platform::DefaultBackend;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use vibraudio_core::AudioConfig;
use vibraudio_core::StreamDirection;
use vibraudio_core::sample::Sample;
use vibraudio_core::{Error, Result, StreamInfo};
use vibraudio_ringbuffer::{BufferReader, BufferWriter};
use vibraudio_ringbuffer::{Consumer, Producer};
use vibraudio_rt::{StreamStats, StreamStatsSnapshot};
use vibraudio_thread::Priority;

#[cfg(target_arch = "wasm32")]
use std::sync::atomic::AtomicUsize;

#[cfg(target_arch = "wasm32")]
static MIC_ERRORS: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "wasm32")]
static PLAY_ERRORS: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "wasm32")]
static MIC_OVERFLOWS: AtomicUsize = AtomicUsize::new(0);

/// Number of `read_frames_async` failures since start. Exposed to JS.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn mic_errors() -> usize {
    MIC_ERRORS.load(Ordering::Relaxed)
}

/// Number of `write_frames_async` failures since start. Exposed to JS.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn play_errors() -> usize {
    PLAY_ERRORS.load(Ordering::Relaxed)
}

/// Number of times the mic ring buffer was full (MicSource not draining).
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn mic_overflows() -> usize {
    MIC_OVERFLOWS.load(Ordering::Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
use vibraudio_thread::thread::{self, JoinHandle};

#[cfg(target_arch = "wasm32")]
type TaskHandle = tokio_with_wasm::task::JoinHandle<()>;

/// Настройки аудио-потока (приоритет, MMCSS на Windows).
#[derive(Clone, Copy, Debug)]
pub struct ThreadConfig {
    pub priority: Priority,
    #[cfg(target_os = "windows")]
    pub mmcss: vibraudio_thread::MmcssValue,
}

impl Default for ThreadConfig {
    fn default() -> Self {
        Self {
            priority: Priority::Critical,
            #[cfg(target_os = "windows")]
            mmcss: vibraudio_thread::MmcssValue::Audio,
        }
    }
}

pub const RING_SIZE: usize = crate::platform::FRAMES * 2;

pub struct Speakers<S: Sample> {
    config: AudioConfig,
    stats: Arc<StreamStats>,
    #[cfg(not(target_arch = "wasm32"))]
    handle: Option<JoinHandle<()>>,
    #[cfg(target_arch = "wasm32")]
    handle: Option<TaskHandle>,
    /// Callback-поток WebAudio (новый API `start`).
    #[cfg(target_arch = "wasm32")]
    web: Option<vibraudio_web::WebStream>,
    running: Arc<AtomicBool>,
    phantom: PhantomData<S>,
}

impl<S: Sample> Speakers<S> {
    pub fn new(config: AudioConfig) -> Result<Self> {
        Ok(Self {
            handle: None,
            #[cfg(target_arch = "wasm32")]
            web: None,
            config,
            stats: Arc::default(),
            running: Arc::new(AtomicBool::new(false)),
            phantom: PhantomData,
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn run<const SIZE: usize>(
        &mut self,
        reader: BufferReader<SIZE, S>,
        priority: Priority,
        #[cfg(target_os = "windows")] mcss_value: vibraudio_thread::MmcssValue,
    ) -> Result<()> {
        use vibraudio_core::Backend;

        if self.running.load(Ordering::SeqCst) {
            return Err(Error::AlreadyRunning);
        }

        let mut backend = DefaultBackend::<S>::open("default", StreamDirection::Playback)?;
        backend.configure(&self.config)?;

        let channels = self.config.channels;
        // Флаг выставляется ДО spawn: иначе поток может увидеть false и сразу выйти.
        self.running.store(true, Ordering::SeqCst);
        let running = self.running.clone();

        let handle = thread::spawn(move || {
            // Windows: возвращается guard MMCSS, привязка обязательна (иначе дропнется сразу).
            #[allow(clippy::let_unit_value)]
            let _handle = vibraudio_thread::configure_audio_thread(
                priority,
                #[cfg(target_os = "windows")]
                mcss_value,
            );

            let mut buffer = [S::ZERO; crate::platform::FRAMES * 2];
            let max_samples = crate::platform::FRAMES * channels as usize;

            while running.load(Ordering::SeqCst) {
                let read = reader.read(&mut buffer[..max_samples]);

                if read > 0 {
                    if let Err(e) = backend.write_frames(&buffer[..read], channels) {
                        tracing::error!("❌ Playback error: {e}");
                    }
                } else {
                    // Кольцо пусто: не крутимся вхолостую (раньше жгло 100% ядра на Linux).
                    thread::sleep(std::time::Duration::from_micros(500));
                }

                #[cfg(target_os = "windows")]
                thread::sleep(std::time::Duration::from_micros(10));
            }
        });

        self.handle = Some(handle);
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Запуск воспроизведения на дефолтном устройстве (кольцо в кадрах).
    /// `async` на всех платформах: на web нужны AudioContext/worklet, на native
    /// внутри нет ожиданий. Вызов одинаков везде: `speakers.start(rx, cfg).await?`.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn start(&mut self, rx: Consumer<S>, cfg: ThreadConfig) -> Result<StreamInfo> {
        self.start_on("default", rx, cfg).await
    }

    /// Как [`Speakers::start`], но на конкретном устройстве (`"default"` или `DeviceInfo::id`).
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn start_on(
        &mut self,
        device: &str,
        rx: Consumer<S>,
        cfg: ThreadConfig,
    ) -> Result<StreamInfo> {
        use vibraudio_core::Backend;

        let mut backend = DefaultBackend::<S>::open(device, StreamDirection::Playback)?;
        backend.configure(&self.config)?;
        let info = self.start_with(backend, rx, cfg)?;
        Ok(self.with_device(info, device).await)
    }

    /// Дополнить `StreamInfo` описанием устройства (best-effort: ошибка опроса не фатальна).
    #[cfg(not(target_arch = "wasm32"))]
    async fn with_device(&self, info: StreamInfo, device: &str) -> StreamInfo {
        let dev = crate::discovery::find_device(StreamDirection::Playback, device).await;
        StreamInfo::new(info.sample_rate, info.channels, dev)
    }

    /// Запуск воспроизведения на уже настроенном бэкенде (тесты, симуляторы).
    /// `rx.stride()` обязан совпадать с числом каналов конфигурации.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_with<B: vibraudio_core::Backend<S>>(
        &mut self,
        backend: B,
        rx: Consumer<S>,
        cfg: ThreadConfig,
    ) -> Result<StreamInfo> {
        let channels = self.config.channels;
        if rx.stride() != channels.as_usize() {
            return Err(Error::InvalidConfig);
        }
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(Error::AlreadyRunning);
        }

        let running = self.running.clone();
        let stats = self.stats.clone();
        let spawned = thread::Builder::new()
            .name("vibraudio-playback".into())
            .spawn(move || {
                // Windows: возвращается guard MMCSS, привязка обязательна (иначе дропнется сразу).
                #[allow(clippy::let_unit_value)]
                let _guard = vibraudio_thread::configure_audio_thread(
                    cfg.priority,
                    #[cfg(target_os = "windows")]
                    cfg.mmcss,
                );
                let mut backend = backend;
                io_loops::playback_loop(
                    &mut backend,
                    rx,
                    channels,
                    crate::platform::FRAMES,
                    &running,
                    &stats,
                );
            });

        match spawned {
            Ok(handle) => {
                self.handle = Some(handle);
                Ok(StreamInfo::new(
                    self.config.sample_rate,
                    self.config.channels,
                    None,
                ))
            }
            Err(e) => {
                self.running.store(false, Ordering::SeqCst);
                Err(Error::Io(e))
            }
        }
    }

    /// Счётчики потока (underrun, ошибки устройства, обработанные кадры).
    pub fn stats(&self) -> StreamStatsSnapshot {
        self.stats.snapshot()
    }

    /// 1:1 with `run`, async methods only.
    #[cfg(target_arch = "wasm32")]
    pub async fn run_async<const SIZE: usize>(
        &mut self,
        reader: BufferReader<SIZE, S>,
        _priority: Priority,
        #[cfg(target_os = "windows")] _mcss_value: vibraudio_thread::MmcssValue,
    ) -> Result<()> {
        use vibraudio_core::BackendAsync;

        if self.running.load(Ordering::SeqCst) {
            return Err(Error::AlreadyRunning);
        }

        let mut backend =
            DefaultBackend::<S>::open_async("default", StreamDirection::Playback).await?;
        backend.configure_async(&self.config).await?;

        let channels = self.config.channels;
        let running = self.running.clone();

        let handle = tokio_with_wasm::spawn(async move {
            let mut buffer = [S::ZERO; crate::platform::FRAMES * 2];
            let max_samples = crate::platform::FRAMES * channels.as_usize();

            while running.load(Ordering::SeqCst) {
                let read = reader.read(&mut buffer[..max_samples]);

                if read > 0 {
                    // write_frames_async blocks internally (hybrid wait)
                    // until PLAYBACK_BUF accepts all frames — like
                    // snd_pcm_writei on native. No outer yield needed.
                    if backend
                        .write_frames_async(&buffer[..read], channels)
                        .await
                        .is_err()
                    {
                        // Counter instead of tracing: no allocation, so
                        // no memory.grow, so the worklet view in worklet.js
                        // never gets detached by a log line.
                        PLAY_ERRORS.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    // ring(speakers) is empty — SpeakersSink hasn't written
                    // yet. Sleep instead of yield so we don't busy-yield
                    // ~200 times over the 20 ms tick.
                    tokio_with_wasm::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            }
        });

        self.handle = Some(handle);
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        #[cfg(target_arch = "wasm32")]
        {
            self.web = None; // Drop отключает узел воркле́та и освобождает слот
        }
        if let Some(handle) = self.handle.take() {
            #[cfg(not(target_arch = "wasm32"))]
            let _ = handle.join();
            #[cfg(target_arch = "wasm32")]
            handle.abort();
        }
    }
}

pub struct Mic<S: Sample> {
    config: AudioConfig,
    stats: Arc<StreamStats>,
    #[cfg(not(target_arch = "wasm32"))]
    handle: Option<JoinHandle<()>>,
    #[cfg(target_arch = "wasm32")]
    handle: Option<TaskHandle>,
    /// Callback-поток WebAudio (новый API `start`).
    #[cfg(target_arch = "wasm32")]
    web: Option<vibraudio_web::WebStream>,
    running: Arc<AtomicBool>,
    phantom: PhantomData<S>,
}

impl<S: Sample> Mic<S> {
    pub fn new(config: AudioConfig) -> Result<Self> {
        Ok(Self {
            #[cfg(not(target_arch = "wasm32"))]
            handle: None,
            #[cfg(target_arch = "wasm32")]
            handle: None,
            #[cfg(target_arch = "wasm32")]
            web: None,
            config,
            stats: Arc::default(),
            running: Arc::new(AtomicBool::new(false)),
            phantom: PhantomData,
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn run<const SIZE: usize>(
        &mut self,
        writer: BufferWriter<SIZE, S>,
        priority: Priority,
        #[cfg(target_os = "windows")] mcss_value: vibraudio_thread::MmcssValue,
    ) -> Result<()> {
        use vibraudio_core::Backend;

        if self.running.load(Ordering::SeqCst) {
            return Err(Error::AlreadyRunning);
        }

        let mut backend = DefaultBackend::<S>::open("default", StreamDirection::Capture)?;
        backend.configure(&self.config)?;

        let channels = self.config.channels;
        // Флаг выставляется ДО spawn: иначе поток может увидеть false и сразу выйти.
        self.running.store(true, Ordering::SeqCst);
        let running = self.running.clone();

        let handle = thread::spawn(move || {
            // Windows: возвращается guard MMCSS, привязка обязательна (иначе дропнется сразу).
            #[allow(clippy::let_unit_value)]
            let _handle = vibraudio_thread::configure_audio_thread(
                priority,
                #[cfg(target_os = "windows")]
                mcss_value,
            );

            let mut buffer = [S::ZERO; crate::platform::FRAMES * 2];

            while running.load(Ordering::SeqCst) {
                match backend.read_frames(&mut buffer, channels) {
                    Ok(frames_read) => {
                        if frames_read > 0 {
                            let samples = frames_read * channels as usize;
                            let written = writer.write(&buffer[..samples]);
                            if written < samples {
                                use std::time::Duration;

                                thread::sleep(Duration::from_micros(10));
                            }
                        }
                    }
                    Err(e) => {
                        tracing::error!("❌ Capture error: {e}");
                    }
                }

                #[cfg(target_os = "windows")]
                thread::sleep(std::time::Duration::from_micros(10));
            }
        });

        self.handle = Some(handle);
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Запуск захвата с дефолтного устройства (async на всех платформах, см. `Speakers::start`) (кольцо в кадрах).
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn start(&mut self, tx: Producer<S>, cfg: ThreadConfig) -> Result<StreamInfo> {
        self.start_on("default", tx, cfg).await
    }

    /// Как [`Mic::start`], но на конкретном устройстве (`"default"` или `DeviceInfo::id`).
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn start_on(
        &mut self,
        device: &str,
        tx: Producer<S>,
        cfg: ThreadConfig,
    ) -> Result<StreamInfo> {
        use vibraudio_core::Backend;

        let mut backend = DefaultBackend::<S>::open(device, StreamDirection::Capture)?;
        backend.configure(&self.config)?;
        let info = self.start_with(backend, tx, cfg)?;
        let dev = crate::discovery::find_device(StreamDirection::Capture, device).await;
        Ok(StreamInfo::new(info.sample_rate, info.channels, dev))
    }

    /// Запуск захвата на уже настроенном бэкенде (тесты, симуляторы).
    /// `tx.stride()` обязан совпадать с числом каналов конфигурации.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_with<B: vibraudio_core::Backend<S>>(
        &mut self,
        backend: B,
        tx: Producer<S>,
        cfg: ThreadConfig,
    ) -> Result<StreamInfo> {
        let channels = self.config.channels;
        if tx.stride() != channels.as_usize() {
            return Err(Error::InvalidConfig);
        }
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(Error::AlreadyRunning);
        }

        let running = self.running.clone();
        let stats = self.stats.clone();
        let spawned = thread::Builder::new()
            .name("vibraudio-capture".into())
            .spawn(move || {
                // Windows: возвращается guard MMCSS, привязка обязательна (иначе дропнется сразу).
                #[allow(clippy::let_unit_value)]
                let _guard = vibraudio_thread::configure_audio_thread(
                    cfg.priority,
                    #[cfg(target_os = "windows")]
                    cfg.mmcss,
                );
                let mut backend = backend;
                io_loops::capture_loop(
                    &mut backend,
                    tx,
                    channels,
                    crate::platform::FRAMES,
                    &running,
                    &stats,
                );
            });

        match spawned {
            Ok(handle) => {
                self.handle = Some(handle);
                Ok(StreamInfo::new(
                    self.config.sample_rate,
                    self.config.channels,
                    None,
                ))
            }
            Err(e) => {
                self.running.store(false, Ordering::SeqCst);
                Err(Error::Io(e))
            }
        }
    }

    /// Счётчики потока (overrun, ошибки устройства, обработанные кадры).
    pub fn stats(&self) -> StreamStatsSnapshot {
        self.stats.snapshot()
    }

    /// 1:1 with `run`, async methods only.
    #[cfg(target_arch = "wasm32")]
    pub async fn run_async<const SIZE: usize>(
        &mut self,
        writer: BufferWriter<SIZE, S>,
        _priority: Priority,
        #[cfg(target_os = "windows")] _mcss_value: vibraudio_thread::MmcssValue,
    ) -> Result<()> {
        use vibraudio_core::BackendAsync;

        if self.running.load(Ordering::SeqCst) {
            return Err(Error::AlreadyRunning);
        }

        let mut backend =
            DefaultBackend::<S>::open_async("default", StreamDirection::Capture).await?;
        backend.configure_async(&self.config).await?;

        let channels = self.config.channels;
        let running = self.running.clone();

        let handle = tokio_with_wasm::spawn(async move {
            let mut buffer = [S::ZERO; crate::platform::FRAMES * 2];

            while running.load(Ordering::SeqCst) {
                // read_frames_async blocks internally (hybrid wait) until
                // CAPTURE_BUF has exactly buffer.len()/ch frames — like
                // snd_pcm_readi on native.
                match backend.read_frames_async(&mut buffer, channels).await {
                    Ok(frames_read) => {
                        if frames_read > 0 {
                            let samples = frames_read * channels as usize;
                            let written = writer.write(&buffer[..samples]);
                            if written < samples {
                                // ring(mic) is full — MicSource not draining.
                                // Count instead of tracing; yield once so
                                // other tasks get a tick, then continue.
                                MIC_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
                                vibraudio_web::yield_fast().await;
                            }
                        }
                        // No trailing yield_fast here: the next loop
                        // iteration calls read_frames_async which yields
                        // internally if CAPTURE_BUF is empty.
                    }
                    Err(_e) => {
                        // Counter instead of tracing: no allocation.
                        MIC_ERRORS.fetch_add(1, Ordering::Relaxed);
                        // Small sleep so a persistent error doesn't spin.
                        tokio_with_wasm::time::sleep(std::time::Duration::from_millis(1)).await;
                    }
                }
            }
        });

        self.handle = Some(handle);
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        #[cfg(target_arch = "wasm32")]
        {
            self.web = None; // Drop отключает узел воркле́та и освобождает слот
        }
        if let Some(handle) = self.handle.take() {
            #[cfg(not(target_arch = "wasm32"))]
            let _ = handle.join();
            #[cfg(target_arch = "wasm32")]
            handle.abort();
        }
    }
}

/// Web: тот же API, что и на native (`start(rx, cfg).await`). Воркле́т напрямую
/// тянет данные из `rx` без промежуточных колец и задач главного потока.
/// Одновременно поддерживается один поток воспроизведения и один захвата.
#[cfg(target_arch = "wasm32")]
impl Speakers<f32> {
    pub async fn start(&mut self, rx: Consumer<f32>, cfg: ThreadConfig) -> Result<StreamInfo> {
        self.start_on("default", rx, cfg).await
    }

    /// Web поддерживает только устройство по умолчанию.
    pub async fn start_on(
        &mut self,
        device: &str,
        rx: Consumer<f32>,
        _cfg: ThreadConfig,
    ) -> Result<StreamInfo> {
        if device != "default" && !device.is_empty() {
            return Err(Error::DeviceNotFound);
        }
        if rx.stride() != self.config.channels.as_usize() {
            return Err(Error::InvalidConfig);
        }
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(Error::AlreadyRunning);
        }
        let bridge =
            vibraudio_rt::PlaybackBridge::new(rx, self.stats.clone()).inspect_err(|_| {
                self.running.store(false, Ordering::SeqCst);
            })?;
        match vibraudio_web::WebStream::start_playback(bridge).await {
            Ok(stream) => {
                self.web = Some(stream);
                let dev = crate::discovery::find_device(StreamDirection::Playback, "default").await;
                Ok(StreamInfo::new(
                    self.config.sample_rate,
                    self.config.channels,
                    dev,
                ))
            }
            Err(e) => {
                self.running.store(false, Ordering::SeqCst);
                Err(e)
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Mic<f32> {
    pub async fn start(&mut self, tx: Producer<f32>, cfg: ThreadConfig) -> Result<StreamInfo> {
        self.start_on("default", tx, cfg).await
    }

    /// Web поддерживает только устройство по умолчанию.
    pub async fn start_on(
        &mut self,
        device: &str,
        tx: Producer<f32>,
        _cfg: ThreadConfig,
    ) -> Result<StreamInfo> {
        if device != "default" && !device.is_empty() {
            return Err(Error::DeviceNotFound);
        }
        if tx.stride() != self.config.channels.as_usize() {
            return Err(Error::InvalidConfig);
        }
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(Error::AlreadyRunning);
        }
        let bridge =
            vibraudio_rt::CaptureBridge::new(tx, self.stats.clone()).inspect_err(|_| {
                self.running.store(false, Ordering::SeqCst);
            })?;
        match vibraudio_web::WebStream::start_capture(bridge).await {
            Ok(stream) => {
                self.web = Some(stream);
                let dev = crate::discovery::find_device(StreamDirection::Capture, "default").await;
                Ok(StreamInfo::new(
                    self.config.sample_rate,
                    self.config.channels,
                    dev,
                ))
            }
            Err(e) => {
                self.running.store(false, Ordering::SeqCst);
                Err(e)
            }
        }
    }
}

impl<S: Sample> Drop for Speakers<S> {
    fn drop(&mut self) {
        self.stop();
    }
}

impl<S: Sample> Drop for Mic<S> {
    fn drop(&mut self) {
        self.stop();
    }
}
