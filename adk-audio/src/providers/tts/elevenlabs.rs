//! ElevenLabs TTS provider.

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;
use serde::Deserialize;

use crate::error::{AudioError, AudioResult};
use crate::frame::AudioFrame;
use crate::providers::tts::CloudTtsConfig;
use crate::traits::{Emotion, TtsProvider, TtsRequest, Voice};

/// ElevenLabs TTS provider.
///
/// Uses the ElevenLabs v1 API for high-quality voice synthesis.
/// Configure via `ELEVENLABS_API_KEY` environment variable or builder.
///
/// The voices an ElevenLabs key can use depend on its account, so a new provider's catalog is
/// empty: set [`TtsRequest::voice`] to a voice id, or fill the catalog with
/// [`load_voices`](Self::load_voices). A request without a voice uses the catalog's first voice
/// and fails when the catalog is empty.
///
/// # Example
///
/// ```no_run
/// use adk_audio::{ElevenLabsTts, TtsProvider, TtsRequest};
///
/// # async fn run() -> adk_audio::AudioResult<()> {
/// let tts = ElevenLabsTts::from_env()?.load_voices().await?;
/// for voice in tts.voice_catalog() {
///     println!("{} {}", voice.id, voice.name);
/// }
/// let request = TtsRequest {
///     text: "Your invoice is paid.".into(),
///     voice: tts.voice_catalog()[0].id.clone(),
///     ..Default::default()
/// };
/// let frame = tts.synthesize(&request).await?;
/// # Ok(())
/// # }
/// ```
pub struct ElevenLabsTts {
    config: CloudTtsConfig,
    client: reqwest::Client,
    voices: Vec<Voice>,
}

impl ElevenLabsTts {
    /// Create from environment variable `ELEVENLABS_API_KEY`.
    pub fn from_env() -> AudioResult<Self> {
        let api_key = std::env::var("ELEVENLABS_API_KEY").map_err(|_| AudioError::Tts {
            provider: "elevenlabs".into(),
            message: "ELEVENLABS_API_KEY not set".into(),
        })?;
        Ok(Self::new(CloudTtsConfig::new(api_key)))
    }

    /// Create with explicit config.
    pub fn new(config: CloudTtsConfig) -> Self {
        Self { config, client: reqwest::Client::new(), voices: Vec::new() }
    }

    /// Fills the voice catalog with the voices of the key's account.
    ///
    /// # Errors
    ///
    /// Returns `AudioError::Tts` when the voices cannot be read, for example because the key is
    /// invalid.
    pub async fn load_voices(mut self) -> AudioResult<Self> {
        let failed = |message: String| AudioError::Tts { provider: "elevenlabs".into(), message };
        let url = format!("{}/v2/voices", self.base_url());
        let mut voices = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut request = self
                .client
                .get(&url)
                .header("xi-api-key", &self.config.api_key)
                .query(&[("page_size", "100")]);
            if let Some(token) = &page_token {
                request = request.query(&[("next_page_token", token)]);
            }
            let response = request.send().await.map_err(|e| failed(e.to_string()))?;
            if !response.status().is_success() {
                return Err(failed(format!("listing voices: HTTP {}", response.status())));
            }
            let page: VoicePage = response.json().await.map_err(|e| failed(e.to_string()))?;
            voices.extend(page.voices.into_iter().map(Voice::from));
            // A repeated token would list the same page forever.
            if !page.has_more
                || page.next_page_token.is_none()
                || page.next_page_token == page_token
            {
                break;
            }
            page_token = page.next_page_token;
        }
        self.voices = voices;
        Ok(self)
    }

    fn base_url(&self) -> &str {
        self.config.base_url.as_deref().unwrap_or("https://api.elevenlabs.io")
    }

    fn voice_id<'a>(&'a self, request: &'a TtsRequest) -> AudioResult<&'a str> {
        if !request.voice.is_empty() {
            return Ok(&request.voice);
        }
        self.voices.first().map(|voice| voice.id.as_str()).ok_or_else(|| AudioError::Tts {
            provider: "elevenlabs".into(),
            message: "no voice selected. Set `TtsRequest::voice` to a voice id from your \
                      ElevenLabs account, or call `ElevenLabsTts::load_voices` first"
                .into(),
        })
    }

    fn emotion_to_settings(&self, emotion: Option<&Emotion>) -> serde_json::Value {
        match emotion {
            Some(Emotion::Happy) => serde_json::json!({"stability": 0.4, "similarity_boost": 0.8}),
            Some(Emotion::Sad) => serde_json::json!({"stability": 0.7, "similarity_boost": 0.6}),
            Some(Emotion::Angry) => serde_json::json!({"stability": 0.3, "similarity_boost": 0.9}),
            Some(Emotion::Whisper) => {
                serde_json::json!({"stability": 0.9, "similarity_boost": 0.3})
            }
            Some(Emotion::Excited) => {
                serde_json::json!({"stability": 0.3, "similarity_boost": 0.8})
            }
            Some(Emotion::Calm) => serde_json::json!({"stability": 0.8, "similarity_boost": 0.5}),
            _ => serde_json::json!({"stability": 0.5, "similarity_boost": 0.75}),
        }
    }
}

