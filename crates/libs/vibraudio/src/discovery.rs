//! Единый для всех платформ API обнаружения устройств.
//!
//! ```ignore
//! let mic = vibraudio::default_input().await?;
//! let ch = mic.preferred_channels(ChannelProfile::Voice); // основной код не гадает mono/stereo
//! ```
//! Функции `async` на всех платформах (на web для этого нужен AudioContext).

use vibraudio_core::{DeviceInfo, Result, StreamDirection};

/// Устройство по умолчанию для направления.
pub async fn default_device(direction: StreamDirection) -> Result<DeviceInfo> {
    #[cfg(target_os = "linux")]
    return vibraudio_alsa::default_device(direction);
    #[cfg(target_os = "windows")]
    return vibraudio_wasapi::default_device(direction);
    #[cfg(target_arch = "wasm32")]
    return vibraudio_web::default_device(direction).await;
}

/// Список устройств направления (на ALSA и web пока только устройство по умолчанию).
pub async fn list_devices(direction: StreamDirection) -> Result<Vec<DeviceInfo>> {
    #[cfg(target_os = "linux")]
    return vibraudio_alsa::list_devices(direction);
    #[cfg(target_os = "windows")]
    return vibraudio_wasapi::list_devices(direction);
    #[cfg(target_arch = "wasm32")]
    return Ok(vec![vibraudio_web::default_device(direction).await?]);
}

pub async fn default_input() -> Result<DeviceInfo> {
    default_device(StreamDirection::Capture).await
}

pub async fn default_output() -> Result<DeviceInfo> {
    default_device(StreamDirection::Playback).await
}

/// Найти устройство по идентификатору (`"default"`/пусто — устройство по умолчанию).
/// Best-effort: любая ошибка опроса даёт `None`.
pub(crate) async fn find_device(direction: StreamDirection, id: &str) -> Option<DeviceInfo> {
    if id.is_empty() || id == "default" {
        return default_device(direction).await.ok();
    }
    list_devices(direction)
        .await
        .ok()?
        .into_iter()
        .find(|d| d.id == id)
}
