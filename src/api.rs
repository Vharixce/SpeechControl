//! HTTP-aanroepen naar Mistral / OpenAI (transcriptie, modellen, stemmen, spraak).

use crate::config::{Config, SttProvider, VisionProvider};
use base64::Engine as _;
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(180)))
            .build()
            .new_agent()
    })
}

fn check(mut resp: ureq::http::Response<ureq::Body>) -> Result<ureq::http::Response<ureq::Body>, String> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    let msg = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("message"))
                .or_else(|| v.get("detail"))
                .map(|m| if let Some(s) = m.as_str() { s.to_string() } else { m.to_string() })
        })
        .unwrap_or(body);
    Err(match status.as_u16() {
        401 => format!("Invalid API key (401): {msg}"),
        _ => format!("HTTP {status}: {msg}"),
    })
}

fn read_json(mut resp: ureq::http::Response<ureq::Body>) -> Result<Value, String> {
    let s = resp
        .body_mut()
        .with_config()
        .limit(200 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&s).map_err(|e| format!("Unexpected response: {e}"))
}

/// Transcribeer een WAV-bestand (16 kHz mono) met de ingestelde aanbieder.
/// Weigert het model de ingestelde taal, dan wordt het zonder taal (automatisch) opnieuw geprobeerd.
pub fn transcribe(cfg: &Config, wav: Vec<u8>) -> Result<String, String> {
    match transcribe_once(cfg, &wav, true) {
        Err(e) if !cfg.language.trim().is_empty() && e.to_lowercase().contains("language") => {
            transcribe_once(cfg, &wav, false)
        }
        r => r,
    }
}

