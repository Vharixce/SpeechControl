//! Always listening: terwijl het programma niets doet, luistert het continu naar de wake-zin
//! (standaard "start voice control") en start dan het dicteren, alsof je de sneltoets indrukt.
//! Elk spraaksegment gaat daarvoor naar de ingestelde spraakprovider (kost API-tegoed).

use crate::audio::{self, Recorder, SAMPLE_RATE};
use crate::commands::{alternatives, tokenize};
use crate::config::{Config, SttProvider};
use crate::engine::{Cmd, Shared};
use crate::{api, win};
use crossbeam_channel::Sender;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const FRAME: usize = (SAMPLE_RATE as usize * 30) / 1000; // 30 ms
/// Pauze waarna een stuk spraak naar de herkenning gaat.
const PAUSE_MS: u32 = 700;

pub fn start(shared: Arc<Shared>, cmd_tx: Sender<Cmd>) {
    std::thread::spawn(move || run(shared, cmd_tx));
}

/// Staat de wake-zin in de herkende tekst? Hoofdletters en leestekens maken niet uit
/// ("start voice control" en "start voicecontrol" zijn allebei goed), maar de zin moet
/// op een woordgrens beginnen (na eventueel een vulwoord zoals "hey"): "restart voicecontrol"
/// of "I start Voice Control now" mogen dus geen vals alarm geven. Bij de standaardzin
/// werkt "hey voice control" als ingebouwde extra variant mee; een zelf ingestelde
/// wake-zin blijft exact zoals ingesteld.
pub fn heard(text: &str, phrase: &str) -> bool {
    let compact = |s: &str| -> String { s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect() };
    let tokens: Vec<String> = tokenize(text).into_iter().map(|t| compact(&t.2)).filter(|t| !t.is_empty()).collect();
    let lead: &[&str] = &["hey", "okay", "ok", "hello", "hoi", "hallo", "computer", "please", "alsjeblieft"];
    let mut lead_run = 0;
    while lead_run < tokens.len() && lead.contains(&tokens[lead_run].as_str()) {
        lead_run += 1;
    }
    let mut patterns: Vec<String> = alternatives(phrase).iter().map(|w| w.concat()).collect();
    if crate::branding::is_standard_wake_phrase(phrase) {
        patterns.push(compact(crate::branding::HEY_WAKE_PHRASE));
    }
    patterns.iter().any(|p| {
        if p.is_empty() {
            return false;
        }
        // Probeer elke start binnen de voorste vulwoorden: de wake-zin mag zelf ook met zo'n
        // woord beginnen ("hello computer" als wake-zin moet werken). Starts midden in de zin
        // proberen we bewust niet (geen vals alarm bij "I start Voice Control now").
        for start in 0..=lead_run {
            let mut acc = String::new();
            for t in &tokens[start..] {
                acc.push_str(t);
                if acc == *p {
                    return true;
                }
                if acc.len() >= p.len() {
                    break;
                }
            }
        }
        false
    })
}

fn run(shared: Arc<Shared>, cmd_tx: Sender<Cmd>) {
    let mut rec: Option<Recorder> = None;
    let mut buf: Vec<f32> = Vec::new();
    let mut seg: Vec<f32> = Vec::new();
    let mut voice_frames = 0usize;
    let mut silence_ms = 0u32;
    let mut warned_no_key = false;
    // De configuratie hooguit twee keer per seconde verversen in plaats van bij elke
    // loop-iteratie (ruim 30x/s) de hele Config te klonen; een instellingenwijziging is
    // zo binnen een halve seconde merkbaar.
    let mut cfg: Option<Config> = None;
    let mut cfg_at = Instant::now();
    loop {
        if cfg.is_none() || cfg_at.elapsed() >= Duration::from_millis(500) {
            let c = shared.cfg.read().unwrap();
            cfg = (c.always_listening || rec.is_some()).then(|| c.clone());
            cfg_at = Instant::now();
        }
        let Some(cfg) = cfg.as_ref() else {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        };
        // Niet meeluisteren tijdens een opname, een AI-taak of als het programma zelf praat.
        // Elke lock in een eigen statement, zodat de guards tussendoor vrijkomen.
        let recording = shared.recording.load(Ordering::SeqCst);
        let has_job = shared.job.lock().unwrap().is_some();
        let jobs_running = shared.jobs.lock().unwrap().running;
        let muted = shared.mic_muted(cfg);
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
                match api::transcribe(cfg, audio::to_wav(&segment)) {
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
        assert!(heard("Start Voice Control.", crate::branding::DEFAULT_WAKE_PHRASE));
        assert!(heard("start voicecontrol", crate::branding::DEFAULT_WAKE_PHRASE), "the compact spoken variant keeps working");
        assert!(heard("Start VoiceControl.", crate::branding::DEFAULT_WAKE_PHRASE));
        assert!(heard("hello, start voicecontrol please", "start voicecontrol"));
        assert!(heard("hey start voicecontrol", "start voicecontrol"));
        assert!(heard("start listening", "start voicecontrol, start listening"));
        // "hey voice control" werkt als ingebouwde variant naast de standaardzin
        assert!(heard("hey voice control", crate::branding::DEFAULT_WAKE_PHRASE));
        assert!(heard("Hey VoiceControl!", crate::branding::DEFAULT_WAKE_PHRASE));
        assert!(heard("okay, hey voice control", crate::branding::DEFAULT_WAKE_PHRASE));
        // Ook de standaardzinnen van vóór de hernoeming krijgen de hey-variant (tot de migratie)
        assert!(heard("hey voice control", crate::branding::PREVIOUS_WAKE_PHRASE));
        assert!(heard("hey voice control", crate::branding::LEGACY_WAKE_PHRASE));
        assert!(!heard("hey voice control", "start listening"), "een eigen wake-zin blijft ongemoeid");
        assert!(!heard("voice control", crate::branding::DEFAULT_WAKE_PHRASE), "alleen de productnaam wekt niet");
        assert!(!heard("I hey voice control now", crate::branding::DEFAULT_WAKE_PHRASE));
        // De oude productnaam wekt na de hernoeming niet meer
        assert!(!heard("start speech control", crate::branding::DEFAULT_WAKE_PHRASE));
        assert!(!heard("hey speech control", crate::branding::DEFAULT_WAKE_PHRASE));
        // De wake-zin mag zelf met een vulwoord beginnen
        assert!(heard("hello computer", "hello computer"));
        assert!(heard("computer, start voicecontrol", "start voicecontrol"));
        assert!(!heard("start something else", "start voicecontrol"));
        assert!(!heard("voicecontrol", "start voicecontrol"));
        assert!(!heard("", "start voicecontrol"));
        // Geen vals alarm midden in een zin of aan een woord vastgeplakt.
        assert!(!heard("restart voicecontrol", "start voicecontrol"));
        assert!(!heard("I start Voice Control now", "start voicecontrol"));
        assert!(!heard("I start listening to music", "start voicecontrol, start listening"));
    }
}
