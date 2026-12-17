mod error;

mod backend;
mod channels;

pub mod callback;
pub mod config;
pub mod device;
pub mod format;
pub mod sample;
pub mod stream;

pub use backend::{Backend, BackendAsync};
pub use channels::Channels;
pub use config::AudioConfig;
pub use config::SampleFormat;
pub use device::{
    ChannelProfile, DeviceInfo, NativeFormat, PcmDevice, StreamDirection, StreamInfo,
    preferred_channels,
};
pub use error::{Error, Result};
pub use format::{AudioFormatInfo, FormatSelection};

pub fn init() -> Result<()> {
    // LOGGING INITIALIZATION
    tracing_subscriber::fmt()
        .without_time() // For early development
        .with_target(false)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    Ok(())
}
