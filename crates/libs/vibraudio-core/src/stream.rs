use crate::Channels;

#[derive(Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StreamConfig {
    pub sample_rate: u32,
    pub channels: Channels,
}
