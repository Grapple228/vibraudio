use crate::backend::Backend;
use crate::sample::Sample;
use crate::{AudioConfig, Channels, Result};
use std::marker::PhantomData;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StreamDirection {
    Playback,
    Capture,
}

pub struct PcmDevice<B: Backend<S>, S>
where
    S: Sample,
{
    backend: B,
    _phantom: PhantomData<S>,
}

#[allow(unused)]
impl<B: Backend<S>, S: Sample> PcmDevice<B, S> {
    pub fn open(device_name: &str, direction: StreamDirection) -> Result<Self> {
        let backend = B::open(device_name, direction)?;
        Ok(PcmDevice {
            backend,
            _phantom: PhantomData,
        })
    }

    #[inline(always)]
    pub fn configure(&mut self, config: &AudioConfig) -> Result<()> {
        self.backend.configure(config)
    }

    #[inline(always)]
    pub fn write_frames(&mut self, buffer: &[S], channels: Channels) -> Result<usize> {
        self.backend.write_frames(buffer, channels)
    }

    #[inline(always)]
    pub fn read_frames(&self, buffer: &mut [S], channels: Channels) -> Result<usize> {
        self.backend.read_frames(buffer, channels)
    }

    #[inline(always)]
    pub fn reset(&mut self) -> Result<()> {
        self.backend.reset()
    }

    #[inline(always)]
    pub fn close(&mut self) -> Result<()> {
        self.backend.close()
    }
}

// ---------------------------------------------------------------------------
// Описание устройств и «предпочтительный стандарт» каналов.
// ---------------------------------------------------------------------------

/// Родной формат устройства (то, что ОС считает его основным режимом).
/// `channels` — реальное число каналов железа (может быть > 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NativeFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Для чего используется поток: от этого зависит выбор числа каналов.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ChannelProfile {
    /// Речь: на захвате всегда mono (дешевле кодировать и передавать).
    Voice,
    /// Музыка/приложение: стерео, если устройство его умеет.
    Music,
}

/// Единое правило выбора числа каналов для приложения. Основной код не должен
/// гадать: mono или stereo. Платформенный слой сам приводит формат устройства
/// к выбранному (ch-mix делает ОС/бэкенд), поэтому mono-голос с stereo-устройства
/// безопасен.
///
/// * Воспроизведение: у mono-устройства mono, иначе stereo.
/// * Захват, `Voice`: mono.
/// * Захват, `Music`: stereo, если у устройства 2+ канала, иначе mono.
pub const fn preferred_channels(
    direction: StreamDirection,
    native_channels: u16,
    profile: ChannelProfile,
) -> Channels {
    match (direction, profile) {
        (StreamDirection::Capture, ChannelProfile::Voice) => Channels::Mono,
        _ => {
            if native_channels >= 2 {
                Channels::Stereo
            } else {
                Channels::Mono
            }
        }
    }
}

/// Описание устройства ввода/вывода.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DeviceInfo {
    /// Стабильный идентификатор платформы (для выбора конкретного устройства).
    pub id: String,
    /// Человекочитаемое имя.
    pub name: String,
    pub direction: StreamDirection,
    /// Является ли устройством по умолчанию в момент опроса.
    pub is_default: bool,
    pub native: NativeFormat,
}

impl DeviceInfo {
    pub const fn preferred_channels(&self, profile: ChannelProfile) -> Channels {
        preferred_channels(self.direction, self.native.channels, profile)
    }
}

/// Итог запуска потока: что реально получено.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StreamInfo {
    pub sample_rate: u32,
    pub channels: Channels,
    /// Устройство, если оно известно (для `start_with` — `None`).
    pub device: Option<DeviceInfo>,
    /// `true`, если формат потока отличается от родного и конвертацию делает
    /// ОС/бэкенд (ресемплинг или смена числа каналов).
    pub converted: bool,
}

impl StreamInfo {
    pub fn new(sample_rate: u32, channels: Channels, device: Option<DeviceInfo>) -> Self {
        let converted = device.as_ref().is_some_and(|d| {
            d.native.sample_rate != sample_rate || d.native.channels != channels.as_u16()
        });
        Self {
            sample_rate,
            channels,
            device,
            converted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChannelProfile::*;
    use StreamDirection::*;

    #[test]
    fn playback_follows_device_channels() {
        assert_eq!(preferred_channels(Playback, 1, Voice), Channels::Mono);
        assert_eq!(preferred_channels(Playback, 2, Voice), Channels::Stereo);
        assert_eq!(preferred_channels(Playback, 6, Music), Channels::Stereo);
        assert_eq!(preferred_channels(Playback, 8, Voice), Channels::Stereo);
    }

    #[test]
    fn capture_voice_is_always_mono() {
        for n in [1u16, 2, 4, 8] {
            assert_eq!(preferred_channels(Capture, n, Voice), Channels::Mono);
        }
    }

    #[test]
    fn capture_music_uses_stereo_only_when_device_has_it() {
        assert_eq!(preferred_channels(Capture, 1, Music), Channels::Mono);
        assert_eq!(preferred_channels(Capture, 2, Music), Channels::Stereo);
        assert_eq!(preferred_channels(Capture, 0, Music), Channels::Mono);
    }

    #[test]
    fn stream_info_marks_conversion() {
        let dev = DeviceInfo {
            id: "x".into(),
            name: "Mic".into(),
            direction: Capture,
            is_default: true,
            native: NativeFormat {
                sample_rate: 44_100,
                channels: 2,
            },
        };
        assert!(StreamInfo::new(48_000, Channels::Mono, Some(dev.clone())).converted);
        assert!(StreamInfo::new(44_100, Channels::Mono, Some(dev.clone())).converted);
        assert!(!StreamInfo::new(44_100, Channels::Stereo, Some(dev)).converted);
        assert!(!StreamInfo::new(48_000, Channels::Mono, None).converted);
    }
}
