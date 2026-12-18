use crate::stats::StreamStats;
use std::sync::atomic::Ordering;
use vibraudio_core::sample::Sample;
use vibraudio_ringbuffer::{Consumer, Producer};

/// Длина плавного входа/выхода в кадрах (~0.67 мс @ 48 кГц): убирает щелчок
/// при обрыве и возобновлении звука, не добавляя слышимой задержки.
pub const FADE_FRAMES: usize = 32;

const MAX_CH: usize = 2;

/// Состояние заполнения блока воспроизведения (общее для всех платформ).
///
/// * Данные есть — блок отдаётся как есть, без обработки.
/// * Данных не хватило — хвост блока плавно затухает от последнего кадра в
///   ноль, дальше идёт тишина.
/// * Данные вернулись после тишины — первые `FADE_FRAMES` кадров нарастают.
#[derive(Debug, Clone, Copy)]
pub struct PlaybackFill {
    last: [f32; MAX_CH],
    silent: bool,
}

impl Default for PlaybackFill {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackFill {
    pub const fn new() -> Self {
        Self {
            last: [0.0; MAX_CH],
            silent: true,
        }
    }

    /// Заполнить `out` (кратно `ch`) из `rx`. Возвращает число кадров реального звука.
    pub fn fill<S: Sample>(
        &mut self,
        rx: &mut Consumer<S>,
        out: &mut [S],
        ch: usize,
        stats: &StreamStats,
    ) -> usize {
        let ch = ch.clamp(1, MAX_CH);
        let frames = out.len() / ch;
        if frames == 0 {
            return 0;
        }
        let got = rx.pop(&mut out[..frames * ch]);
        if self.finish_block(out, ch, got) {
            stats.underrun_blocks.fetch_add(1, Ordering::Relaxed);
        }
        got
    }

    /// Применить политику underrun к блоку, в котором первые `got` кадров — реальный звук,
    /// а остальное не определено (будет перезаписано). Используется и без кольца:
    /// источниками кадров, которые копируют данные сами (`PlaybackSink`).
    ///
    /// Возвращает `true`, если блок неполный (underrun).
    pub fn finish_block<S: Sample>(&mut self, out: &mut [S], ch: usize, got: usize) -> bool {
        debug_assert!(ch == 1 || ch == 2);
        let ch = ch.clamp(1, MAX_CH);
        let frames = out.len() / ch;
        if frames == 0 {
            return false;
        }
        let got = got.min(frames);

        // Вход после тишины: плавное нарастание первых кадров реальных данных.
        if got > 0 && self.silent {
            Self::ramp(&mut out[..got * ch], ch, got.min(FADE_FRAMES), true);
        }

        if got == frames {
            self.silent = false;
            self.remember(out, ch, frames);
            return false;
        }

        // Underrun.
        let rem = frames - got;

        if got == 0 && self.silent {
            out[..frames * ch].fill(S::ZERO);
            return true;
        }

        // Затухание от последнего реального кадра (текущего блока или прошлого).
        let from = if got > 0 {
            let mut l = [0.0; MAX_CH];
            for (c, v) in l.iter_mut().enumerate().take(ch) {
                *v = out[(got - 1) * ch + c].to_f32();
            }
            l
        } else {
            self.last
        };
        for j in 0..rem {
            let t = 1.0 - (j + 1) as f32 / rem as f32;
            for c in 0..ch {
                out[(got + j) * ch + c] = S::from_f32(from[c] * t);
            }
        }
        self.silent = true;
        self.last = [0.0; MAX_CH];
        true
    }

    fn remember<S: Sample>(&mut self, out: &[S], ch: usize, frames: usize) {
        for c in 0..ch {
            self.last[c] = out[(frames - 1) * ch + c].to_f32();
        }
    }

