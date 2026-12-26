//! Always listening: terwijl het programma niets doet, luistert het continu naar de wake-zin
//! (standaard "start speechcontrol") en start dan het dicteren, alsof je de sneltoets indrukt.
//! Elk spraaksegment gaat daarvoor naar de ingestelde spraakprovider (kost API-tegoed).

use crate::audio::{self, Recorder, SAMPLE_RATE};
use crate::commands::alternatives;
use crate::config::SttProvider;
use crate::engine::{Cmd, Shared};
use crate::{api, win};
use crossbeam_channel::Sender;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

const FRAME: usize = (SAMPLE_RATE as usize * 30) / 1000; // 30 ms
/// Pauze waarna een stuk spraak naar de herkenning gaat.
const PAUSE_MS: u32 = 700;

pub fn start(shared: Arc<Shared>, cmd_tx: Sender<Cmd>) {
    std::thread::spawn(move || run(shared, cmd_tx));
}

/// Staat de wake-zin in de herkende tekst? Hoofdletters, leestekens en spaties maken niet uit
/// ("start speech control" en "start speechcontrol" zijn allebei goed).
pub fn heard(text: &str, phrase: &str) -> bool {
    let compact = |s: &str| -> String { s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect() };
    let text = compact(text);
    alternatives(phrase).iter().any(|w| {
        let p = w.concat();
        !p.is_empty() && text.contains(&p)
    })
}

fn run(shared: Arc<Shared>, cmd_tx: Sender<Cmd>) {
    let mut rec: Option<Recorder> = None;
    let mut buf: Vec<f32> = Vec::new();
    let mut seg: Vec<f32> = Vec::new();
    let mut voice_frames = 0usize;
    let mut silence_ms = 0u32;
    let mut warned_no_key = false;
    loop {
        let cfg = shared.cfg.read().unwrap().clone();
        // Niet meeluisteren tijdens een opname, een AI-taak of als het programma zelf praat.
        // Elke lock in een eigen statement, zodat de guards tussendoor vrijkomen.
        let recording = shared.recording.load(Ordering::SeqCst);
        let has_job = shared.job.lock().unwrap().is_some();
        let jobs_running = shared.jobs.lock().unwrap().running;
        let muted = shared.mic_muted(&cfg);
        let busy = recording || has_job || jobs_running || muted;
        if !cfg.always_listening || busy {
            if rec.is_some() {
                rec = None;
                buf.clear();
                seg.clear();
                voice_frames = 0;
                silence_ms = 0;
            }
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        if rec.is_none() {
            let (_, key, _) = cfg.stt_endpoint();
            if key.is_empty() && cfg.stt_provider != SttProvider::Custom {
                if !warned_no_key {
                    shared.log("Always listening needs an API key (Settings tab)".into());
                    warned_no_key = true;
                }
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
            warned_no_key = false;
            match Recorder::start(&cfg.input_device) {
                Ok(r) => {
                    rec = Some(r);
                    shared.log(format!("Always listening for \"{}\"…", cfg.wake_phrase));
                }
                Err(e) => {
                    shared.log(format!("Always listening: {e}"));
                    std::thread::sleep(Duration::from_secs(10));
                    continue;
                }
            }
        }
        let new = rec.as_mut().unwrap().drain();
        if new.is_empty() {
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        buf.extend_from_slice(&new);
        let mut pos = 0;
        let mut started = false;
        while buf.len() - pos >= FRAME {
            let frame = &buf[pos..pos + FRAME];
            pos += FRAME;
            let voice = audio::rms(frame) > cfg.vad_threshold;
            if voice {
                voice_frames += 1;
                silence_ms = 0;
            } else {
                silence_ms = silence_ms.saturating_add(30);
            }
            seg.extend_from_slice(frame);
            if voice_frames == 0 && seg.len() > SAMPLE_RATE as usize / 2 {
                // Alleen stilte: bewaar de laatste 0,3 s als aanloop
                let keep = seg.len() - SAMPLE_RATE as usize * 3 / 10;
                seg.drain(..keep);
            }
            if voice_frames >= 6 && silence_ms >= PAUSE_MS {
                let segment = std::mem::take(&mut seg);
                voice_frames = 0;
                silence_ms = 0;
                match api::transcribe(&cfg, audio::to_wav(&segment)) {
                    Ok(text) => {
                        if heard(&text, &cfg.wake_phrase) && !shared.recording.load(Ordering::SeqCst) {
                            shared.log(format!("Heard \"{}\" – starting dictation", cfg.wake_phrase));
                            if cfg.beeps {
                                win::beep(880, 70);
                            }
                            started = true;
                            break;
                        }
                    }
                    Err(e) => shared.log(format!("Always listening: transcription failed: {e}")),
                }
            }
            // Niet eindeloos bufferen als iemand blijft doorpraten
            if seg.len() > SAMPLE_RATE as usize * 15 {
                seg.clear();
                voice_frames = 0;
            }
        }
        if started {
            // Eerst de eigen microfoon vrijgeven, dan pas het dicteren starten
            rec = None;
            buf.clear();
            seg.clear();
            let _ = cmd_tx.send(Cmd::Toggle);
            continue;
        }
        buf.drain(..pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_phrase_matching() {
        assert!(heard("Start SpeechControl.", "start speechcontrol"));
        assert!(heard("start speech control", "start speechcontrol"));
        assert!(heard("hello, start speechcontrol please", "start speechcontrol"));
        assert!(heard("start listening", "start speechcontrol, start listening"));
        assert!(!heard("start something else", "start speechcontrol"));
        assert!(!heard("speechcontrol", "start speechcontrol"));
        assert!(!heard("", "start speechcontrol"));
    }
}
