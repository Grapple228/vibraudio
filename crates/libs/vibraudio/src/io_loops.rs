//! Петли ввода/вывода поверх произвольного `Backend` и кадрового кольца.
//!
//! Вынесены из `Mic`/`Speakers`, чтобы их можно было тестировать на фейковом
//! бэкенде без звуковой карты. Горячий путь: без аллокаций, без логов, ошибки и
//! потери считаются в [`StreamStats`].

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use vibraudio_core::{Backend, Channels, sample::Sample};
use vibraudio_ringbuffer::{Consumer, Producer};
pub use vibraudio_rt::StreamStats;
use vibraudio_rt::{PlaybackFill, push_capture};

/// Максимальное число каналов в блоке (mono/stereo).
const MAX_CH: usize = 2;
/// Пауза, если бэкенд не принял/не отдал данные (неблокирующие бэкенды).
const IDLE_SLEEP: Duration = Duration::from_micros(500);
const ERROR_SLEEP: Duration = Duration::from_millis(1);

/// Вывод: кольцо -> устройство. На нехватку данных пишет тишину (устройство не
/// голодает, поток не крутится вхолостую), частичные записи дописывает.
pub(crate) fn playback_loop<S: Sample, B: Backend<S>>(
    backend: &mut B,
    mut rx: Consumer<S>,
    channels: Channels,
    block_frames: usize,
    running: &AtomicBool,
    stats: &StreamStats,
) {
    let ch = channels.as_usize();
    let frames = block_frames.max(1);
    let mut buf = vec![S::ZERO; frames * MAX_CH]; // единственная аллокация, до цикла
    let block = frames * ch;
    let mut fill = PlaybackFill::new();

    while running.load(Ordering::Acquire) {
        // Единая для всех платформ политика: при нехватке данных плавное
        // затухание и тишина, при возврате — плавное нарастание.
        fill.fill(&mut rx, &mut buf[..block], ch, stats);

        let mut off = 0usize;
        while off < frames && running.load(Ordering::Acquire) {
            match backend.write_frames(&buf[off * ch..block], channels) {
                Ok(0) => std::thread::sleep(IDLE_SLEEP),
                Ok(n) => {
                    off += n;
                    stats
                        .frames_processed
                        .fetch_add(n as u64, Ordering::Relaxed);
                }
                Err(_) => {
                    stats.device_errors.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(ERROR_SLEEP);
                    break;
                }
            }
        }
    }
}

