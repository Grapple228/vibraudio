//! Кадровое lock-free SPSC-кольцо.
//!
//! * Элемент хранения `T`, «кадр» = `stride` подряд идущих `T` (для интерлива
//!   f32 `stride` = число каналов). Все операции работают **в кадрах**, поэтому
//!   граница кадров (L/R) не может сдвинуться при частичной записи.
//! * Ёмкость округляется вверх до степени двойки; индексы свободно бегущие
//!   (`wrapping`), поэтому нет `%` и нет «потерянного» слота.
//! * `head`/`tail` лежат на разных cache-line; каждая сторона кэширует
//!   счётчик противоположной стороны и обращается к атомику только при нехватке.
//! * Горячий путь не аллоцирует и не блокируется.

use std::{
    cell::UnsafeCell,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingError {
    ZeroStride,
    ZeroCapacity,
    TooLarge,
}

impl fmt::Display for RingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroStride => f.write_str("ring stride must be > 0"),
            Self::ZeroCapacity => f.write_str("ring capacity must be > 0"),
            Self::TooLarge => f.write_str("ring capacity too large"),
        }
    }
}

impl std::error::Error for RingError {}

#[repr(align(128))]
struct Pad<V>(V);

struct Inner<T> {
    buf: Box<[UnsafeCell<T>]>,
    mask: usize,
    stride: usize,
    head: Pad<AtomicUsize>, // пишет только Producer
    tail: Pad<AtomicUsize>, // пишет только Consumer
}

// SAFETY: доступ к `buf` разделён протоколом head/tail (Release/Acquire):
// Producer пишет только в свободную область, Consumer читает только в занятую.
unsafe impl<T: Send> Send for Inner<T> {}
unsafe impl<T: Send> Sync for Inner<T> {}

impl<T> Inner<T> {
    #[inline(always)]
    fn cap(&self) -> usize {
        self.mask + 1
    }

    #[inline(always)]
    fn base(&self) -> *mut T {
        // `UnsafeCell<T>` is `repr(transparent)`.
        self.buf.as_ptr() as *mut T
    }
}

/// Создать кольцо: `capacity_frames` кадров по `stride` элементов.
pub fn frame_ring<T: Copy + Default>(
    capacity_frames: usize,
    stride: usize,
) -> Result<(Producer<T>, Consumer<T>), RingError> {
    frame_ring_with(capacity_frames, stride, T::default())
}

/// То же, что [`frame_ring`], но начальное значение слотов задаётся явно
/// (для типов без `Default`, например `Sample::ZERO`).
pub fn frame_ring_with<T: Copy>(
    capacity_frames: usize,
    stride: usize,
    fill: T,
) -> Result<(Producer<T>, Consumer<T>), RingError> {
    if stride == 0 {
        return Err(RingError::ZeroStride);
    }
    if capacity_frames == 0 {
        return Err(RingError::ZeroCapacity);
    }
    let cap = capacity_frames
        .checked_next_power_of_two()
        .ok_or(RingError::TooLarge)?;
    let len = cap.checked_mul(stride).ok_or(RingError::TooLarge)?;

    let buf: Box<[UnsafeCell<T>]> = (0..len).map(|_| UnsafeCell::new(fill)).collect();
    let inner = Arc::new(Inner {
        buf,
        mask: cap - 1,
        stride,
        head: Pad(AtomicUsize::new(0)),
        tail: Pad(AtomicUsize::new(0)),
    });

    Ok((
        Producer {
            inner: Arc::clone(&inner),
            head: 0,
            cached_tail: 0,
        },
        Consumer {
            inner,
            tail: 0,
            cached_head: 0,
        },
    ))
}

pub struct Producer<T> {
    inner: Arc<Inner<T>>,
    head: usize,
    cached_tail: usize,
}

impl<T: Copy> Producer<T> {
    #[inline(always)]
    pub fn stride(&self) -> usize {
        self.inner.stride
    }

    #[inline(always)]
    pub fn capacity_frames(&self) -> usize {
        self.inner.cap()
    }

    /// Свободно кадров (точное значение: свежий Acquire-load `tail`).
    #[inline]
    pub fn free_frames(&mut self) -> usize {
        self.cached_tail = self.inner.tail.0.load(Ordering::Acquire);
        self.inner.cap() - self.head.wrapping_sub(self.cached_tail)
    }

