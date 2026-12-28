//! Instellingen: worden als JSON opgeslagen in %APPDATA%\SpeechControl\config.json

use crate::branding::{DEFAULT_STOP_WORD, DEFAULT_WAKE_PHRASE, LEGACY_WAKE_PHRASE, PREVIOUS_STOP_WORD, PREVIOUS_WAKE_PHRASE};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Zo zet je de schrijfmodus uit: die blijft aan staan tot je dit zegt.
pub const STOP_TYPING: &str = "stop typing, stop met typen";

/// Deze zinnen stoppen de agent meteen, ook tijdens een vraag of een volle wachtrij.
/// Beide productnamen blijven geldig, zodat een stop na een hernoeming nooit mist.
pub const STOP_AGENT: &str = "stop task, stop the task, stop agent, stop the agent, stop de taak, stop de agent, stop speech control, stop speechcontrol, stop voice control, stop voicecontrol, stop chat";

/// Hoeveel de AI hardop zegt.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum TalkLevel {
    Off,
    /// Alleen vragen, problemen en resultaten.
    Important,
    /// Ook zijn gedachten bij elke stap.
    All,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum SttProvider {
    Mistral,
    /// Elke OpenAI-compatibele server (bijv. een lokale Whisper-server).
    Custom,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Opnemen, en pas na het stoppen in één keer transcriberen (meest nauwkeurig).
    Batch,
    /// Elke keer dat je even pauzeert wordt dat stuk getranscribeerd en getypt.
    LivePause,
    /// Echte live-transcriptie via de Mistral realtime API (websocket).
    Realtime,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum InsertMethod {
    /// Tekst wordt als toetsaanslagen getypt.
    Type,
    /// Tekst wordt via het klembord geplakt (Ctrl+V); sneller bij lange teksten.
    Paste,
}

/// Hoe commando's herkend worden in tekst die niet met het commando- of schrijfwoord begint.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum CommandDetection {
    /// Alles is een commando, behalve wat na het schrijfwoord komt (zie plan.rs).
    Commands,
    /// Alles is een gesprek in Chat; alleen stopzinnen voeren nog een actie uit.
    Conversation,
    /// Alleen na het commandowoord; de rest is altijd tekst.
    Explicit,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum InsertTarget {
    /// In het tekstveld onder de muis: daar wordt eerst op geklikt.
    UnderMouse,
    /// In het venster dat als laatste actief was (waar de cursor al stond).
    LastWindow,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum TtsProvider {
    /// Ingebouwde Windows-stemmen: gratis en offline.
    Windows,
    Mistral,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum VisionProvider {
    Mistral,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "type")]
pub enum Step {
    /// Toetscombinatie(s), bijv. "ctrl+shift+s" of "ctrl+a, ctrl+c".
    Keys { keys: String },
    /// Typ een vaste tekst.
    Type { text: String },
    /// Klik op een vaste schermpositie (fysieke pixels).
    Click { x: i32, y: i32, button: MouseButton, double: bool },
    /// Maak een screenshot, zoek het voorbeeldplaatje en klik erop.
    ClickImage {
        path: String,
        /// Minimale overeenkomst 0.0 - 1.0
        threshold: f32,
        button: MouseButton,
        double: bool,
        /// Blijf maximaal zo lang zoeken (ms) tot het plaatje verschijnt. 0 = één keer proberen.
        timeout_ms: u32,
    },
    /// Wacht een aantal milliseconden.
    Wait { ms: u32 },
    /// Screenshot -> AI zoekt het beschreven element -> klik -> (optioneel) controleren.
    AiClick { instruction: String, button: MouseButton, double: bool },
}

impl Step {
    pub fn label(&self) -> &'static str {
        match self {
            Step::Keys { .. } => "Keys",
            Step::Type { .. } => "Type text",
            Step::Click { .. } => "Click position",
            Step::ClickImage { .. } => "Click image",
            Step::Wait { .. } => "Wait",
            Step::AiClick { .. } => "AI click",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct VoiceCommand {
    pub enabled: bool,
    /// Het woord / de zin die je zegt.
    pub phrase: String,
    pub steps: Vec<Step>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    // --- Spraak naar tekst ---
    pub stt_provider: SttProvider,
    pub mistral_key: String,
    pub custom_key: String,
    pub custom_base_url: String,
    pub mistral_stt_model: String,
    pub mistral_realtime_model: String,
    pub custom_stt_model: String,
    /// Taalcode zoals "nl" of "en". Leeg = automatisch herkennen.
    pub language: String,
    /// Woorden/namen die vaak verkeerd verstaan worden, gescheiden door komma's.
    pub context_words: String,
    pub mode: Mode,
    /// After recording: duidelijke opdrachten tijdens de opname meteen uitvoeren (extra STT-requests).
    pub batch_live_commands: bool,

    // --- Bediening ---
    pub hotkey_dictate: String,
    /// true: ingedrukt houden om te praten. false: één keer drukken = start/stop.
    pub push_to_talk: bool,
    pub hotkey_read: String,
    pub beeps: bool,
    pub always_on_top: bool,
    /// Continu luisteren naar de wake-zin (bijv. "start voice control") en dan starten met dicteren.
    pub always_listening: bool,
    /// De zin die het dicteren start als `always_listening` aan staat (komma-gescheiden alternatieven).
    pub wake_phrase: String,
    /// Voice Control automatisch starten als Windows start (zodat de wake-zin altijd werkt).
    pub start_with_windows: bool,
    /// Controleer bij het opstarten en daarna periodiek de nieuwste GitHub-release.
    pub auto_update_check: bool,
    /// Download een nieuwe release automatisch; installeren vraagt nog steeds om een klik.
    pub auto_update_download: bool,

    // --- Audio ---
    pub input_device: String,
    /// Stop vanzelf na zoveel seconden stilte (0 = uit).
    pub auto_stop_silence_s: f32,
    /// Live per pauze: na hoeveel ms stilte wordt een stuk verstuurd.
    pub pause_ms: u32,
    /// Volumedrempel (RMS) waarboven geluid als spraak telt.
    pub vad_threshold: f32,

    // --- Invoegen & commando's ---
    pub insert_method: InsertMethod,
    pub insert_target: InsertTarget,
    pub trailing_space: bool,
    /// Zeg dit woord om op Enter (of `send_keys`) te drukken.
    pub send_word: String,
    pub send_keys: String,
    /// Zeg dit woord om het dicteren te stoppen.
    pub stop_word: String,
    /// Hierna volgt altijd een commando (komma-gescheiden alternatieven).
    pub command_words: String,
    /// Hierna volgt altijd letterlijke tekst, tot het volgende commandowoord.
    pub write_words: String,
    pub command_detection: CommandDetection,
    /// Een onbekend commando (na het commandowoord) door de agent laten uitvoeren.
    pub unknown_command_to_agent: bool,
    pub commands: Vec<VoiceCommand>,

    // --- Voorlezen ---
    pub tts_provider: TtsProvider,
    pub windows_voice: String,
    pub tts_rate: f32,
    pub mistral_tts_model: String,
    pub mistral_voice: String,

    // --- AI click (screenshot + vision model) ---
    /// Woorden waarna je zegt waarop geklikt moet worden, bijv. "click on, klik op".
    pub ai_click_words: String,
    pub vision_provider: VisionProvider,
    pub mistral_vision_model: String,
    /// Na het klikken een tweede screenshot maken en laten controleren.
    pub ai_verify: bool,
    /// Bij een mislukte controle nog één keer proberen.
    pub ai_retry: bool,
    /// Snel Mistral-model: voor het controleren van klikken, en voor alles als `fast_mode` aan staat.
    pub mistral_fast_model: String,
    /// Model dat gesproken zinnen omzet in opdrachten (alleen tekst, geen screenshots).
    pub mistral_command_model: String,
    /// Alleen het snelle model gebruiken (sneller, ruimere limiet, iets minder precies).
    pub fast_mode: bool,

    // --- Agent (zoals Skydive: spraaktaak -> meerdere stappen op het scherm) ---
    /// Sneltoets: ingedrukt houden of drukken, taak inspreken, de agent voert hem uit.
    pub hotkey_agent: String,
    /// Woorden aan het begin van een zin die de rest als agent-taak behandelen.
    pub agent_words: String,
    pub agent_max_steps: u32,
    /// Zo lang (in seconden) mag het zoeken naar een element op het scherm duren; daarna geeft de agent het op.
    pub find_timeout_s: u32,
    /// Vraag toestemming voor versturen/verwijderen/kopen.
    pub agent_confirm: bool,
    /// Oud (t/m versie 3): resultaat voorlezen. Vervangen door `talk`; alleen nog voor `migrate`.
    pub agent_speak: bool,
    /// Hoeveel de AI hardop tegen je praat tijdens AI-klikken en agent-taken.
    pub talk: TalkLevel,
    /// Herhaal de taak hardop voordat de agent begint.
    pub agent_repeat: bool,
    /// ... en wacht op "ja" voordat hij echt begint.
    pub agent_confirm_start: bool,
    /// De AI mag vragen stellen als iets onduidelijk of niet te vinden is.
    pub agent_ask: bool,
    /// Negeer de microfoon terwijl de AI praat (anders hoort hij zichzelf via de speakers).
    pub mute_while_talking: bool,
    /// Laat dicteer- en antwoordopnames de AI onderbreken; bedoeld voor een headset.
    pub dictation_barge_in: bool,
    /// Klein statusvenster op het scherm (bezig / wacht op jou / klaar).
    pub status_panel: bool,
    /// Laat het statusvenster klein staan ("Ready") als er niets loopt.
    pub status_always: bool,

    // --- Gewoon chatten (geen schermacties) ---
    pub chat_model: String,
    /// Zoek eerst informatie op het web en voeg bronnen toe.
    pub chat_web: bool,
    /// Lees chatantwoorden hardop voor.
    pub chat_speak: bool,
    /// Laat het intentmodel informatieve dicteervragen beantwoorden in Chat in plaats van met pc-acties.
    pub chat_questions: bool,
    /// Blijf ook na chatberichten naar een vervolgantwoord luisteren.
    pub chat_continuous: bool,
    /// Stuur een spraakbericht automatisch na zoveel seconden stilte.
    pub chat_silence_s: f32,
    /// Bewaar de chatgeschiedenis lokaal op deze pc.
    pub save_chat_history: bool,

    // --- Screenshot-geschiedenis ---
    /// Screenshots permanent op schijf bewaren (anders alleen in het geheugen).
    pub save_screenshots: bool,

    // --- Detectie ---
    /// Naast Windows-elementen ook tekst (OCR) en iconen (beeldanalyse) op het scherm zoeken.
    pub screen_ocr: bool,
    /// Laat de gevonden vakken live over het scherm zien.
    pub live_boxes: bool,

    /// Voor het automatisch bijwerken van oude instellingen (ontbreekt in oude bestanden -> 0).
    #[serde(default)]
    pub config_version: u32,
}

const CONFIG_VERSION: u32 = 7;

impl Default for Config {
    fn default() -> Self {
        Self {
            stt_provider: SttProvider::Mistral,
            mistral_key: String::new(),
            custom_key: String::new(),
            custom_base_url: "http://localhost:8000/v1".into(),
            mistral_stt_model: "voxtral-small-transcribe-3".into(),
            mistral_realtime_model: "voxtral-mini-transcribe-realtime-3".into(),
            custom_stt_model: "whisper-1".into(),
            language: String::new(),
            context_words: String::new(),
            mode: Mode::LivePause,
            batch_live_commands: true,
            hotkey_dictate: "ctrl+alt+h".into(),
            push_to_talk: false,
            hotkey_read: "ctrl+alt+j".into(),
            beeps: true,
            always_on_top: false,
            always_listening: false,
            wake_phrase: DEFAULT_WAKE_PHRASE.into(),
            start_with_windows: false,
            auto_update_check: true,
            auto_update_download: true,
            input_device: String::new(),
            auto_stop_silence_s: 15.0,
            pause_ms: 1500,
            vad_threshold: 0.012,
            insert_method: InsertMethod::Type,
            insert_target: InsertTarget::UnderMouse,
            trailing_space: false,
            send_word: "send".into(),
            send_keys: "enter".into(),
            stop_word: DEFAULT_STOP_WORD.into(),
            command_words: "command, commando".into(),
            write_words: "type".into(),
            command_detection: CommandDetection::Commands,
            unknown_command_to_agent: true,
            commands: vec![
                VoiceCommand {
                    enabled: true,
                    phrase: "new line".into(),
                    steps: vec![Step::Keys { keys: "shift+enter".into() }],
                },
                VoiceCommand {
                    enabled: true,
                    phrase: "select everything".into(),
                    steps: vec![Step::Keys { keys: "ctrl+a".into() }],
                },
                VoiceCommand {
                    enabled: true,
                    phrase: "backspace".into(),
                    steps: vec![Step::Keys { keys: "backspace".into() }],
                },
            ],
            tts_provider: TtsProvider::Windows,
            windows_voice: String::new(),
            tts_rate: 1.0,
            mistral_tts_model: "voxtral-mini-tts-3-0".into(),
            mistral_voice: "voice_3145".into(),
            ai_click_words: "click on, klik op".into(),
            vision_provider: VisionProvider::Mistral,
            mistral_vision_model: "mistral-large-latest".into(),
            ai_verify: true,
            ai_retry: true,
            // Getest 2026-12-25: mistral-5-flash koos 14/14 vakken goed in ~1,3 s (large: 14/14 in ~3,7 s,
            // small en medium 11/14) en controleerde klikken 4/4 goed; ruimere limiet dan large (41 tegen 18 per minuut).
            mistral_fast_model: "mistral-5-flash".into(),
            // Getest 2026-12-25 met zinnen uit het logboek: nano 40/40 in ~0,6 s, flash 38/40 in ~1,1 s, small 30/40.
            mistral_command_model: "mistral-5-nano".into(),
            fast_mode: true,
            hotkey_agent: "ctrl+alt+k".into(),
            agent_words: "hey computer, hé computer, hee computer".into(),
            agent_max_steps: 15,
            find_timeout_s: 10,
            agent_confirm: true,
            agent_speak: true,
            talk: TalkLevel::All,
            agent_repeat: true,
            agent_confirm_start: false,
            agent_ask: true,
            mute_while_talking: true,
            dictation_barge_in: true,
            status_panel: true,
            status_always: true,
            chat_model: "mistral-5-flash".into(),
            chat_web: false,
            chat_speak: true,
            chat_questions: true,
            chat_continuous: false,
            chat_silence_s: 1.2,
            save_chat_history: true,
            save_screenshots: true,
            screen_ocr: true,
            live_boxes: false,
            config_version: CONFIG_VERSION,
        }
    }
}

pub fn app_dir() -> PathBuf {
    let base = std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
    let dir = base.join("SpeechControl");
    // Het programma heette eerst SpraakTool en daarna ScreenControl: neem de oude instellingen/plaatjes mee.
    for oldname in ["ScreenControl", "SpraakTool"] {
        let old = base.join(oldname);
        if !dir.exists() && old.exists() {
            let _ = std::fs::rename(&old, &dir);
        }
    }
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn templates_dir() -> PathBuf {
    let dir = app_dir().join("images");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn config_path() -> PathBuf {
    app_dir().join("config.json")
}

/// Oude configwaarden die anders het hele bestand onleesbaar maken, omzetten naar hun
/// moderne equivalente voordat serde eroverheen loopt. Zo verliest niemand zijn instellingen.
fn modernize_json(v: &mut serde_json::Value) {
    let Some(obj) = v.as_object_mut() else { return };
    // Oude bestanden kunnen providers noemen die er niet meer zijn (OpenAI/Claude);
    // die zet je om naar Mistral.
    for key in ["stt_provider", "tts_provider", "vision_provider"] {
        let old = obj.get(key).and_then(|v| v.as_str()).unwrap_or("");
        if matches!(old, "OpenAI" | "Claude") {
            obj.insert(key.to_string(), serde_json::Value::String("Mistral".into()));
        }
    }
    // De verwijderde herkenningsstanden Phrases/Ai mappen naar "Always text" (Explicit);
    // zonder dit zou serde het hele bestand verwerpen en verliest men alle instellingen.
    let mode = obj.get("command_detection").and_then(|v| v.as_str()).unwrap_or("");
    if matches!(mode, "Phrases" | "Ai") {
        obj.insert("command_detection".to_string(), serde_json::Value::String("Explicit".into()));
    }
}

impl Config {
    pub fn load() -> Self {
        match std::fs::read_to_string(config_path()) {
            Ok(s) => {
                let mut v: serde_json::Value = serde_json::from_str(&s).unwrap_or(serde_json::Value::Null);
                modernize_json(&mut v);
                let mut c: Config = serde_json::from_value(v).unwrap_or_default();
                c.migrate();
                c
            }
            Err(_) => Self::default(),
        }
    }

    fn migrate(&mut self) {
        if self.config_version < 2 {
            // Getest: het "small"-model herkent Nederlands veel beter dan "mini".
            if self.mistral_stt_model == "voxtral-mini-latest" {
                self.mistral_stt_model = "voxtral-small-transcribe-3".into();
            }
            if self.ai_click_words.is_empty() {
                self.ai_click_words = "click on, klik op".into();
            }
        }
        if self.config_version < 3 && self.mistral_vision_model == "mistral-medium-latest" {
            // Getest: "large" kiest veel beter het juiste vak uit een lange lijst (11/11 tegen 7/11).
            self.mistral_vision_model = "mistral-large-latest".into();
        }
        if self.config_version < 4 && !self.agent_speak {
            self.talk = TalkLevel::Off;
        }
        if self.config_version < 5 && self.command_detection != CommandDetection::Explicit {
            // De oude standen typten alles wat ze niet als commando kenden ("press enter", "open Discord").
            self.command_detection = CommandDetection::Commands;
        }
        if self.config_version < 6 && self.wake_phrase.trim().eq_ignore_ascii_case(LEGACY_WAKE_PHRASE) {
            self.wake_phrase = DEFAULT_WAKE_PHRASE.into();
        }
        if self.config_version < 7 {
            // Hernoemd van Speech Control naar Voice Control: de oude standaard wake-zin en
            // het oude standaard stopwoord migreren mee; zelf ingestelde zinnen blijven ongemoeid.
            if self.wake_phrase.trim().eq_ignore_ascii_case(PREVIOUS_WAKE_PHRASE) {
                self.wake_phrase = DEFAULT_WAKE_PHRASE.into();
            }
            if self.stop_word.trim().eq_ignore_ascii_case(PREVIOUS_STOP_WORD) {
                self.stop_word = DEFAULT_STOP_WORD.into();
            }
        }
        // Paden naar voorbeeldplaatjes uit de tijd dat de map nog SpraakTool/ScreenControl heette.
        for c in &mut self.commands {
            for st in &mut c.steps {
                if let Step::ClickImage { path, .. } = st {
                    for oldname in ["\\SpraakTool\\", "\\ScreenControl\\"] {
                        if path.contains(oldname) {
                            *path = path.replace(oldname, "\\SpeechControl\\");
                        }
                    }
                }
            }
        }
        self.config_version = CONFIG_VERSION;
    }

    /// Instellingen zoals de AI-klik en agent ze gebruiken: in de snelle modus het snelle model.
    pub fn for_vision(&self) -> Config {
        let mut c = self.clone();
        if c.fast_mode && !c.mistral_fast_model.trim().is_empty() {
            c.mistral_vision_model = c.mistral_fast_model.clone();
        }
        c
    }

    /// Model voor de controle na een klik (Mistral): het snelle model.
    pub fn check_model(&self) -> Option<&str> {
        let m = self.mistral_fast_model.trim();
        (!m.is_empty()).then_some(m)
    }

    pub fn save(&self) -> Result<(), String> {
        let s = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = config_path().with_extension("json.tmp");
        std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, config_path()).map_err(|e| e.to_string())
    }

    /// (api-basis-URL, sleutel, model) voor de gekozen transcriptie-aanbieder.
    pub fn stt_endpoint(&self) -> (String, String, String) {
        match self.stt_provider {
            SttProvider::Mistral => (
                "https://api.mistral.ai/v1".into(),
                self.mistral_key.trim().into(),
                self.mistral_stt_model.trim().into(),
            ),
            SttProvider::Custom => (
                self.custom_base_url.trim().trim_end_matches('/').into(),
                self.custom_key.trim().into(),
                self.custom_stt_model.trim().into(),
            ),
        }
    }

    pub fn context_list(&self) -> Vec<String> {
        self.context_words
            .split([',', '\n', ';'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// Woorden die de spraakherkenning extra moet kennen: de commandowoorden (schrijfwoord, stop typing,
    /// send/stop, commandowoord, macro's, wake-zin) plus de "difficult words".
    /// Dat verbetert de herkenning van precies de woorden waar de commando-herkenning op stuurt.
    /// Volgorde is belangrijk: bij afkappen (max 60) vallen de vrije difficult words het eerst af,
    /// niet de macro's en commandowoorden waar deze functie voor bedoeld is.
    pub fn stt_context(&self) -> Vec<String> {
        fn push(out: &mut Vec<String>, field: &str) {
            for w in field.split(',') {
                let w = w.trim();
                if !w.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(w)) {
                    out.push(w.to_string());
                }
            }
        }
        let mut out = Vec::new();
        push(&mut out, &self.write_words);
        push(&mut out, STOP_TYPING);
        push(&mut out, &self.command_words);
        push(&mut out, &self.send_word);
        push(&mut out, &self.stop_word);
        push(&mut out, STOP_AGENT);
        push(&mut out, &self.wake_phrase);
        push(&mut out, &self.agent_words);
        push(&mut out, &self.ai_click_words);
        for c in &self.commands {
            if c.enabled {
                push(&mut out, &c.phrase);
            }
        }
        for w in self.context_list() {
            if !out.iter().any(|x| x.eq_ignore_ascii_case(&w)) {
                out.push(w);
            }
        }
        out.truncate(60);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_config_defaults_to_contextual_chat_questions() {
        let cfg: Config = serde_json::from_str("{}").unwrap();
        assert!(cfg.chat_questions);
        assert_eq!(cfg.chat_silence_s, 1.2);
        assert_eq!(cfg.wake_phrase, crate::branding::DEFAULT_WAKE_PHRASE);
        assert!(cfg.dictation_barge_in);
        assert!(cfg.stt_context().iter().any(|word| word == "stop chat"));
        assert_eq!(cfg.command_detection, CommandDetection::Commands);
    }

    #[test]
    fn legacy_default_wake_phrase_migrates_without_changing_custom_phrases() {
        let mut legacy = Config {
            config_version: 5,
            wake_phrase: crate::branding::LEGACY_WAKE_PHRASE.into(),
            ..Config::default()
        };
        legacy.migrate();
        assert_eq!(legacy.wake_phrase, crate::branding::DEFAULT_WAKE_PHRASE);

        let mut custom = Config {
            config_version: 5,
            wake_phrase: "start listening".into(),
            ..Config::default()
        };
        custom.migrate();
        assert_eq!(custom.wake_phrase, "start listening");
    }

    #[test]
    fn rename_migrates_previous_default_wake_and_stop_word_only() {
        // Config van vóór de hernoeming naar Voice Control (versie 6, oude standaardzinnen).
        let mut old = Config {
            config_version: 6,
            wake_phrase: crate::branding::PREVIOUS_WAKE_PHRASE.into(),
            stop_word: crate::branding::PREVIOUS_STOP_WORD.into(),
            ..Config::default()
        };
        old.migrate();
        assert_eq!(old.wake_phrase, crate::branding::DEFAULT_WAKE_PHRASE);
        assert_eq!(old.stop_word, crate::branding::DEFAULT_STOP_WORD);
        assert_eq!(old.config_version, CONFIG_VERSION);

        // Zelf ingestelde zinnen blijven exact zoals ze waren.
        let mut custom = Config {
            config_version: 6,
            wake_phrase: "start listening".into(),
            stop_word: "stop dictating".into(),
            ..Config::default()
        };
        custom.migrate();
        assert_eq!(custom.wake_phrase, "start listening");
        assert_eq!(custom.stop_word, "stop dictating");
    }

    #[test]
    fn removed_detection_modes_map_to_always_text() {
        let mut v = serde_json::json!({"command_detection": "Phrases"});
        modernize_json(&mut v);
        assert_eq!(v["command_detection"], "Explicit");
        let mut v = serde_json::json!({"command_detection": "Ai", "tts_provider": "OpenAI"});
        modernize_json(&mut v);
        assert_eq!(v["command_detection"], "Explicit");
        assert_eq!(v["tts_provider"], "Mistral");
        let mut v = serde_json::json!({"command_detection": "Commands"});
        modernize_json(&mut v);
        assert_eq!(v["command_detection"], "Commands");
    }

    #[test]
    fn conversation_mode_survives_config_roundtrip() {
        let cfg = Config { command_detection: CommandDetection::Conversation, chat_silence_s: 3.4, ..Config::default() };
        let json = serde_json::to_string(&cfg).unwrap();
        let restored: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.command_detection, CommandDetection::Conversation);
        assert_eq!(restored.chat_silence_s, 3.4);
        assert!(restored.chat_questions);
    }
}
