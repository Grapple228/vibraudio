//! Характеризационный тест бага C3 СТАРОГО кольца (`create_pair`).
//! Он проходит, пока баг существует, и удаляется вместе со старым API.
//! Показывает: частичная запись стерео-данных пишет нечётное число сэмплов,
//! после чего каналы L/R читаются вперемешку.
use vibraudio_ringbuffer::create_pair;

#[test]
fn legacy_ring_splits_stereo_frames_on_partial_write() {
    let (w, r) = create_pair::<8, f32>();
    assert_eq!(w.write(&[1., 1., 2., 2., 3., 3.]), 6); // свободно 1
    let written = w.write(&[4., 4., 5., 5.]); // свободно 7-6=1 сэмпл
    assert_eq!(written % 2, 1, "записано нечётное число сэмплов: {written}");
    let mut dst = [0.0; 8];
    let n = r.read(&mut dst);
    let tail = &dst[..n];
    // 7 сэмплов: последний кадр обрезан, дальше все кадры в другой фазе
    assert_eq!(n % 2, 1);
    assert_ne!(tail[n - 1], tail[n - 2]);
}