    /// Записать столько целых кадров, сколько влезает. Хвост `src`, не кратный
    /// `stride`, игнорируется. Возвращает число записанных **кадров**.
    #[inline]
    pub fn push(&mut self, src: &[T]) -> usize {
        let stride = self.inner.stride;
        let want = src.len() / stride;
        if want == 0 {
            return 0;
        }
        let mut free = {
            let cap = self.inner.cap();
            cap - self.head.wrapping_sub(self.cached_tail)
        };
        if free < want {
            self.cached_tail = self.inner.tail.0.load(Ordering::Acquire);
            free = self.inner.cap() - self.head.wrapping_sub(self.cached_tail);
        }
        let n = want.min(free);
        if n == 0 {
            return 0;
        }

        let cap = self.inner.cap();
        let pos = self.head & self.inner.mask;
        let first = n.min(cap - pos);
        // SAFETY: область [head, head+n) свободна (проверено через tail), а
        // Consumer её не читает до Release-store нового head.
        unsafe {
            let base = self.inner.base();
            std::ptr::copy_nonoverlapping(src.as_ptr(), base.add(pos * stride), first * stride);
            if n > first {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr().add(first * stride),
                    base,
                    (n - first) * stride,
                );
            }
        }
        self.head = self.head.wrapping_add(n);
        self.inner.head.0.store(self.head, Ordering::Release);
        n
    }

    /// Всё или ничего: для пакетов/кадров, которые нельзя резать.
    #[inline]
    pub fn push_exact(&mut self, src: &[T]) -> bool {
        let frames = src.len() / self.inner.stride;
        if self.free_frames() < frames {
            return false;
        }
        self.push(src) == frames
    }
}

pub struct Consumer<T> {
    inner: Arc<Inner<T>>,
    tail: usize,
    cached_head: usize,
}

impl<T: Copy> Consumer<T> {
    #[inline(always)]
    pub fn stride(&self) -> usize {
        self.inner.stride
    }

    #[inline(always)]
    pub fn capacity_frames(&self) -> usize {
        self.inner.cap()
    }

    /// Доступно кадров для чтения (точное значение: свежий Acquire-load `head`).
    #[inline]
    pub fn available_frames(&mut self) -> usize {
        self.cached_head = self.inner.head.0.load(Ordering::Acquire);
        self.cached_head.wrapping_sub(self.tail)
    }

    /// Два непрерывных среза с доступными данными (без копирования).
    /// После обработки вызвать [`Consumer::consume`].
    #[inline]
    pub fn slices(&mut self) -> (&[T], &[T]) {
        let n = self.available_frames();
        if n == 0 {
            return (&[], &[]);
        }
        let stride = self.inner.stride;
        let cap = self.inner.cap();
        let pos = self.tail & self.inner.mask;
        let first = n.min(cap - pos);
        // SAFETY: [tail, tail+n) опубликовано Producer'ом (Acquire на head).
        unsafe {
            let base = self.inner.base();
            let a = std::slice::from_raw_parts(base.add(pos * stride), first * stride);
            let b = std::slice::from_raw_parts(base, (n - first) * stride);
            (a, b)
        }
    }

    /// Освободить `frames` кадров. Ограничивается значением `head`, снятым
    /// последним вызовом `available_frames`/`slices`/`pop` (без нового load).
    #[inline]
    pub fn consume(&mut self, frames: usize) {
        let n = frames.min(self.cached_head.wrapping_sub(self.tail));
        self.tail = self.tail.wrapping_add(n);
        self.inner.tail.0.store(self.tail, Ordering::Release);
    }

    /// Прочитать до `dst.len()/stride` кадров. Возвращает число **кадров**.
    #[inline]
    pub fn pop(&mut self, dst: &mut [T]) -> usize {
        let stride = self.inner.stride;
        let want = dst.len() / stride;
        let (a, b) = self.slices();
        let n = want.min((a.len() + b.len()) / stride);
        if n == 0 {
            return 0;
        }
        let first = a.len().min(n * stride);
        dst[..first].copy_from_slice(&a[..first]);
        let rest = n * stride - first;
        if rest > 0 {
            dst[first..first + rest].copy_from_slice(&b[..rest]);
        }
        self.consume(n);
        n
    }

    /// Выбросить всё накопленное (после xrun/рестарта потока).
    #[inline]
    pub fn clear(&mut self) {
        let n = self.available_frames();
        self.consume(n);
    }
}

