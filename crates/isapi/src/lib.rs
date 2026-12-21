//! Клієнт Hikvision ISAPI: канали, пошук і завантаження записів, події, PTZ.
//!
//! Фаза 6: автентифікація (Digest MD5/SHA-256, Basic), `deviceInfo`, список каналів,
//! пошук і завантаження записів. Фаза 9: потік подій (`alertStream`). Фаза 10: звук потоку.

mod audio;
pub mod auth;
mod client;
mod error;
mod events;
mod records;
mod xml;

pub use audio::StreamAudio;
pub use client::{Channels, Client, Config};
pub use error::IsapiError;
pub use events::{Alert, AlertParser, StreamItem};
pub use records::{
    Download, MAX_PAGES, PAGE_SIZE, RecTime, RecordType, Search, Segment, search_id, with_range,
};
pub use reqwest::Method;
pub use xml::DeviceInfo;

/// Тип каналу реєстратора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    /// Аналоговий вхід DVR.
    Analog,
    /// IP-камера, підключена до NVR чи гібридного DVR.
    Ip,
    /// Відомий лише з `Streaming/channels`.
    Unknown,
}

/// Канал реєстратора. Номер каналу збігається з номером у RTSP: `…/Channels/{id}01`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    pub id: u32,
    /// Назва камери, як її задано на реєстраторі.
    pub name: Option<String>,
    pub kind: ChannelKind,
    pub enabled: bool,
    /// Чи є сигнал: для IP — стан підключення камери, для аналогового — чи не «NO VIDEO».
    /// `None` — невідомо.
    pub online: Option<bool>,
}

impl Channel {
    /// Назва для показу: назва з реєстратора або «Канал N».
    pub fn label(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| hikview_core::trf!("Канал {}", "Channel {}", self.id))
    }
}

/// Замаскувати серійний номер: лише останні 4 символи.
pub fn mask_serial(serial: &str) -> String {
    let chars: Vec<char> = serial.chars().collect();
    if chars.len() <= 4 {
        return "*".repeat(chars.len());
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{}{tail}", "*".repeat(chars.len() - 4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_mask() {
        assert_eq!(mask_serial("ABCDEFGH1234"), "********1234");
        assert_eq!(mask_serial("ABC"), "***");
    }

    #[test]
    fn label() {
        let c = Channel {
            id: 3,
            name: None,
            kind: ChannelKind::Ip,
            enabled: true,
            online: None,
        };
        assert_eq!(c.label(), "Канал 3");
    }
}
