mod backend;
mod devices;
mod error;
pub mod ffi;

pub use backend::AlsaBackend;
pub use backend::FRAMES;
pub use devices::{default_device, list_devices};