impl Consumer<f32> {
    /// Прочитать и **добавить** к `dst` с коэффициентом `gain` (микширование).
    /// Возвращает число кадров.
    #[inline]
    pub fn pop_add(&mut self, dst: &mut [f32], gain: f32) -> usize {
        let stride = self.inner.stride;
        let want = dst.len() / stride;
        let (a, b) = self.slices();
        let n = want.min((a.len() + b.len()) / stride);
        if n == 0 {
            return 0;
        }
        let first = a.len().min(n * stride);
        for (d, s) in dst[..first].iter_mut().zip(&a[..first]) {
            *d += *s * gain;
        }
        let rest = n * stride - first;
        for (d, s) in dst[first..first + rest].iter_mut().zip(&b[..rest]) {
            *d += *s * gain;
        }
        self.consume(n);
        n
    }
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks)] // as_chunks ещё нестабилен на MSRV проекта
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_params() {
        assert_eq!(frame_ring::<f32>(0, 2).err(), Some(RingError::ZeroCapacity));
        assert_eq!(frame_ring::<f32>(8, 0).err(), Some(RingError::ZeroStride));
    }

    #[test]
    fn capacity_rounds_up_and_uses_every_slot() {
        let (mut p, mut c) = frame_ring::<f32>(5, 2).unwrap();
        assert_eq!(p.capacity_frames(), 8);
        let src: Vec<f32> = (0..16).map(|v| v as f32).collect();
        assert_eq!(p.push(&src), 8); // все 8 слотов, а не 7
        assert_eq!(p.push(&[0.0, 0.0]), 0);
        let mut dst = [0.0; 16];
        assert_eq!(c.pop(&mut dst), 8);
        assert_eq!(&dst[..], &src[..]);
    }

    #[test]
    fn partial_write_never_splits_a_frame() {
        // Регресс C3: у старого кольца свободно N-1-used сэмплов (нечётно),
        // и запись 4 сэмплов в 3 свободных ломала границу L/R.
        let (mut p, mut c) = frame_ring::<f32>(4, 2).unwrap();
        assert_eq!(p.push(&[1., 1., 2., 2., 3., 3.]), 3);
        // свободен 1 кадр, пишем 2 кадра -> должен записаться ровно 1 кадр
        assert_eq!(p.push(&[4., 4., 5., 5.]), 1);
        let mut dst = [0.0; 8];
        assert_eq!(c.pop(&mut dst), 4);
        for f in dst.chunks_exact(2) {
            assert_eq!(f[0], f[1], "L/R разъехались: {f:?}");
        }
    }

    #[test]
    fn odd_tail_is_ignored() {
        let (mut p, mut c) = frame_ring::<f32>(4, 2).unwrap();
        assert_eq!(p.push(&[1., 1., 2.]), 1);
        let mut dst = [0.0; 4];
        assert_eq!(c.pop(&mut dst), 1);
        assert_eq!(&dst[..2], &[1., 1.]);
    }

    #[test]
    fn push_exact_is_all_or_nothing() {
        let (mut p, mut c) = frame_ring::<f32>(2, 1).unwrap();
        assert!(p.push_exact(&[1.0]));
        assert!(!p.push_exact(&[2.0, 3.0]));
        let mut d = [0.0; 4];
        assert_eq!(c.pop(&mut d), 1);
        assert_eq!(d[0], 1.0);
    }

    #[test]
    fn wraps_around_many_times() {
        let (mut p, mut c) = frame_ring::<u32>(8, 2).unwrap();
        let mut next_w = 0u32;
        let mut next_r = 0u32;
        let mut buf = [0u32; 10];
        for round in 0..1000 {
            let n = 1 + (round % 5);
            let mut src = Vec::new();
            for _ in 0..n {
                src.extend_from_slice(&[next_w, next_w]);
                next_w += 1;
            }
            let w = p.push(&src);
            next_w -= (n - w) as u32; // не записанное — перегенерируем
            let r = c.pop(&mut buf);
            for f in buf[..r * 2].chunks_exact(2) {
                assert_eq!(f, [next_r, next_r]);
                next_r += 1;
            }
        }
    }

    #[test]
    fn slices_and_consume_expose_both_halves() {
        let (mut p, mut c) = frame_ring::<f32>(4, 1).unwrap();
        assert_eq!(p.push(&[1., 2., 3.]), 3);
        let mut tmp = [0.0; 2];
        assert_eq!(c.pop(&mut tmp), 2);
        assert_eq!(p.push(&[4., 5., 6.]), 3); // оборачивается
        let (a, b) = c.slices();
        assert_eq!(a.len() + b.len(), 4);
        assert!(!b.is_empty());
        let all: Vec<f32> = a.iter().chain(b).copied().collect();
        assert_eq!(all, [3., 4., 5., 6.]);
        c.consume(4);
        assert_eq!(c.available_frames(), 0);
    }

    #[test]
    fn pop_add_mixes_with_gain() {
        let (mut p, mut c) = frame_ring::<f32>(4, 2).unwrap();
        p.push(&[1., 2., 3., 4.]);
        let mut out = [10.0; 4];
        assert_eq!(c.pop_add(&mut out, 0.5), 2);
        assert_eq!(out, [10.5, 11.0, 11.5, 12.0]);
    }

    #[test]
    fn clear_drops_everything() {
        let (mut p, mut c) = frame_ring::<f32>(4, 2).unwrap();
        p.push(&[1., 1., 2., 2.]);
        c.clear();
        assert_eq!(c.available_frames(), 0);
        assert_eq!(p.free_frames(), 4);
    }

    #[test]
    fn spsc_threads_keep_order_and_frame_alignment() {
        let (mut p, mut c) = frame_ring::<u32>(64, 2).unwrap();
        const TOTAL: u32 = 100_000;
        let prod = std::thread::spawn(move || {
            let mut i = 0u32;
            while i < TOTAL {
                let n = (TOTAL - i).min(7);
                let mut src = [0u32; 14];
                for k in 0..n as usize {
                    src[k * 2] = i + k as u32;
                    src[k * 2 + 1] = i + k as u32;
                }
                i += p.push(&src[..n as usize * 2]) as u32;
                std::thread::yield_now();
            }
        });
        let mut expect = 0u32;
        let mut buf = [0u32; 32];
        while expect < TOTAL {
            let r = c.pop(&mut buf);
            for f in buf[..r * 2].chunks_exact(2) {
                assert_eq!(f, [expect, expect]);
                expect += 1;
            }
            std::thread::yield_now();
        }
        prod.join().unwrap();
    }
}