/// Ввод: устройство -> кольцо. При переполнении кадры отбрасываются и
/// считаются (задержка не копится, поток не спит и не блокируется).
pub(crate) fn capture_loop<S: Sample, B: Backend<S>>(
    backend: &mut B,
    mut tx: Producer<S>,
    channels: Channels,
    block_frames: usize,
    running: &AtomicBool,
    stats: &StreamStats,
) {
    let ch = channels.as_usize();
    let frames = block_frames.max(1);
    let mut buf = vec![S::ZERO; frames * MAX_CH];

    while running.load(Ordering::Acquire) {
        match backend.read_frames(&mut buf[..frames * ch], channels) {
            Ok(0) => std::thread::sleep(IDLE_SLEEP),
            Ok(n) => push_capture(&mut tx, &buf[..n * ch], stats),
            Err(_) => {
                stats.device_errors.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(ERROR_SLEEP);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks)] // as_chunks ещё нестабилен на MSRV проекта
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};
    use vibraudio_core::{AudioConfig, Error, Result, StreamDirection};
    use vibraudio_ringbuffer::frame_ring_with;

    /// Фейковое устройство. `accept` — сколько кадров принимает за один вызов
    /// write (имитация неблокирующего WASAPI); `device_capacity` — «буфер
    /// устройства», который никто не освобождает.
    struct Mock {
        written: Arc<Mutex<Vec<f32>>>,
        calls: Arc<AtomicU64>,
        dropped: Arc<AtomicBool>,
        accept: usize,
        device_capacity_frames: usize,
        read_next: AtomicU64,
        fail_every: u64,
    }

    impl Mock {
        fn new(accept: usize, cap: usize) -> Self {
            Self {
                written: Arc::default(),
                calls: Arc::default(),
                dropped: Arc::default(),
                accept,
                device_capacity_frames: cap,
                read_next: AtomicU64::new(0),
                fail_every: 0,
            }
        }
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    impl Backend<f32> for Mock {
        fn open(_: &str, _: StreamDirection) -> Result<Self> {
            Err(Error::DeviceNotFound)
        }
        fn configure(&mut self, _: &AudioConfig) -> Result<()> {
            Ok(())
        }
        fn write_frames(&mut self, buffer: &[f32], channels: Channels) -> Result<usize> {
            let c = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.fail_every != 0 && c.is_multiple_of(self.fail_every) {
                return Err(Error::InvalidParameter);
            }
            let ch = channels.as_usize();
            let mut w = self.written.lock().unwrap();
            let room = self.device_capacity_frames.saturating_sub(w.len() / ch);
            let n = (buffer.len() / ch).min(self.accept).min(room);
            w.extend_from_slice(&buffer[..n * ch]);
            Ok(n)
        }
        fn read_frames(&self, buffer: &mut [f32], channels: Channels) -> Result<usize> {
            let ch = channels.as_usize();
            let n = buffer.len() / ch;
            for f in 0..n {
                let v = self.read_next.fetch_add(1, Ordering::SeqCst) as f32;
                for c in 0..ch {
                    buffer[f * ch + c] = v;
                }
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            // имитируем блокирующий read: не крутимся быстрее ~устройства
            std::thread::sleep(Duration::from_micros(200));
            Ok(n)
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..2000 {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    #[test]
    fn playback_delivers_every_frame_in_order_despite_partial_writes() {
        let (mut tx, rx) = frame_ring_with::<f32>(2048, 2, 0.0).unwrap();
        let ramp: Vec<f32> = (0..1000).flat_map(|i| [i as f32, i as f32]).collect();
        assert_eq!(tx.push(&ramp), 1000);

        // принимает по 7 кадров за вызов -> много частичных записей
        let mut mock = Mock::new(7, 1_000_000);
        let written = Arc::clone(&mock.written);
        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(StreamStats::default());
        let (r2, s2) = (Arc::clone(&running), Arc::clone(&stats));
        let t = std::thread::spawn(move || {
            playback_loop(&mut mock, rx, Channels::Stereo, 64, &r2, &s2);
        });

        assert!(wait_until(|| written.lock().unwrap().len() >= 2000));
        running.store(false, Ordering::SeqCst);
        t.join().unwrap();

        let w = written.lock().unwrap();
        let fade = vibraudio_rt::FADE_FRAMES;
        // Первые кадры нарастают (declick), дальше ровно наша рампа без потерь
        // (регресс: старый цикл терял остаток при частичной записи).
        for i in 0..fade {
            assert!(w[i * 2].abs() <= i as f32 + 1e-3, "fade-in кадр {i}");
        }
        assert_eq!(&w[fade * 2..2000], &ramp[fade * 2..]);
        // После последних данных — плавное затухание, затем чистая тишина.
        let tail = &w[2000..];
        assert!(tail.iter().all(|v| v.is_finite()));
        assert!(tail.chunks_exact(2).all(|f| f[0] == f[1]));
        assert!(
            tail.chunks_exact(2)
                .map(|f| f[0])
                .collect::<Vec<_>>()
                .windows(2)
                .all(|p| p[1] <= p[0])
        );
        assert_eq!(*tail.last().unwrap(), 0.0);
    }

    #[test]
    fn playback_underrun_writes_silence_counts_and_does_not_spin() {
        let (_tx, rx) = frame_ring_with::<f32>(256, 2, 0.0).unwrap();
        // устройство вмещает 256 кадров и больше не принимает -> цикл обязан спать
        let mut mock = Mock::new(64, 256);
        let calls = Arc::clone(&mock.calls);
        let written = Arc::clone(&mock.written);
        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(StreamStats::default());
        let (r2, s2) = (Arc::clone(&running), Arc::clone(&stats));
        let t = std::thread::spawn(move || {
            playback_loop(&mut mock, rx, Channels::Stereo, 64, &r2, &s2);
        });

        std::thread::sleep(Duration::from_millis(100));
        running.store(false, Ordering::SeqCst);
        t.join().unwrap();

        assert!(written.lock().unwrap().iter().all(|v| *v == 0.0));
        assert!(stats.snapshot().underrun_blocks >= 1);
        // за 100 мс при сне 500 мкс максимум ~200 вызовов; busy-loop дал бы миллионы
        assert!(
            calls.load(Ordering::SeqCst) < 2000,
            "calls={}",
            calls.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn playback_survives_device_errors() {
        let (mut tx, rx) = frame_ring_with::<f32>(256, 2, 0.0).unwrap();
        tx.push(&vec![0.5; 128]);
        let mut mock = Mock::new(1000, 1_000_000);
        mock.fail_every = 2;
        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(StreamStats::default());
        let (r2, s2) = (Arc::clone(&running), Arc::clone(&stats));
        let t = std::thread::spawn(move || {
            playback_loop(&mut mock, rx, Channels::Stereo, 64, &r2, &s2);
        });
        assert!(wait_until(|| stats.snapshot().device_errors >= 3));
        running.store(false, Ordering::SeqCst);
        t.join().unwrap();
    }

    #[test]
    fn capture_pushes_ordered_frames_and_counts_overrun() {
        let (tx, mut rx) = frame_ring_with::<f32>(64, 2, 0.0).unwrap();
        let mut mock = Mock::new(0, 0);
        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(StreamStats::default());
        let (r2, s2) = (Arc::clone(&running), Arc::clone(&stats));
        let t = std::thread::spawn(move || {
            capture_loop(&mut mock, tx, Channels::Stereo, 32, &r2, &s2);
        });

        // никто не читает -> кольцо (64 кадра) переполняется
        assert!(wait_until(|| stats.snapshot().overrun_frames > 0));
        running.store(false, Ordering::SeqCst);
        t.join().unwrap();

        // то, что попало в кольцо — непрерывный порядок и L==R (кадры не режутся)
        let mut buf = [0.0f32; 128];
        let n = rx.pop(&mut buf);
        assert_eq!(n, 64);
        for (i, f) in buf.chunks_exact(2).enumerate() {
            assert_eq!(f[0], f[1]);
            assert_eq!(f[0], i as f32);
        }
    }

    #[test]
    fn capture_keeps_up_when_consumer_drains() {
        let (tx, mut rx) = frame_ring_with::<f32>(1024, 1, 0.0).unwrap();
        let mut mock = Mock::new(0, 0);
        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(StreamStats::default());
        let (r2, s2) = (Arc::clone(&running), Arc::clone(&stats));
        let t = std::thread::spawn(move || {
            capture_loop(&mut mock, tx, Channels::Mono, 32, &r2, &s2);
        });
        let mut expect = 0.0f32;
        let mut buf = [0.0f32; 64];
        let mut total = 0;
        while total < 5000 {
            let n = rx.pop(&mut buf);
            for v in &buf[..n] {
                assert_eq!(*v, expect);
                expect += 1.0;
            }
            total += n;
            std::thread::yield_now();
        }
        running.store(false, Ordering::SeqCst);
        t.join().unwrap();
        assert_eq!(stats.snapshot().overrun_frames, 0);
    }

    #[test]
    fn loops_stop_promptly_and_drop_backend() {
        let (_tx, rx) = frame_ring_with::<f32>(64, 2, 0.0).unwrap();
        let mock = Mock::new(0, 0); // ничего не принимает: цикл в IDLE_SLEEP
        let dropped = Arc::clone(&mock.dropped);
        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(StreamStats::default());
        let (r2, s2) = (Arc::clone(&running), Arc::clone(&stats));
        let t = std::thread::spawn(move || {
            let mut m = mock;
            playback_loop(&mut m, rx, Channels::Stereo, 32, &r2, &s2);
        });
        std::thread::sleep(Duration::from_millis(20));
        let t0 = std::time::Instant::now();
        running.store(false, Ordering::SeqCst);
        t.join().unwrap();
        assert!(t0.elapsed() < Duration::from_millis(200));
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn speakers_start_runs_thread_and_drop_stops_it() {
        use crate::devices::{Speakers, ThreadConfig};
        // Регресс C8: поток обязан реально стартовать (раньше флаг running
        // выставлялся после spawn). Повторяем много раз.
        for _ in 0..50 {
            let (_tx, rx) = frame_ring_with::<f32>(64, 2, 0.0).unwrap();
            let mock = Mock::new(1000, 1_000_000);
            let calls = Arc::clone(&mock.calls);
            let dropped = Arc::clone(&mock.dropped);
            let cfg = AudioConfig::new(48_000, Channels::Stereo, 10_000);
            let mut sp = Speakers::<f32>::new(cfg).unwrap();
            let info = sp.start_with(mock, rx, ThreadConfig::default()).unwrap();
            assert_eq!(
                (info.sample_rate, info.channels),
                (48_000, Channels::Stereo)
            );
            assert!(info.device.is_none() && !info.converted);
            assert!(wait_until(|| calls.load(Ordering::SeqCst) > 0));
            drop(sp); // Drop -> stop -> join
            assert!(
                dropped.load(Ordering::SeqCst),
                "backend должен быть освобождён"
            );
        }
    }

    #[test]
    fn start_rejects_double_start_and_channel_mismatch() {
        use crate::devices::{Mic, ThreadConfig};
        let cfg = AudioConfig::new(48_000, Channels::Stereo, 10_000);
        let mut mic = Mic::<f32>::new(cfg).unwrap();

        let (tx_mono, _rx) = frame_ring_with::<f32>(64, 1, 0.0).unwrap();
        assert!(
            mic.start_with(Mock::new(0, 0), tx_mono, ThreadConfig::default())
                .is_err()
        );

        let (tx, _rx) = frame_ring_with::<f32>(64, 2, 0.0).unwrap();
        mic.start_with(Mock::new(0, 0), tx, ThreadConfig::default())
            .unwrap();
        let (tx2, _rx2) = frame_ring_with::<f32>(64, 2, 0.0).unwrap();
        assert!(
            mic.start_with(Mock::new(0, 0), tx2, ThreadConfig::default())
                .is_err()
        );
        assert!(wait_until(|| mic.stats().frames_processed > 0));
        mic.stop();
    }
}
