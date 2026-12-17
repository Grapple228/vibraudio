//! Мост «кольцо с произвольным числом каналов» <-> «стерео-блок воркле́та».
//!
//! `worklet.js` всегда обменивается интерливом [L, R, L, R...]. Кольцо
//! пользователя имеет `stride` = число каналов конфигурации (1 или 2); мост
//! выполняет тот же mono<->stereo перенос, что делают native-бэкенды.

use crate::{PlaybackFill, StreamStats, push_capture};
use std::sync::Arc;
use vibraudio_core::{Error, Result};
use vibraudio_ringbuffer::{Consumer, Producer};

/// Максимум кадров в одном вызове воркле́та (совпадает с MAX_FRAMES в worklet.js).
pub const MAX_BRIDGE_FRAMES: usize = 256;

pub struct PlaybackBridge {
    rx: Consumer<f32>,
    ch: usize,
    fill: PlaybackFill,
    stats: Arc<StreamStats>,
    mono: [f32; MAX_BRIDGE_FRAMES],
}

impl PlaybackBridge {
    pub fn new(rx: Consumer<f32>, stats: Arc<StreamStats>) -> Result<Self> {
        let ch = rx.stride();
        if ch != 1 && ch != 2 {
            return Err(Error::InvalidConfig);
        }
        Ok(Self {
            rx,
            ch,
            fill: PlaybackFill::new(),
            stats,
            mono: [0.0; MAX_BRIDGE_FRAMES],
        })
    }

    /// Заполнить `out` стерео-интерливом (кадров <= `MAX_BRIDGE_FRAMES`).
    /// Не аллоцирует и не блокируется.
    pub fn render_stereo(&mut self, out: &mut [f32]) {
        let frames = (out.len() / 2).min(MAX_BRIDGE_FRAMES);
        if frames == 0 {
            return;
        }
        if self.ch == 2 {
            self.fill
                .fill(&mut self.rx, &mut out[..frames * 2], 2, &self.stats);
        } else {
            self.fill
                .fill(&mut self.rx, &mut self.mono[..frames], 1, &self.stats);
            for (i, v) in self.mono[..frames].iter().enumerate() {
                out[i * 2] = *v;
                out[i * 2 + 1] = *v;
            }
        }
        self.stats
            .frames_processed
            .fetch_add(frames as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct CaptureBridge {
    tx: Producer<f32>,
    ch: usize,
    stats: Arc<StreamStats>,
    mono: [f32; MAX_BRIDGE_FRAMES],
}

impl CaptureBridge {
    pub fn new(tx: Producer<f32>, stats: Arc<StreamStats>) -> Result<Self> {
        let ch = tx.stride();
        if ch != 1 && ch != 2 {
            return Err(Error::InvalidConfig);
        }
        Ok(Self {
            tx,
            ch,
            stats,
            mono: [0.0; MAX_BRIDGE_FRAMES],
        })
    }

    /// Принять стерео-интерлив (кадров <= `MAX_BRIDGE_FRAMES`).
    pub fn ingest_stereo(&mut self, input: &[f32]) {
        let frames = (input.len() / 2).min(MAX_BRIDGE_FRAMES);
        if frames == 0 {
            return;
        }
        if self.ch == 2 {
            push_capture(&mut self.tx, &input[..frames * 2], &self.stats);
        } else {
            for i in 0..frames {
                self.mono[i] = (input[i * 2] + input[i * 2 + 1]) * 0.5;
            }
            push_capture(&mut self.tx, &self.mono[..frames], &self.stats);
        }
    }
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks)] // as_chunks ещё нестабилен на MSRV проекта
mod tests {
    use super::*;
    use vibraudio_ringbuffer::frame_ring_with;

    #[test]
    fn rejects_unsupported_channel_count() {
        let (_tx, rx) = frame_ring_with::<f32>(16, 3, 0.0).unwrap();
        assert!(PlaybackBridge::new(rx, Arc::default()).is_err());
    }

    #[test]
    fn mono_ring_is_duplicated_to_both_stereo_channels() {
        let (mut tx, rx) = frame_ring_with::<f32>(512, 1, 0.0).unwrap();
        let mut b = PlaybackBridge::new(rx, Arc::default()).unwrap();
        tx.push(&vec![0.4f32; 256]);
        let mut out = vec![0.0f32; 128 * 2];
        b.render_stereo(&mut out);
        b.render_stereo(&mut out);
        for f in out.chunks_exact(2) {
            assert_eq!(f[0], f[1]);
            assert_eq!(f[0], 0.4);
        }
    }

    #[test]
    fn stereo_ring_keeps_channels_apart() {
        let (mut tx, rx) = frame_ring_with::<f32>(512, 2, 0.0).unwrap();
        let mut b = PlaybackBridge::new(rx, Arc::default()).unwrap();
        let src: Vec<f32> = (0..256).flat_map(|_| [0.25f32, -0.25]).collect();
        tx.push(&src);
        let mut out = vec![0.0f32; 128 * 2];
        b.render_stereo(&mut out);
        b.render_stereo(&mut out);
        for f in out.chunks_exact(2) {
            assert_eq!((f[0], f[1]), (0.25, -0.25));
        }
    }

    #[test]
    fn capture_downmixes_to_mono_and_keeps_stereo() {
        let (tx, mut rx) = frame_ring_with::<f32>(512, 1, 0.0).unwrap();
        let mut c = CaptureBridge::new(tx, Arc::default()).unwrap();
        let input: Vec<f32> = (0..128).flat_map(|_| [1.0f32, 0.0]).collect();
        c.ingest_stereo(&input);
        let mut o = vec![0.0f32; 128];
        assert_eq!(rx.pop(&mut o), 128);
        assert!(o.iter().all(|v| *v == 0.5));

        let (tx, mut rx) = frame_ring_with::<f32>(512, 2, 0.0).unwrap();
        let mut c = CaptureBridge::new(tx, Arc::default()).unwrap();
        c.ingest_stereo(&input);
        let mut o = vec![0.0f32; 256];
        assert_eq!(rx.pop(&mut o), 128);
        assert_eq!(&o[..2], &[1.0, 0.0]);
    }

    #[test]
    fn oversized_blocks_are_clamped_not_overflowed() {
        let (mut tx, rx) = frame_ring_with::<f32>(2048, 2, 0.0).unwrap();
        let mut b = PlaybackBridge::new(rx, Arc::default()).unwrap();
        tx.push(&vec![0.1f32; 1024 * 2]);
        let mut out = vec![0.0f32; 1024 * 2];
        b.render_stereo(&mut out); // обработает только MAX_BRIDGE_FRAMES кадров, без паники
    }
}