    /// Линейная огибающая по первым `n` кадрам (`up` = нарастание).
    fn ramp<S: Sample>(buf: &mut [S], ch: usize, n: usize, up: bool) {
        for j in 0..n {
            let t = if up {
                (j + 1) as f32 / (n + 1) as f32
            } else {
                1.0 - (j + 1) as f32 / (n + 1) as f32
            };
            for c in 0..ch {
                let v = buf[j * ch + c].to_f32() * t;
                buf[j * ch + c] = S::from_f32(v);
            }
        }
    }
}

/// Захват: положить блок в кольцо, при переполнении лишнее отбросить и посчитать.
#[inline]
pub fn push_capture<S: Sample>(tx: &mut Producer<S>, data: &[S], stats: &StreamStats) {
    let frames = data.len() / tx.stride();
    let pushed = tx.push(data);
    stats
        .frames_processed
        .fetch_add(pushed as u64, Ordering::Relaxed);
    if pushed < frames {
        stats
            .overrun_frames
            .fetch_add((frames - pushed) as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks)] // as_chunks ещё нестабилен на MSRV проекта
mod tests {
    use super::*;
    use vibraudio_ringbuffer::frame_ring_with;

    fn ring(ch: usize) -> (Producer<f32>, Consumer<f32>) {
        frame_ring_with::<f32>(4096, ch, 0.0).unwrap()
    }

    fn max_step(buf: &[f32], ch: usize, c: usize) -> f32 {
        buf.chunks_exact(ch)
            .map(|f| f[c])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn full_block_passes_through_unchanged_after_warmup() {
        let (mut tx, mut rx) = ring(2);
        let stats = StreamStats::default();
        let mut fill = PlaybackFill::new();
        // первый блок после тишины нарастает, второй — без изменений
        let data = vec![0.5f32; 128 * 2];
        tx.push(&data);
        tx.push(&data);
        let mut out = vec![0.0f32; 128 * 2];
        assert_eq!(fill.fill(&mut rx, &mut out, 2, &stats), 128);
        assert!(out[0] < 0.5 && out[2 * FADE_FRAMES] == 0.5);
        assert_eq!(fill.fill(&mut rx, &mut out, 2, &stats), 128);
        assert!(out.iter().all(|v| *v == 0.5));
        assert_eq!(stats.snapshot().underrun_blocks, 0);
    }

    #[test]
    fn underrun_fades_out_without_a_click_and_then_stays_silent() {
        for ch in [1usize, 2] {
            let (mut tx, mut rx) = ring(ch);
            let stats = StreamStats::default();
            let mut fill = PlaybackFill::new();
            let n = 256;
            tx.push(&vec![0.8f32; n * ch]);
            let mut out = vec![0.0f32; n * ch];
            fill.fill(&mut rx, &mut out, ch, &stats); // прогрев
            // ring пуст -> underrun целиком
            let mut out2 = vec![9.0f32; n * ch];
            assert_eq!(fill.fill(&mut rx, &mut out2, ch, &stats), 0);
            assert_eq!(stats.snapshot().underrun_blocks, 1);
            // граница блоков: 0.8 -> первый кадр затухания; шаг не больше 1/n от амплитуды
            for c in 0..ch {
                assert!((out2[c] - 0.8).abs() < 0.8 / n as f32 * 2.0 + 1e-3);
                assert_eq!(out2[(n - 1) * ch + c], 0.0);
                assert!(max_step(&out2, ch, c) < 0.8 / n as f32 * 2.0 + 1e-3);
            }
            // следующий underrun — чистая тишина
            let mut out3 = vec![9.0f32; n * ch];
            assert_eq!(fill.fill(&mut rx, &mut out3, ch, &stats), 0);
            assert!(out3.iter().all(|v| *v == 0.0));
        }
    }

    #[test]
    fn partial_block_fades_tail_and_resumes_with_fade_in() {
        let (mut tx, mut rx) = ring(1);
        let stats = StreamStats::default();
        let mut fill = PlaybackFill::new();
        tx.push(&vec![0.6f32; 64]);
        let mut out = vec![0.0f32; 64];
        fill.fill(&mut rx, &mut out, 1, &stats); // прогрев, silent=false

        tx.push(&[0.6f32; 40]);
        let mut out = vec![0.0f32; 64];
        assert_eq!(fill.fill(&mut rx, &mut out, 1, &stats), 40);
        assert_eq!(out[39], 0.6);
        assert!(out[40] <= 0.6 && out[40] > 0.0);
        assert_eq!(out[63], 0.0);
        assert!(out[40..].windows(2).all(|w| w[1] <= w[0]));

        // данные вернулись -> нарастание
        tx.push(&vec![0.6f32; 64]);
        let mut out = vec![0.0f32; 64];
        assert_eq!(fill.fill(&mut rx, &mut out, 1, &stats), 64);
        assert!(out[0] < 0.1);
        assert!(out[..FADE_FRAMES].windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(out[FADE_FRAMES], 0.6);
    }

    #[test]
    fn works_for_i16_samples_too() {
        let (mut tx, mut rx) = frame_ring_with::<i16>(256, 2, 0).unwrap();
        let stats = StreamStats::default();
        let mut fill = PlaybackFill::new();
        tx.push(&vec![20_000i16; 64 * 2]);
        let mut out = vec![0i16; 64 * 2];
        fill.fill(&mut rx, &mut out, 2, &stats);
        let mut out = vec![1i16; 64 * 2];
        fill.fill(&mut rx, &mut out, 2, &stats);
        assert_eq!(out[64 * 2 - 1], 0);
        assert!(out[0].abs() > 15_000);
    }

    #[test]
    fn push_capture_counts_overrun_in_frames() {
        let (mut tx, mut rx) = frame_ring_with::<f32>(4, 2, 0.0).unwrap();
        let stats = StreamStats::default();
        push_capture(&mut tx, &[1.0; 6 * 2], &stats);
        let s = stats.snapshot();
        assert_eq!(s.frames_processed, 4);
        assert_eq!(s.overrun_frames, 2);
        let mut o = [0.0f32; 8];
        assert_eq!(rx.pop(&mut o), 4);
    }

    #[test]
    fn finish_block_matches_fill_for_external_sources() {
        // Источник без кольца: 40 реальных кадров из 64, затем возврат данных.
        let mut fill = PlaybackFill::new();
        let mut warm = vec![0.6f32; 64];
        assert!(!fill.finish_block(&mut warm, 1, 64));

        let mut out = vec![0.6f32; 64];
        assert!(fill.finish_block(&mut out, 1, 40));
        assert_eq!(out[39], 0.6);
        assert!(out[40] > 0.0 && out[40] <= 0.6);
        assert_eq!(out[63], 0.0);

        let mut back = vec![0.6f32; 64];
        assert!(!fill.finish_block(&mut back, 1, 64));
        assert!(back[0] < 0.1 && back[FADE_FRAMES] == 0.6);
    }
}
