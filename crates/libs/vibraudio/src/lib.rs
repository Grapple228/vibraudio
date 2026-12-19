#[doc = "hidden"]
pub mod core {
    pub use vibraudio_core::*;
}

#[doc = "hidden"]
#[cfg(feature = "mp3")]
pub mod mp3 {
    pub use vibraudio_mp3::*;
}

pub mod devices;
mod discovery;

pub use discovery::{default_device, default_input, default_output, list_devices};
pub use vibraudio_core::{
    ChannelProfile, DeviceInfo, NativeFormat, StreamDirection, StreamInfo, preferred_channels,
};

#[cfg(not(target_arch = "wasm32"))]
mod io_loops;
pub use vibraudio_rt::{PlaybackFill, Slot, SlotRun, StreamStats, StreamStatsSnapshot};

#[doc = "hidden"]
pub mod ringbuffer {
    pub use vibraudio_ringbuffer::*;
}

#[doc = "hidden"]
pub mod thread {
    pub use vibraudio_thread::*;
}

pub mod backend {
    #[cfg(target_os = "linux")]
    pub mod alsa {
        pub use vibraudio_alsa::*;
    }

    #[cfg(target_os = "windows")]
    pub mod wasapi {
        pub use vibraudio_wasapi::*;
    }

    #[cfg(target_arch = "wasm32")]
    pub mod web {
        pub use vibraudio_web::*;
    }
}

pub mod platform {
    #[cfg(target_os = "linux")]
    pub type DefaultBackend<S> = vibraudio_alsa::AlsaBackend<S>;

    #[cfg(target_os = "linux")]
    pub use vibraudio_alsa::FRAMES;

    #[cfg(target_os = "windows")]
    pub type DefaultBackend<S> = vibraudio_wasapi::WasapiBackend<S>;

    #[cfg(target_os = "windows")]
    pub use vibraudio_wasapi::FRAMES;

    #[cfg(target_arch = "wasm32")]
    pub type DefaultBackend<S> = vibraudio_web::WebBackend<S>;
    #[cfg(target_arch = "wasm32")]
    pub use vibraudio_web::FRAMES;
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_arch = "wasm32")))]
compile_error!("vibraudio currently supports only Linux, Windows and wasm32");