/// One page of `GET /v2/voices`.
#[derive(Deserialize)]
struct VoicePage {
    voices: Vec<AccountVoice>,
    has_more: bool,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct AccountVoice {
    voice_id: String,
    name: Option<String>,
    labels: Option<std::collections::HashMap<String, String>>,
    verified_languages: Option<Vec<VerifiedLanguage>>,
}

#[derive(Deserialize)]
struct VerifiedLanguage {
    language: String,
}

impl From<AccountVoice> for Voice {
    fn from(voice: AccountVoice) -> Self {
        let mut labels = voice.labels.unwrap_or_default();
        let verified = voice.verified_languages.unwrap_or_default().into_iter().next();
        Self {
            name: voice.name.unwrap_or_else(|| voice.voice_id.clone()),
            id: voice.voice_id,
            // `und` is BCP-47 for an undetermined language.
            language: labels
                .remove("language")
                .or(verified.map(|verified| verified.language))
                .unwrap_or_else(|| "und".into()),
            gender: labels.remove("gender"),
        }
    }
}

#[async_trait]
impl TtsProvider for ElevenLabsTts {
    fn billing(&self) -> Option<crate::AudioBilling> {
        Some(crate::AudioBilling::new("elevenlabs", "eleven_multilingual_v2"))
    }

    async fn synthesize(&self, request: &TtsRequest) -> AudioResult<AudioFrame> {
        let voice_id = self.voice_id(request)?;
        let url =
            format!("{}/v1/text-to-speech/{voice_id}?output_format=pcm_24000", self.base_url());
        let voice_settings = self.emotion_to_settings(request.emotion.as_ref());

        let body = serde_json::json!({
            "text": request.text,
            "model_id": "eleven_multilingual_v2",
            "voice_settings": voice_settings,
        });

        let resp = self
            .client
            .post(&url)
            .header("xi-api-key", &self.config.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| AudioError::Tts {
                provider: "elevenlabs".into(),
                message: e.to_string(),
            })?;

        if !resp.status().is_success() {
            return Err(AudioError::Tts {
                provider: "elevenlabs".into(),
                message: format!("HTTP {}", resp.status()),
            });
        }

        let pcm = resp.bytes().await.map_err(|e| AudioError::Tts {
            provider: "elevenlabs".into(),
            message: e.to_string(),
        })?;

        Ok(AudioFrame::new(pcm, 24000, 1))
    }

    async fn synthesize_stream(
        &self,
        request: &TtsRequest,
    ) -> AudioResult<Pin<Box<dyn Stream<Item = AudioResult<AudioFrame>> + Send>>> {
        let voice_id = self.voice_id(request)?;
        let url = format!(
            "{}/v1/text-to-speech/{voice_id}/stream?output_format=pcm_24000",
            self.base_url()
        );
        let voice_settings = self.emotion_to_settings(request.emotion.as_ref());

        let body = serde_json::json!({
            "text": request.text,
            "model_id": "eleven_multilingual_v2",
            "voice_settings": voice_settings,
        });

        let resp = self
            .client
            .post(&url)
            .header("xi-api-key", &self.config.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| AudioError::Tts {
                provider: "elevenlabs".into(),
                message: e.to_string(),
            })?;

        if !resp.status().is_success() {
            return Err(AudioError::Tts {
                provider: "elevenlabs".into(),
                message: format!("HTTP {}", resp.status()),
            });
        }

        let stream = async_stream::stream! {
            use futures::StreamExt;
            let mut byte_stream = resp.bytes_stream();
            while let Some(chunk) = byte_stream.next().await {
                match chunk {
                    Ok(data) => {
                        if data.len() >= 2 {
                            yield Ok(AudioFrame::new(data, 24000, 1));
                        }
                    }
                    Err(e) => {
                        yield Err(AudioError::Tts { provider: "elevenlabs".into(), message: e.to_string() });
                    }
                }
            }
        };

        Ok(Box::pin(stream))
    }

    fn voice_catalog(&self) -> &[Voice] {
        &self.voices
    }
}
