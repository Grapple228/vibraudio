use std::sync::atomic::{AtomicU64, Ordering};

/// Счётчики потока. Пишутся из аудио-потока (Relaxed), читаются откуда угодно.
#[derive(Debug, Default)]
pub struct StreamStats {
    /// Блоков воспроизведения, в которых кольцо не успело дать данные.
    pub underrun_blocks: AtomicU64,
    /// Кадров захвата, потерянных из-за переполнения кольца.
    pub overrun_frames: AtomicU64,
    /// Ошибки бэкенда (запись/чтение).
    pub device_errors: AtomicU64,
    /// Кадров реально отданных устройству / полученных от устройства.
    pub frames_processed: AtomicU64,
}

impl StreamStats {
    pub fn snapshot(&self) -> StreamStatsSnapshot {
        StreamStatsSnapshot {
            underrun_blocks: self.underrun_blocks.load(Ordering::Relaxed),
            overrun_frames: self.overrun_frames.load(Ordering::Relaxed),
            device_errors: self.device_errors.load(Ordering::Relaxed),
            frames_processed: self.frames_processed.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamStatsSnapshot {
    pub underrun_blocks: u64,
    pub overrun_frames: u64,
    pub device_errors: u64,
    pub frames_processed: u64,
}