fn transcribe_once(cfg: &Config, wav: &[u8], with_language: bool) -> Result<String, String> {
    let (base, key, model) = cfg.stt_endpoint();
    if key.is_empty() && cfg.stt_provider != SttProvider::Custom {
        return Err("No API key entered (Settings tab)".into());
    }
    let boundary = format!(
        "----SpeechControl{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    );
    let mut body: Vec<u8> = Vec::with_capacity(wav.len() + 2048);
    let mut field = |name: &str, value: &str| {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                .as_bytes(),
        );
    };
    field("model", &model);
    let lang = cfg.language.trim();
    if with_language && !lang.is_empty() {
        field("language", lang);
    }
    let words = cfg.context_list();
    if !words.is_empty() {
        match cfg.stt_provider {
            SttProvider::Mistral => {
                for w in &words {
                    field("context_bias", w);
                }
            }
            _ => field("prompt", &words.join(", ")),
        }
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let mut req = agent()
        .post(format!("{base}/audio/transcriptions"))
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"));
    if !key.is_empty() {
        req = req.header("Authorization", format!("Bearer {key}"));
    }
    let resp = req.send(&body[..]).map_err(|e| format!("Connection failed: {e}"))?;
    let v = read_json(check(resp)?)?;
    Ok(v.get("text").and_then(|t| t.as_str()).unwrap_or("").trim().to_string())
}

/// Stel een vraag over één of meer afbeeldingen (JPEG) aan het ingestelde vision-model.
/// Geeft het tekstantwoord terug.
pub fn vision(cfg: &Config, prompt: &str, images: &[Vec<u8>]) -> Result<String, String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let text_of = |v: &Value| -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Array(a) => a.iter().filter_map(|c| c.get("text").and_then(|t| t.as_str())).collect::<Vec<_>>().join(""),
            _ => String::new(),
        }
    };
    match cfg.vision_provider {
        VisionProvider::Mistral | VisionProvider::OpenAI => {
            let mistral = cfg.vision_provider == VisionProvider::Mistral;
            let (url, key, model) = if mistral {
                ("https://api.mistral.ai/v1/chat/completions", cfg.mistral_key.trim(), cfg.mistral_vision_model.trim())
            } else {
                ("https://api.openai.com/v1/chat/completions", cfg.openai_key.trim(), cfg.openai_vision_model.trim())
            };
            if key.is_empty() {
                return Err(format!("No {} API key entered", if mistral { "Mistral" } else { "OpenAI" }));
            }
            let mut content = vec![json!({ "type": "text", "text": prompt })];
            for img in images {
                let data = format!("data:image/jpeg;base64,{}", b64.encode(img));
                content.push(if mistral {
                    json!({ "type": "image_url", "image_url": data })
                } else {
                    json!({ "type": "image_url", "image_url": { "url": data, "detail": "high" } })
                });
            }
            let mut body = json!({
                "model": model,
                "messages": [{ "role": "user", "content": content }],
                "response_format": { "type": "json_object" },
            });
            if mistral {
                body["temperature"] = json!(0.0);
            }
            let resp = agent()
                .post(url)
                .header("Authorization", format!("Bearer {key}"))
                .send_json(&body)
                .map_err(|e| format!("Connection failed: {e}"))?;
            let v = read_json(check(resp)?)?;
            Ok(text_of(v.pointer("/choices/0/message/content").unwrap_or(&Value::Null)))
        }
        VisionProvider::Claude => {
            let key = cfg.claude_key.trim();
            if key.is_empty() {
                return Err("No Claude API key entered (AI click tab)".into());
            }
            let mut content: Vec<Value> = images
                .iter()
                .map(|img| {
                    json!({ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": b64.encode(img) } })
                })
                .collect();
            content.push(json!({ "type": "text", "text": prompt }));
            let body = json!({
                "model": cfg.claude_vision_model.trim(),
                "max_tokens": 600,
                "messages": [{ "role": "user", "content": content }],
            });
            let resp = agent()
                .post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .send_json(&body)
                .map_err(|e| format!("Connection failed: {e}"))?;
            let v = read_json(check(resp)?)?;
            Ok(text_of(v.get("content").unwrap_or(&Value::Null)))
        }
    }
}

/// Lijst met model-ID's van de aanbieder (handig om de juiste naam te vinden).
pub fn list_models(base: &str, key: &str) -> Result<Vec<String>, String> {
    let resp = agent()
        .get(format!("{base}/models"))
        .header("Authorization", format!("Bearer {key}"))
        .call()
        .map_err(|e| format!("Connection failed: {e}"))?;
    let v = read_json(check(resp)?)?;
    let mut ids: Vec<String> = v
        .get("data")
        .and_then(|d| d.as_array())
        .map(|a| a.iter().filter_map(|m| m.get("id")?.as_str().map(String::from)).collect())
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

#[derive(Clone, Debug)]
pub struct VoiceInfo {
    pub id: String,
    pub label: String,
}

/// Vooraf ingestelde Mistral-stemmen ophalen.
pub fn mistral_voices(key: &str) -> Result<Vec<VoiceInfo>, String> {
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..20 {
        let mut url = "https://api.mistral.ai/v2/audio/voices?page_size=100".to_string();
        if let Some(t) = &token {
            url.push_str(&format!("&page_token={t}"));
        }
        let resp = agent()
            .get(&url)
            .header("Authorization", format!("Bearer {key}"))
            .call()
            .map_err(|e| format!("Connection failed: {e}"))?;
        let v = read_json(check(resp)?)?;
        let items = v.get("data").or_else(|| v.get("items")).and_then(|d| d.as_array()).cloned().unwrap_or_default();
        for it in items {
            let id = it
                .get("slug")
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| it.get("id").and_then(|s| s.as_str()))
                .unwrap_or("")
                .to_string();
            if id.is_empty() {
                continue;
            }
            let name = it.get("name").and_then(|s| s.as_str()).unwrap_or("");
            let langs = it
                .get("languages")
                .and_then(|l| l.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            let kind = it.get("type").and_then(|s| s.as_str()).unwrap_or("");
            out.push(VoiceInfo { label: format!("{name} [{langs}] {kind}"), id });
        }
        token = v.get("next_page_token").and_then(|t| t.as_str()).map(String::from);
        if token.is_none() {
            break;
        }
    }
    Ok(out)
}

/// Mistral spraak (TTS). Geeft WAV-bytes terug.
pub fn mistral_speech(cfg: &Config, text: &str) -> Result<Vec<u8>, String> {
    let key = cfg.mistral_key.trim();
    if key.is_empty() {
        return Err("No Mistral API key entered".into());
    }
    let body = json!({
        "model": cfg.mistral_tts_model.trim(),
        "input": text,
        "voice_id": cfg.mistral_voice.trim(),
        "response_format": "wav",
    });
    // Geen "language" meesturen: Mistral weigert dat voor vaste stemmen
    // ("language is not supported for this model"); de stem bepaalt de taal.
    let resp = agent()
        .post("https://api.mistral.ai/v1/audio/speech")
        .header("Authorization", format!("Bearer {key}"))
        .send_json(&body)
        .map_err(|e| format!("Connection failed: {e}"))?;
    let v = read_json(check(resp)?)?;
    let b64 = v.get("audio_data").and_then(|a| a.as_str()).ok_or("No audio in response")?;
    base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| e.to_string())
}

/// OpenAI spraak (TTS). Geeft WAV-bytes terug.
pub fn openai_speech(cfg: &Config, text: &str) -> Result<Vec<u8>, String> {
    let key = cfg.openai_key.trim();
    if key.is_empty() {
        return Err("No OpenAI API key entered".into());
    }
    let body = json!({
        "model": cfg.openai_tts_model.trim(),
        "input": text,
        "voice": cfg.openai_voice.trim(),
        "response_format": "wav",
    });
    let mut resp = check(
        agent()
            .post("https://api.openai.com/v1/audio/speech")
            .header("Authorization", format!("Bearer {key}"))
            .send_json(&body)
            .map_err(|e| format!("Connection failed: {e}"))?,
    )?;
    resp.body_mut().with_config().limit(200 * 1024 * 1024).read_to_vec().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    /// Vereist een lokale testserver op poort 8765 (zie ontwikkelnotities).
    #[test]
    #[ignore]
    fn multipart_against_mock() {
        let mut cfg = crate::config::Config::default();
        cfg.stt_provider = crate::config::SttProvider::Custom;
        cfg.custom_base_url = "http://127.0.0.1:8765/v1".into();
        cfg.custom_key = "testkey".into();
        cfg.context_words = "Voxtral, SpeechControl".into();
        let wav = crate::audio::to_wav(&vec![0.1f32; 16000]);
        let text = super::transcribe(&cfg, wav).unwrap();
        println!("server zag: {text}");
        assert!(text.contains("model=whisper-1"));
    }

    #[test]
    #[ignore]
    fn windows_tts() {
        let mut t = tts::Tts::default().unwrap();
        let voices = t.voices().unwrap();
        println!("stemmen: {:?}", voices.iter().map(|v| format!("{} ({})", v.name(), v.language())).collect::<Vec<_>>());
        t.speak("Test", false).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        println!("spreekt: {:?}", t.is_speaking());
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
}

#[cfg(test)]
mod live_tests {
    /// Uses the real saved config (API key) – run manually.
    #[test]
    #[ignore]
    fn language_matrix() {
        let base = crate::config::Config::load();
        let dir = std::env::var("SPRAAK_TEST_DIR").unwrap();
        for file in ["nl.wav", "en.wav"] {
            let wav = std::fs::read(format!("{dir}/{file}")).unwrap();
            for model in ["voxtral-mini-latest", "voxtral-mini-transcribe-3", "voxtral-small-transcribe-3"] {
                for lang in ["", "nl", "en"] {
                    let mut c = base.clone();
                    c.stt_provider = crate::config::SttProvider::Mistral;
                    c.mistral_stt_model = model.into();
                    c.language = lang.into();
                    println!("{file} {model} lang='{lang}': {:?}", super::transcribe(&c, wav.clone()));
                }
            }
        }
        for lang in ["", "nl", "en"] {
            let mut c = base.clone();
            c.language = lang.into();
            let r = super::mistral_speech(&c, "Hallo, dit is een test.").map(|w| w.len());
            println!("tts {} voice {} lang='{lang}': {r:?}", c.mistral_tts_model, c.mistral_voice);
        }
        let ids = super::list_models("https://api.mistral.ai/v1", base.mistral_key.trim()).unwrap();
        println!("models: {:?}", ids.iter().filter(|m| m.contains("voxtral") || m.contains("pixtral") || m.contains("medium") || m.contains("large") || m.contains("small")).collect::<Vec<_>>());
    }
}
