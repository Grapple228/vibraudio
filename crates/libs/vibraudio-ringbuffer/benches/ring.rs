use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;
use vibraudio_ringbuffer::{create_pair, frame_ring};

// 20 мс @ 48 кГц stereo = 960 кадров = 1920 сэмплов
const FRAMES: usize = 960;
const SAMPLES: usize = FRAMES * 2;

fn roundtrip(c: &mut Criterion) {
    let mut g = c.benchmark_group("ring_roundtrip_20ms_stereo");
    g.throughput(Throughput::Elements(SAMPLES as u64));
    let src = vec![0.25f32; SAMPLES];

    let (w, r) = create_pair::<4096, f32>();
    let mut dst = vec![0.0f32; SAMPLES];
    g.bench_function("legacy", |b| {
        b.iter(|| {
            black_box(w.write(black_box(&src)));
            black_box(r.read(black_box(&mut dst)));
        })
    });

    let (mut p, mut co) = frame_ring::<f32>(2048, 2).unwrap();
    g.bench_function("frame_ring", |b| {
        b.iter(|| {
            black_box(p.push(black_box(&src)));
            black_box(co.pop(black_box(&mut dst)));
        })
    });
    g.finish();
}

fn mix(c: &mut Criterion) {
    let mut g = c.benchmark_group("ring_read_add_20ms_stereo");
    g.throughput(Throughput::Elements(SAMPLES as u64));
    let src = vec![0.25f32; SAMPLES];
    let mut out = vec![0.0f32; SAMPLES];

    let (w, r) = create_pair::<4096, f32>();
    g.bench_function("legacy", |b| {
        b.iter(|| {
            w.write(&src);
            black_box(r.read_add(black_box(&mut out), 0.7));
        })
    });

    let (mut p, mut co) = frame_ring::<f32>(2048, 2).unwrap();
    g.bench_function("frame_ring", |b| {
        b.iter(|| {
            p.push(&src);
            black_box(co.pop_add(black_box(&mut out), 0.7));
        })
    });
    g.finish();
}

fn threaded(c: &mut Criterion) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Нужны минимум 2 физических ядра, иначе меряется квант планировщика.
    if std::thread::available_parallelism().map_or(1, |n| n.get()) < 2 {
        eprintln!("ring_two_threads: skipped (single core)");
        return;
    }
    let mut g = c.benchmark_group("ring_two_threads_10ms_stereo");
    const CH: usize = 480 * 2;
    g.throughput(Throughput::Elements(CH as u64));
    let src = vec![0.25f32; CH];

    // legacy: producer-поток крутится, бенч читает
    {
        let (w, r) = create_pair::<4096, f32>();
        let stop = Arc::new(AtomicBool::new(false));
        let st = Arc::clone(&stop);
        let s2 = src.clone();
        let t = std::thread::spawn(move || {
            while !st.load(Ordering::Relaxed) {
                if w.write(&s2) == 0 {
                    std::hint::spin_loop();
                }
            }
        });
        let mut dst = vec![0.0f32; CH];
        g.bench_function("legacy", |b| {
            b.iter(|| {
                while r.read(&mut dst) == 0 {
                    std::hint::spin_loop();
                }
                black_box(&dst);
            })
        });
        stop.store(true, Ordering::Relaxed);
        let _ = t.join();
    }

    {
        let (mut p, mut co) = frame_ring::<f32>(2048, 2).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let st = Arc::clone(&stop);
        let s2 = src.clone();
        let t = std::thread::spawn(move || {
            while !st.load(Ordering::Relaxed) {
                if p.push(&s2) == 0 {
                    std::hint::spin_loop();
                }
            }
        });
        let mut dst = vec![0.0f32; CH];
        g.bench_function("frame_ring", |b| {
            b.iter(|| {
                while co.pop(&mut dst) == 0 {
                    std::hint::spin_loop();
                }
                black_box(&dst);
            })
        });
        stop.store(true, Ordering::Relaxed);
        let _ = t.join();
    }
    g.finish();
}

criterion_group!(benches, roundtrip, mix, threaded);
criterion_main!(benches);
