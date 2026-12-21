//! Звук потоку за налаштуваннями реєстратора (Фаза 10.2).

use serde::Deserialize;

use crate::IsapiError;
use crate::client::Client;
use crate::xml::parse;

/// Звук потоку за налаштуваннями реєстратора (`Streaming/channels/N0x`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamAudio {
    pub enabled: bool,
    /// `audioCompressionType`: `G.711ulaw`, `G.711alaw`, `G.726`, `AAC`…
    pub codec: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamingChannelXml {
    #[serde(rename = "Audio")]
    audio: Option<AudioXml>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AudioXml {
    enabled: Option<String>,
    audio_compression_type: Option<String>,
}

impl StreamAudio {
    /// Розібрати `StreamingChannel`; без елемента `Audio` — `None` (звуку в потоці немає).
    pub fn parse(text: &str) -> Option<Self> {
        let x: StreamingChannelXml = parse(text).ok()?;
        let a = x.audio?;
        Some(Self {
            enabled: a
                .enabled
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true")),
            codec: a
                .audio_compression_type
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
        })
    }
}

impl Client {
    /// Звук потоку `stream` (`101` — основний потік каналу 1, `102` — додатковий).
    /// Потік без звуку в налаштуваннях — `Ok(None)`.
    pub fn stream_audio(&self, stream: u32) -> Result<Option<StreamAudio>, IsapiError> {
        let text = self.text(&format!("/ISAPI/Streaming/channels/{stream}"))?;
        Ok(StreamAudio::parse(&text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_audio_parse() {
        let x = r#"<StreamingChannel version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema"><id>101</id><Video><enabled>true</enabled></Video><Audio><enabled>true</enabled><audioInputChannelID>1</audioInputChannelID><audioCompressionType>G.711ulaw</audioCompressionType></Audio></StreamingChannel>"#;
        assert_eq!(
            StreamAudio::parse(x),
            Some(StreamAudio {
                enabled: true,
                codec: Some("G.711ulaw".into())
            })
        );
        let off = x.replace("<Audio><enabled>true", "<Audio><enabled>false");
        assert!(!StreamAudio::parse(&off).unwrap().enabled);
        assert_eq!(
            StreamAudio::parse("<StreamingChannel><id>101</id></StreamingChannel>"),
            None
        );
    }
}
