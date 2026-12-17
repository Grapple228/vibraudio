//! Печатает устройства по умолчанию и список устройств с родным форматом и
//! рекомендуемым числом каналов: `cargo run -p vibraudio --example devices`.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use vibraudio::{ChannelProfile, DeviceInfo, StreamDirection, default_device, list_devices};

/// Минимальный block_on: на native функции обнаружения не ждут ничего асинхронного.
fn block_on<F: Future>(f: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

fn print(d: &DeviceInfo) {
    println!(
        "  {}{} [{}]\n      native: {} Hz, {} ch | voice -> {}, music -> {}",
        if d.is_default { "* " } else { "  " },
        d.name,
        d.id,
        d.native.sample_rate,
        d.native.channels,
        d.preferred_channels(ChannelProfile::Voice),
        d.preferred_channels(ChannelProfile::Music),
    );
}

fn main() {
    for (title, dir) in [
        ("Output (playback)", StreamDirection::Playback),
        ("Input (capture)", StreamDirection::Capture),
    ] {
        println!("{title}:");
        match block_on(default_device(dir)) {
            Ok(d) => println!(
                "  default: {} -> {}",
                d.name,
                d.preferred_channels(ChannelProfile::Voice)
            ),
            Err(e) => println!("  default: error: {e}"),
        }
        match block_on(list_devices(dir)) {
            Ok(list) => list.iter().for_each(print),
            Err(e) => println!("  list: error: {e}"),
        }
    }
}
