//! Echte live-transcriptie via de Mistral realtime websocket-API.
//!
//! Protocol (zie docs.mistral.ai, "transcribe in realtime"):
//!   server -> session.created
//!   client -> session.update { audio_format: pcm_s16le 16 kHz, language, context_bias }
//!   client -> input_audio.append { audio: base64 }   (herhaald)
//!   server -> transcription.text.delta { text }
//!   client -> input_audio.end
//!   server -> transcription.done

use crate::config::Config;
use base64::Engine as _;
use crossbeam_channel::{Receiver, TryRecvError};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

pub enum RtAudio {
    Pcm(Vec<u8>),
    End,
}

type Ws = WebSocket<MaybeTlsStream<std::net::TcpStream>>;

fn set_nonblocking(ws: &Ws, nb: bool) {
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => {
            let _ = s.set_nonblocking(nb);
        }
        MaybeTlsStream::NativeTls(s) => {
            let _ = s.get_ref().set_nonblocking(nb);
        }
        _ => {}
    }
}

fn is_would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
}

/// Draait tot de audio klaar is. `on_text` wordt aangeroepen met stukken tekst
/// (gebundeld per korte pauze zodat spraakcommando's herkend kunnen worden).
pub fn run(
    cfg: &Config,
    audio: Receiver<RtAudio>,
    mut on_text: impl FnMut(String),
    mut log: impl FnMut(String),
) -> Result<(), String> {
    let key = cfg.mistral_key.trim();
    if key.is_empty() {
        return Err("No Mistral API key entered".into());
    }
    let url = format!(
        "wss://api.mistral.ai/v1/audio/transcriptions/realtime?model={}",
        cfg.mistral_realtime_model.trim()
    );
    let mut req = url.into_client_request().map_err(|e| e.to_string())?;
    req.headers_mut()
        .insert("Authorization", format!("Bearer {key}").parse().map_err(|_| "invalid key")?);
    let (mut ws, _resp) = tungstenite::connect(req).map_err(|e| match e {
        tungstenite::Error::Http(r) => {
            let body = r.body().as_ref().map(|b| String::from_utf8_lossy(b).to_string()).unwrap_or_default();
            // Haal de JSON-melding uit het antwoord
            let detail = match (body.find('{'), body.rfind('}')) {
                (Some(a), Some(b)) if b > a => serde_json::from_str::<Value>(&body[a..=b])
                    .ok()
                    .and_then(|v| {
                        v.get("detail").or_else(|| v.pointer("/error/message")).or_else(|| v.get("message")).map(|d| {
                            d.as_str().map(String::from).unwrap_or_else(|| d.to_string())
                        })
                    })
                    .unwrap_or(body.trim().to_string()),
                _ => body.trim().to_string(),
            };
            if r.status().as_u16() == 401 {
                format!("Invalid API key (401): {detail}")
            } else {
                format!("Realtime connection refused ({}): {detail}", r.status())
            }
        }
        e => format!("Realtime connection failed: {e}"),
    })?;

    // Wacht op session.created. Niet-blocking, zodat de deadline ook echt werkt
    // (anders blokkeert ws.read() eindeloos als de server niets stuurt).
    set_nonblocking(&ws, true);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Instant::now() > deadline {
            return Err("No response from the realtime server".into());
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                match v.get("type").and_then(|t| t.as_str()) {
                    Some("session.created") => break,
                    Some("error") => return Err(format!("Realtime error: {}", v["error"])),
                    _ => {}
                }
            }
            Ok(_) => {}
            Err(e) if is_would_block(&e) => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(format!("Realtime error: {e}")),
        }
    }

    let mut session = json!({
        "audio_format": { "encoding": "pcm_s16le", "sample_rate": crate::audio::SAMPLE_RATE },
    });
    let lang = cfg.language.trim();
    if !lang.is_empty() {
        session["language"] = json!(lang);
    }
    let words = cfg.stt_context();
    if !words.is_empty() {
        session["context_bias"] = json!(words);
    }
    ws.send(Message::text(json!({ "type": "session.update", "session": session }).to_string()))
        .map_err(|e| e.to_string())?;

    let b64 = base64::engine::general_purpose::STANDARD;
    let mut pending = String::new();
    let mut last_delta = Instant::now();
    let mut ended = false;
    let mut end_deadline = Instant::now();

    let flush = |pending: &mut String, on_text: &mut dyn FnMut(String)| {
        let t = pending.trim().to_string();
        pending.clear();
        if !t.is_empty() {
            on_text(t);
        }
    };

    loop {
        // 1. Audio versturen
        if !ended {
            loop {
                match audio.try_recv() {
                    Ok(RtAudio::Pcm(pcm)) => {
                        let msg = json!({ "type": "input_audio.append", "audio": b64.encode(&pcm) });
                        if let Err(e) = ws.write(Message::text(msg.to_string())) {
                            if !is_would_block(&e) {
                                return Err(format!("Realtime error: {e}"));
                            }
                        }
                    }
                    Ok(RtAudio::End) | Err(TryRecvError::Disconnected) => {
                        // Bij een echte fout geen "ended" doen: anders wacht hij 15 s op een
                        // transcription.done die nooit komt en gaat de laatste tekst stil verloren.
                        // (WouldBlock is geen fout: tungstenite bewaart het frame en próóbeert het bij de flush opnieuw.)
                        if let Err(e) = ws.write(Message::text(json!({ "type": "input_audio.end" }).to_string())) {
                            if !is_would_block(&e) {
                                return Err(format!("Realtime error: {e}"));
                            }
                        }
                        ended = true;
                        end_deadline = Instant::now() + Duration::from_secs(15);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
        }
        if let Err(e) = ws.flush() {
            if !is_would_block(&e) {
                return Err(format!("Realtime error: {e}"));
            }
        }

        // 2. Antwoorden lezen
        let mut done = false;
        loop {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(&t).unwrap_or_default();
                    match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                        "transcription.text.delta" => {
                            if let Some(d) = v.get("text").and_then(|t| t.as_str()) {
                                pending.push_str(d);
                                last_delta = Instant::now();
                            }
                        }
                        "transcription.segment" => {
                            if let Some(d) = v.get("text").and_then(|t| t.as_str()) {
                                if !pending.is_empty() && !pending.ends_with(' ') {
                                    pending.push(' ');
                                }
                                pending.push_str(d);
                                last_delta = Instant::now();
                            }
                        }
                        "transcription.done" => {
                            done = true;
                            break;
                        }
                        "error" => {
                            let m = v.pointer("/error/message").map(|m| m.to_string()).unwrap_or_else(|| t.to_string());
                            return Err(format!("Realtime error: {m}"));
                        }
                        "session.updated" => log("Realtime session started".into()),
                        _ => {}
                    }
                }
                Ok(Message::Close(_)) => {
                    done = true;
                    break;
                }
                Ok(_) => {}
                Err(e) if is_would_block(&e) => break,
                Err(tungstenite::Error::ConnectionClosed) | Err(tungstenite::Error::AlreadyClosed) => {
                    done = true;
                    break;
                }
                Err(e) => return Err(format!("Realtime error: {e}")),
            }
        }

        // 3. Tekst doorgeven na een korte pauze in de stroom, of bij een zinseinde
        let sentence_end = pending.trim_end().ends_with(['.', '?', '!']);
        let idle = last_delta.elapsed() > Duration::from_millis(if sentence_end { 250 } else { 700 });
        if !pending.is_empty() && idle {
            flush(&mut pending, &mut on_text);
        }
        if done || (ended && Instant::now() > end_deadline) {
            flush(&mut pending, &mut on_text);
            let _ = ws.close(None);
            let _ = ws.flush();
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore]
    fn bad_key_is_reported() {
        let mut cfg = crate::config::Config::default();
        cfg.mistral_key = "ongeldig".into();
        let (_tx, rx) = crossbeam_channel::unbounded();
        let r = super::run(&cfg, rx, |_| {}, |_| {});
        println!("realtime: {r:?}");
        let m = crate::api::list_models("https://api.mistral.ai/v1", "ongeldig");
        println!("models: {m:?}");
        assert!(r.is_err() && m.is_err());
    }
}
