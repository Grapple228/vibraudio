//! Платформенно-независимое ядро аудио-потоков реального времени.
//!
//! Одна и та же логика заполнения блока воспроизведения, обработки underrun и
//! overrun и счётчиков используется **всеми** платформами: native-потоки
//! (ALSA/WASAPI) и web-воркле́т вызывают её одинаково, поэтому звук и поведение
//! при сбоях идентичны. Код без аллокаций и блокировок.

mod bridge;
mod carry;
mod fill;
mod slot;
mod stats;

pub use bridge::{CaptureBridge, MAX_BRIDGE_FRAMES, PlaybackBridge};
pub use carry::CarryBuf;
pub use fill::{FADE_FRAMES, PlaybackFill, push_capture};
pub use slot::{Slot, SlotRun};
pub use stats::{StreamStats, StreamStatsSnapshot};
