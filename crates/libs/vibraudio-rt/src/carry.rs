use vibraudio_core::sample::Sample;

/// Остаток пакета устройства, не поместившийся в буфер вызывающего.
///
/// Нужен бэкендам, где устройство отдаёт пакеты произвольного размера (WASAPI):
/// без него хвост пакета терялся. Ёмкость задаётся один раз, дальше без аллокаций.
pub struct CarryBuf<S: Sample> {
    data: Vec<S>,
    start: usize,
    ch: usize,
}

impl<S: Sample> CarryBuf<S> {
    pub fn new(capacity_frames: usize, ch: usize) -> Self {
        let ch = ch.max(1);
        Self {
            data: Vec::with_capacity(capacity_frames * ch),
            start: 0,
            ch,
        }
    }

    pub fn len_frames(&self) -> usize {
        (self.data.len() - self.start) / self.ch
    }

    pub fn is_empty(&self) -> bool {
        self.data.len() == self.start
    }

    /// Заменить содержимое остатком `src` (интерлив). Возвращает сохранённые кадры
    /// (не больше ёмкости; лишнее отбрасывается без реаллокации).
    pub fn stash(&mut self, src: &[S]) -> usize {
        self.data.clear();
        self.start = 0;
        let frames = (src.len() / self.ch).min(self.data.capacity() / self.ch);
        self.data.extend_from_slice(&src[..frames * self.ch]);
        frames
    }

    /// Сохранить остаток прямо из буфера устройства (без предположений о выравнивании).
    ///
    /// # Safety
    /// `src` должен быть валиден для чтения `frames * ch * size_of::<S>()` байт, а `S`
    /// допускать любую битовую комбинацию (f32/i16).
    pub unsafe fn stash_raw(&mut self, src: *const u8, frames: usize) -> usize {
        self.data.clear();
        self.start = 0;
        let frames = frames.min(self.data.capacity() / self.ch);
        let samples = frames * self.ch;
        // SAFETY: ёмкость проверена выше; src валиден по контракту функции.
        unsafe {
            std::ptr::copy_nonoverlapping(
                src,
                self.data.as_mut_ptr() as *mut u8,
                samples * std::mem::size_of::<S>(),
            );
            self.data.set_len(samples);
        }
        frames
    }

    /// То же, но остаток — `frames` кадров тишины (флаг SILENT у пакета).
    pub fn stash_silence(&mut self, frames: usize) -> usize {
        self.data.clear();
        self.start = 0;
        let frames = frames.min(self.data.capacity() / self.ch);
        self.data.resize(frames * self.ch, S::ZERO);
        frames
    }

    /// Выдать до `dst.len()/ch` кадров. Возвращает число кадров.
    pub fn take(&mut self, dst: &mut [S]) -> usize {
        let n = self.len_frames().min(dst.len() / self.ch);
        let len = n * self.ch;
        dst[..len].copy_from_slice(&self.data[self.start..self.start + len]);
        self.start += len;
        if self.start == self.data.len() {
            self.data.clear();
            self.start = 0;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stash_and_take_in_pieces_preserves_order() {
        let mut c = CarryBuf::<f32>::new(8, 2);
        let src: Vec<f32> = (0..10)
            .flat_map(|i| [i as f32, -(i as f32)])
            .take(6 * 2)
            .collect();
        assert_eq!(c.stash(&src), 6);
        let mut out = [0.0f32; 4];
        assert_eq!(c.take(&mut out), 2);
        assert_eq!(out, [0.0, -0.0, 1.0, -1.0]);
        assert_eq!(c.len_frames(), 4);
        let mut out = [0.0f32; 20];
        assert_eq!(c.take(&mut out), 4);
        assert_eq!(&out[..8], &[2.0, -2.0, 3.0, -3.0, 4.0, -4.0, 5.0, -5.0]);
        assert!(c.is_empty());
        assert_eq!(c.take(&mut out), 0);
    }

    #[test]
    fn stash_clamps_to_capacity_without_reallocating() {
        let mut c = CarryBuf::<f32>::new(4, 1);
        let cap_before = c.data.capacity();
        assert_eq!(c.stash(&[1.0; 100]), cap_before);
        assert_eq!(c.data.capacity(), cap_before);
    }

    #[test]
    fn silence_stash_yields_zeros() {
        let mut c = CarryBuf::<i16>::new(16, 2);
        assert_eq!(c.stash_silence(5), 5);
        let mut out = [7i16; 10];
        assert_eq!(c.take(&mut out), 5);
        assert!(out.iter().all(|v| *v == 0));
    }

    #[test]
    fn stash_raw_copies_unaligned_bytes() {
        let mut c = CarryBuf::<f32>::new(4, 1);
        let vals = [1.5f32, -2.5, 3.5];
        let mut bytes = vec![0u8; 1 + vals.len() * 4]; // смещение 1 -> заведомо невыровнено
        for (i, v) in vals.iter().enumerate() {
            bytes[1 + i * 4..5 + i * 4].copy_from_slice(&v.to_ne_bytes());
        }
        let n = unsafe { c.stash_raw(bytes.as_ptr().add(1), 3) };
        assert_eq!(n, 3);
        let mut out = [0.0f32; 3];
        assert_eq!(c.take(&mut out), 3);
        assert_eq!(out, vals);
    }

    #[test]
    fn stash_replaces_previous_leftover() {
        let mut c = CarryBuf::<f32>::new(8, 1);
        c.stash(&[1.0, 2.0, 3.0]);
        c.stash(&[9.0]);
        let mut out = [0.0f32; 4];
        assert_eq!(c.take(&mut out), 1);
        assert_eq!(out[0], 9.0);
    }
}
