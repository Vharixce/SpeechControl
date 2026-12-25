//! The window (egui).

use crate::api::{self, VoiceInfo};
use crate::config::{
    self, CommandDetection, Config, InsertMethod, InsertTarget, Mode, MouseButton, Step, SttProvider, TalkLevel, TtsProvider, VisionProvider,
    VoiceCommand,
};
use crate::engine::{Cmd, Shared, State};
use crate::uia::Source;
use crate::{agent, audio, history, input, overlay, vision, win};
use crossbeam_channel::Sender;
use eframe::egui::{self, Color32, RichText, vec2};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Dictate,
    Speak,
    Commands,
    Agent,
    History,
    Settings,
    Log,
}

type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

pub struct App {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    cfg: Config,
    saved: Config,
    dirty_since: Option<Instant>,
    tab: Tab,
    hk_manager: Option<GlobalHotKeyManager>,
    hk_registered: Vec<HotKey>,
    hk_ids: Arc<Mutex<[Option<u32>; 3]>>,
    hk_applied: [String; 3],
    hk_error: String,
    tts_text: String,
    devices: Vec<String>,
    show_keys: bool,
    models: Slot<Vec<String>>,
    voices: Slot<Vec<VoiceInfo>>,
    pick_pos: Option<(Instant, usize, usize)>,
    textures: HashMap<String, Option<egui::TextureHandle>>,
    on_top_applied: bool,
    agent_task: String,
    /// Getypt antwoord op een vraag van de AI.
    answer: String,
    ai_click_text: String,
    hist_selected: Option<u64>,
    hist_textures: HashMap<(u64, usize), Option<egui::TextureHandle>>,
    hist_zoom: Option<(u64, usize)>,
    logo: egui::TextureHandle,
}

/// Het logo naast de grote knop; al verkleind, zodat het scherp blijft.
fn load_logo(ctx: &egui::Context) -> egui::TextureHandle {
    let img = image::load_from_memory(include_bytes!("../assets/logo.png")).expect("logo.png").into_rgba8();
    let img = image::imageops::resize(&img, 104, 104, image::imageops::FilterType::Lanczos3);
    let pixels = egui::ColorImage::from_rgba_unmultiplied([104, 104], &img);
    ctx.load_texture("logo", pixels, egui::TextureOptions::LINEAR)
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, shared: Arc<Shared>, tx: Sender<Cmd>) -> Self {
        let _ = shared.ctx.set(cc.egui_ctx.clone());
        setup_fonts(&cc.egui_ctx);
        let cfg = shared.cfg.read().unwrap().clone();
        let hk_ids: Arc<Mutex<[Option<u32>; 3]>> = Arc::new(Mutex::new([None; 3]));
        {
            let (ids, tx) = (hk_ids.clone(), tx.clone());
            GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
                let ids = *ids.lock().unwrap();
                let pressed = ev.state() == HotKeyState::Pressed;
                if Some(ev.id()) == ids[0] {
                    let _ = tx.send(Cmd::HotkeyDictate(pressed));
                } else if Some(ev.id()) == ids[1] && pressed {
                    let _ = tx.send(Cmd::HotkeyRead);
                } else if Some(ev.id()) == ids[2] {
                    let _ = tx.send(Cmd::HotkeyAgent(pressed));
                }
            }));
        }
        let mut app = Self {
            shared,
            tx,
            saved: cfg.clone(),
            cfg,
            dirty_since: None,
            tab: Tab::Dictate,
            hk_manager: GlobalHotKeyManager::new().ok(),
            hk_registered: Vec::new(),
            hk_ids,
            hk_applied: Default::default(),
            hk_error: String::new(),
            tts_text: String::new(),
            devices: audio::list_input_devices(),
            show_keys: false,
            models: Arc::new(Mutex::new(None)),
            voices: Arc::new(Mutex::new(None)),
            pick_pos: None,
            textures: HashMap::new(),
            on_top_applied: false,
            agent_task: String::new(),
            answer: String::new(),
            ai_click_text: String::new(),
            hist_selected: None,
            hist_textures: HashMap::new(),
            hist_zoom: None,
            logo: load_logo(&cc.egui_ctx),
        };
        win::set_window_icon();
        app.apply_hotkeys();
        if app.cfg.always_on_top {
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
            app.on_top_applied = true;
        }
        if app.cfg.mistral_key.is_empty() && app.cfg.openai_key.is_empty() {
            app.tab = Tab::Settings;
        }
        app
    }

    fn apply_hotkeys(&mut self) {
        let Some(m) = &self.hk_manager else {
            self.hk_error = "Global hotkeys are not available".into();
            return;
        };
        let _ = m.unregister_all(&self.hk_registered);
        self.hk_registered.clear();
        let mut errors = Vec::new();
        let mut ids = [None; 3];
        for (i, s) in self.hotkey_strings().iter().enumerate() {
            if s.trim().is_empty() {
                continue;
            }
            match HotKey::from_str(s.trim()) {
                Ok(hk) => match m.register(hk) {
                    Ok(()) => {
                        ids[i] = Some(hk.id());
                        self.hk_registered.push(hk);
                    }
                    Err(e) => errors.push(format!("'{s}' is already in use ({e})")),
                },
                Err(e) => errors.push(format!("'{s}' is not a valid hotkey ({e})")),
            }
        }
        *self.hk_ids.lock().unwrap() = ids;
        self.hk_error = errors.join("\n");
        self.hk_applied = self.hotkey_strings();
    }

    fn hotkey_strings(&self) -> [String; 3] {
        [self.cfg.hotkey_dictate.clone(), self.cfg.hotkey_read.clone(), self.cfg.hotkey_agent.clone()]
    }

    fn sync_config(&mut self, ctx: &egui::Context) {
        overlay::ENABLED.store(self.cfg.live_boxes, Ordering::Relaxed);
        overlay::EXTRA.store(self.cfg.screen_ocr, Ordering::Relaxed);
        if self.cfg.live_boxes {
            ctx.request_repaint_after(std::time::Duration::from_millis(1000));
        }
        if self.cfg != self.saved {
            *self.shared.cfg.write().unwrap() = self.cfg.clone();
            self.saved = self.cfg.clone();
            self.dirty_since = Some(Instant::now());
        }
        if let Some(t) = self.dirty_since {
            if t.elapsed().as_millis() > 700 {
                if let Err(e) = self.cfg.save() {
                    self.shared.log(format!("Saving settings failed: {e}"));
                }
                self.dirty_since = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(750));
            }
        }
        if self.hotkey_strings() != self.hk_applied {
            self.apply_hotkeys();
        }
        if self.cfg.always_on_top != self.on_top_applied {
            self.on_top_applied = self.cfg.always_on_top;
            let level = if self.on_top_applied { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
        }
    }

    // ------------------------------------------------------------------ top bar
    fn top(&mut self, ui: &mut egui::Ui) {
        let recording = self.shared.recording.load(Ordering::Relaxed);
        ui.add_space(6.0);
        let (label, fill) = if recording {
            ("⏹  Stop", Color32::from_rgb(190, 45, 45))
        } else {
            ("🎤  Start dictation", Color32::from_rgb(40, 110, 200))
        };
        ui.horizontal(|ui| {
            ui.image((self.logo.id(), vec2(52.0, 52.0)));
            let w = ui.available_width();
            let btn = egui::Button::new(RichText::new(label).size(22.0).color(Color32::WHITE)).fill(fill).min_size(vec2(w, 52.0));
            if ui.add(btn).on_hover_text(format!("Hotkey: {}", self.cfg.hotkey_dictate)).clicked() {
                let _ = self.tx.send(Cmd::Toggle);
            }
        });
        ui.horizontal(|ui| {
            if recording {
                let secs = self.shared.rec_started.lock().unwrap().map(|t| t.elapsed().as_secs()).unwrap_or(0);
                ui.colored_label(Color32::from_rgb(220, 60, 60), format!("● Recording…  {:02}:{:02}", secs / 60, secs % 60));
                let lvl = (self.shared.level() / 0.15).sqrt().min(1.0);
                ui.add(egui::ProgressBar::new(lvl).desired_width(120.0));
                if ui.small_button("Cancel").clicked() {
                    let _ = self.tx.send(Cmd::Cancel);
                }
            } else if self.shared.speaking() && !agent::is_running() {
                ui.label("🔊 Talking…");
                if ui.small_button("Stop").clicked() {
                    let _ = self.tx.send(Cmd::StopSpeaking);
                }
            } else {
                let s = self.shared.status.lock().unwrap().clone();
                ui.label(RichText::new(s).weak());
            }
        });
        self.ai_status(ui);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Dictate, "Dictation");
            ui.selectable_value(&mut self.tab, Tab::Speak, "Read aloud");
            ui.selectable_value(&mut self.tab, Tab::Commands, "Commands");
            ui.selectable_value(&mut self.tab, Tab::Agent, "Agent");
            ui.selectable_value(&mut self.tab, Tab::History, "History");
            ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
            ui.selectable_value(&mut self.tab, Tab::Log, "Log");
        });
        ui.add_space(2.0);
    }

    /// Bezig / wacht op jou / klaar, met de vraag van de AI en manieren om te antwoorden.
    fn ai_status(&mut self, ui: &mut egui::Ui) {
        let s = self.shared.status();
        let color = match s.state {
            State::Ready => Color32::from_rgb(70, 200, 120),
            State::Listening => Color32::from_rgb(235, 80, 80),
            State::Thinking => Color32::from_rgb(170, 140, 255),
            State::Busy => Color32::from_rgb(70, 160, 255),
            State::Asking => Color32::from_rgb(255, 180, 50),
        };
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(color, "●");
            ui.label(RichText::new(&s.head).strong());
            ui.label(RichText::new(&s.detail).weak());
            if matches!(s.state, State::Busy | State::Thinking) {
                ui.spinner();
            }
            if s.state == State::Busy && ui.small_button("Stop task").clicked() {
                let _ = self.tx.send(Cmd::StopAgent);
            }
            ui.label(&s.body);
        });
        let Some(yes_no) = s.yes_no else { return };
        ui.horizontal(|ui| {
            let mut answer = None;
            if yes_no {
                if ui.button("Yes").clicked() {
                    answer = Some("yes".to_string());
                }
                if ui.button("No").clicked() {
                    answer = Some("no".to_string());
                }
            }
            let field = ui.add(egui::TextEdit::singleline(&mut self.answer).hint_text("…or type your answer").desired_width(220.0));
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Answer").clicked() || enter) && !self.answer.trim().is_empty() {
                answer = Some(std::mem::take(&mut self.answer));
            }
            if ui.button("Skip").clicked() {
                answer = Some(String::new());
            }
            if ui.button("Stop task").clicked() {
                let _ = self.tx.send(Cmd::StopAgent);
            }
            if let Some(a) = answer {
                self.answer.clear();
                let _ = self.tx.send(Cmd::Answer(a));
            }
        });
    }

    // ------------------------------------------------------------------ dictation
    fn tab_dictate(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.cfg;
        ui.heading("Transcription mode");
        ui.radio_value(&mut c.mode, Mode::Batch, "After recording (most accurate): record first, type everything when you stop");
        ui.radio_value(&mut c.mode, Mode::LivePause, "Live per pause: each part is typed as soon as you pause");
        ui.radio_value(&mut c.mode, Mode::Realtime, "Live realtime (Mistral only): text appears while you speak");
        if c.mode == Mode::Realtime && c.stt_provider != SttProvider::Mistral {
            ui.colored_label(Color32::YELLOW, "Realtime only works with Mistral (it uses your Mistral key).");
        }
        ui.add_space(6.0);
        egui::Grid::new("dict").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label("Language");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut c.language).desired_width(50.0));
                ui.label(RichText::new("e.g. en or nl; empty = detect automatically").weak());
            });
            ui.end_row();
            ui.label("Hotkey behaviour");
            ui.horizontal(|ui| {
                ui.radio_value(&mut c.push_to_talk, false, "Press = start/stop");
                ui.radio_value(&mut c.push_to_talk, true, "Hold to talk");
            });
            ui.end_row();
            ui.label("Stop automatically");
            ui.add(egui::Slider::new(&mut c.auto_stop_silence_s, 0.0..=15.0).suffix(" s of silence").step_by(0.5))
                .on_hover_text("0 = off");
            ui.end_row();
            if c.mode == Mode::LivePause {
                ui.label("Pause before new part");
                ui.add(egui::Slider::new(&mut c.pause_ms, 300..=3000).suffix(" ms"));
                ui.end_row();
            }
            ui.label("Put text");
            ui.vertical(|ui| {
                ui.radio_value(
                    &mut c.insert_target,
                    InsertTarget::UnderMouse,
                    "In the text field under the mouse (clicks there first)",
                );
                ui.radio_value(&mut c.insert_target, InsertTarget::LastWindow, "Where the text cursor already is");
            });
            ui.end_row();
            ui.label("Insert by");
            ui.horizontal(|ui| {
                ui.radio_value(&mut c.insert_method, InsertMethod::Type, "Typing");
                ui.radio_value(&mut c.insert_method, InsertMethod::Paste, "Pasting (clipboard)");
                ui.checkbox(&mut c.trailing_space, "add space after");
            });
            ui.end_row();
            ui.label("Send word");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut c.send_word).desired_width(120.0));
                ui.label("presses");
                ui.add(egui::TextEdit::singleline(&mut c.send_keys).desired_width(90.0));
            });
            ui.end_row();
            ui.label("Stop word");
            ui.add(egui::TextEdit::singleline(&mut c.stop_word).desired_width(160.0));
            ui.end_row();
            ui.label("Command word");
            ui.add(egui::TextEdit::singleline(&mut c.command_words).desired_width(160.0))
                .on_hover_text("After this word a command always follows, also in the middle of text you are writing");
            ui.end_row();
            ui.label("Write word");
            ui.add(egui::TextEdit::singleline(&mut c.write_words).desired_width(160.0))
                .on_hover_text("Everything after this word is typed exactly as you say it. Without these words in the list, \
                     write / type / schrijf / typ / schreib / écris / escribe / scrivi and more also work when everything is a command.");
            ui.end_row();
            ui.label("Other speech");
            ui.vertical(|ui| {
                ui.radio_value(
                    &mut c.command_detection,
                    CommandDetection::Commands,
                    "Everything is a command, only what you say after the write word is typed (recommended)",
                );
                ui.radio_value(
                    &mut c.command_detection,
                    CommandDetection::Explicit,
                    "Always text (commands only after the command word)",
                );
                ui.radio_value(
                    &mut c.command_detection,
                    CommandDetection::Phrases,
                    "Text, but recognise command phrases anywhere",
                );
                ui.radio_value(
                    &mut c.command_detection,
                    CommandDetection::Ai,
                    "Text, and AI decides if a command phrase was meant as a command",
                );
            });
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut c.unknown_command_to_agent, "Unknown command → let the agent do it");
            ui.end_row();
        });
        ui.label(
            RichText::new(if c.command_detection == CommandDetection::Commands {
                "Just say what you want: \"press enter\", \"scroll down\", \"open Discord\", \"select everything and remove it\". \
                 To type something say \"write …\" or \"schrijf …\": \"write see you soon and then press enter\" types the words and \
                 presses Enter. Keep talking within a few seconds to add more text. Remarks that are no command are never typed."
            } else {
                "Say e.g. \"commando verstuur\" to run a command, or \"schrijf verstuur het morgen\" to type the words \
                 literally. The command / write word only counts at the start or after a punctuation mark, so \
                 \"the command line\" stays text. \"Press enter\" as a separate phrase is always the key. Several words: \
                 separate them with commas."
            })
            .weak(),
        );
        if let Err(e) = input::validate_combo(&c.send_keys) {
            ui.colored_label(Color32::LIGHT_RED, e);
        }
        if c.insert_target == InsertTarget::UnderMouse {
            ui.label(
                RichText::new(
                    "Point the mouse at a text field in any program and press the hotkey. If the mouse is over \
                     SpeechControl itself (e.g. you clicked the big button), the text goes to the last active window.",
                )
                .weak(),
            );
        }
        ui.add_space(6.0);
        ui.label("Difficult words / names (comma-separated) – improves recognition:");
        ui.add(egui::TextEdit::multiline(&mut c.context_words).desired_rows(2).desired_width(f32::INFINITY));

        ui.add_space(8.0);
        ui.separator();
        ui.label(RichText::new("Last recognised text").strong());
        let mut last = self.shared.last_text.lock().unwrap().clone();
        ui.add(egui::TextEdit::multiline(&mut last).desired_rows(4).desired_width(f32::INFINITY).interactive(true));
        ui.horizontal(|ui| {
            if ui.button("Copy").clicked() {
                ui.ctx().copy_text(last.clone());
            }
            if ui.button("Read aloud").clicked() && !last.is_empty() {
                let _ = self.tx.send(Cmd::Speak(last.clone()));
            }
        });
    }

    // ------------------------------------------------------------------ read aloud
    fn tab_speak(&mut self, ui: &mut egui::Ui) {
        ui.label(format!(
            "Select text in any program and press {} to have it read aloud (press again to stop). Or type/paste here:",
            self.cfg.hotkey_read
        ));
        ui.add(egui::TextEdit::multiline(&mut self.tts_text).desired_rows(6).desired_width(f32::INFINITY));
        ui.horizontal(|ui| {
            if ui.button("▶ Read aloud").clicked() && !self.tts_text.trim().is_empty() {
                let _ = self.tx.send(Cmd::Speak(self.tts_text.clone()));
            }
            if ui.button("⏹ Stop").clicked() {
                let _ = self.tx.send(Cmd::StopSpeaking);
            }
        });
        ui.add_space(8.0);
        ui.separator();
        let c = &mut self.cfg;
        ui.heading("Voice");
        ui.horizontal(|ui| {
            ui.radio_value(&mut c.tts_provider, TtsProvider::Windows, "Windows (free, offline)");
            ui.radio_value(&mut c.tts_provider, TtsProvider::Mistral, "Mistral");
            ui.radio_value(&mut c.tts_provider, TtsProvider::OpenAI, "OpenAI");
        });
        match c.tts_provider {
            TtsProvider::Windows => {
                let voices = self.shared.windows_voices.lock().unwrap().clone();
                ui.horizontal(|ui| {
                    ui.label("Voice:");
                    egui::ComboBox::from_id_salt("winvoice")
                        .width(300.0)
                        .selected_text(if c.windows_voice.is_empty() { "Automatic (matches language)" } else { &c.windows_voice })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut c.windows_voice, String::new(), "Automatic (matches language)");
                            for v in voices {
                                ui.selectable_value(&mut c.windows_voice, v.clone(), v);
                            }
                        });
                });
                ui.add(egui::Slider::new(&mut c.tts_rate, 0.5..=2.5).text("speed"));
                ui.label(RichText::new("More voices: Windows Settings → Time & language → Speech → Add voices.").weak());
            }
            TtsProvider::Mistral => {
                egui::Grid::new("mtts").num_columns(2).show(ui, |ui| {
                    ui.label("Model");
                    ui.text_edit_singleline(&mut c.mistral_tts_model);
                    ui.end_row();
                    ui.label("Voice ID");
                    ui.text_edit_singleline(&mut c.mistral_voice);
                    ui.end_row();
                });
                ui.horizontal(|ui| {
                    if ui.button("Fetch voices").clicked() {
                        let (slot, key) = (self.voices.clone(), c.mistral_key.trim().to_string());
                        *slot.lock().unwrap() = Some(Ok(vec![]));
                        std::thread::spawn(move || {
                            *slot.lock().unwrap() = Some(api::mistral_voices(&key));
                        });
                    }
                    ui.label(RichText::new("e.g. voice_3145 = Lotte (nl), voice_478 = Sheila (en-US)").weak());
                });
                let voices = self.voices.lock().unwrap().clone();
                match voices {
                    Some(Ok(list)) if !list.is_empty() => {
                        egui::ScrollArea::vertical().id_salt("voices").max_height(180.0).show(ui, |ui| {
                            for v in list {
                                if ui.selectable_label(c.mistral_voice == v.id, format!("{}  —  {}", v.id, v.label)).clicked() {
                                    c.mistral_voice = v.id.clone();
                                }
                            }
                        });
                    }
                    Some(Ok(_)) => {
                        ui.spinner();
                    }
                    Some(Err(e)) => {
                        ui.colored_label(Color32::LIGHT_RED, e);
                    }
                    None => {}
                }
            }
            TtsProvider::OpenAI => {
                egui::Grid::new("otts").num_columns(2).show(ui, |ui| {
                    ui.label("Model");
                    ui.text_edit_singleline(&mut c.openai_tts_model);
                    ui.end_row();
                    ui.label("Voice");
                    ui.text_edit_singleline(&mut c.openai_voice);
                    ui.end_row();
                });
                ui.label(RichText::new("Voices: alloy, ash, coral, echo, fable, nova, onyx, sage, shimmer…").weak());
            }
        }
    }

    // ------------------------------------------------------------------ commands
    fn tab_commands(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Say a command's phrase while dictating and its steps run instead of the words being typed. \
             Pick phrases you would not normally say.",
        );
        ui.add_space(4.0);
        let mut remove_cmd = None;
        let mut test_cmd = None;
        let ctx = ui.ctx().clone();
        let n = self.cfg.commands.len();
        for ci in 0..n {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let cmd = &mut self.cfg.commands[ci];
                ui.horizontal(|ui| {
                    ui.checkbox(&mut cmd.enabled, "");
                    ui.label("When I say:");
                    ui.add(egui::TextEdit::singleline(&mut cmd.phrase).hint_text("e.g. open menu").desired_width(170.0));
                    if ui.button("Test (after 3 s)").on_hover_text("Switch to the right window within 3 seconds").clicked() {
                        test_cmd = Some(ci);
                    }
                    if ui.button("🗑").on_hover_text("Delete command").clicked() {
                        remove_cmd = Some(ci);
                    }
                });
                let mut step_action: Option<(usize, i32)> = None; // (index, -1 up / 1 down / 0 delete)
                let sn = cmd.steps.len();
                for si in 0..sn {
                    ui.horizontal(|ui| {
                        ui.label(format!("{}.", si + 1));
                        let step = &mut cmd.steps[si];
                        step_editor(ui, step, ci, si, &mut self.pick_pos, &mut self.textures, &ctx, &self.shared);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✕").clicked() {
                                step_action = Some((si, 0));
                            }
                            if si + 1 < sn && ui.small_button("⏷").clicked() {
                                step_action = Some((si, 1));
                            }
                            if si > 0 && ui.small_button("⏶").clicked() {
                                step_action = Some((si, -1));
                            }
                        });
                    });
                }
                match step_action {
                    Some((i, 0)) => {
                        cmd.steps.remove(i);
                    }
                    Some((i, d)) => {
                        let j = (i as i32 + d) as usize;
                        cmd.steps.swap(i, j);
                    }
                    None => {}
                }
                ui.menu_button("+ Add step", |ui| {
                    let new = [
                        Step::Keys { keys: "ctrl+c".into() },
                        Step::Type { text: String::new() },
                        Step::Click { x: 0, y: 0, button: MouseButton::Left, double: false },
                        Step::ClickImage {
                            path: String::new(),
                            threshold: 0.85,
                            button: MouseButton::Left,
                            double: false,
                            timeout_ms: 0,
                        },
                        Step::Wait { ms: 500 },
                        Step::AiClick { instruction: String::new(), button: MouseButton::Left, double: false },
                    ];
                    for s in new {
                        if ui.button(s.label()).clicked() {
                            cmd.steps.push(s);
                            ui.close();
                        }
                    }
                });
            });
            ui.add_space(4.0);
        }
        if let Some(i) = remove_cmd {
            self.cfg.commands.remove(i);
        }
        if let Some(i) = test_cmd {
            let _ = self.tx.send(Cmd::TestCommand(i));
            self.shared.log("Command will run in 3 seconds…".into());
        }
        if ui.button("+ New command").clicked() {
            self.cfg.commands.push(VoiceCommand { enabled: true, phrase: String::new(), steps: vec![] });
        }

        // Finish capturing a mouse position
        if let Some((t, ci, si)) = self.pick_pos {
            if t.elapsed().as_secs_f32() >= 3.0 {
                let (x, y) = win::cursor_pos();
                if let Some(Step::Click { x: sx, y: sy, .. }) =
                    self.cfg.commands.get_mut(ci).and_then(|c| c.steps.get_mut(si))
                {
                    *sx = x;
                    *sy = y;
                }
                self.shared.log(format!("Position captured: ({x}, {y})"));
                self.pick_pos = None;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
    }

    // ------------------------------------------------------------------ settings
    fn tab_settings(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.cfg;
        ui.heading("Speech recognition");
        ui.horizontal(|ui| {
            ui.radio_value(&mut c.stt_provider, SttProvider::Mistral, "Mistral");
            ui.radio_value(&mut c.stt_provider, SttProvider::OpenAI, "OpenAI (ChatGPT)");
            ui.radio_value(&mut c.stt_provider, SttProvider::Custom, "Custom server");
        });
        let show = self.show_keys;
        egui::Grid::new("keys").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label("Mistral API key");
            ui.add(egui::TextEdit::singleline(&mut c.mistral_key).password(!show).desired_width(300.0));
            ui.end_row();
            ui.label("OpenAI API key");
            ui.add(egui::TextEdit::singleline(&mut c.openai_key).password(!show).desired_width(300.0));
            ui.end_row();
            match c.stt_provider {
                SttProvider::Mistral => {
                    ui.label("Model (after recording / per pause)");
                    ui.text_edit_singleline(&mut c.mistral_stt_model);
                    ui.end_row();
                    ui.label("Model (realtime)");
                    ui.text_edit_singleline(&mut c.mistral_realtime_model);
                    ui.end_row();
                }
                SttProvider::OpenAI => {
                    ui.label("Model");
                    ui.text_edit_singleline(&mut c.openai_stt_model);
                    ui.end_row();
                }
                SttProvider::Custom => {
                    ui.label("Server URL");
                    ui.text_edit_singleline(&mut c.custom_base_url);
                    ui.end_row();
                    ui.label("Key (optional)");
                    ui.add(egui::TextEdit::singleline(&mut c.custom_key).password(!show));
                    ui.end_row();
                    ui.label("Model");
                    ui.text_edit_singleline(&mut c.custom_stt_model);
                    ui.end_row();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.show_keys, "Show keys");
            if ui.button("Test connection / fetch models").clicked() {
                let (base, key, _) = c.stt_endpoint();
                let slot = self.models.clone();
                *slot.lock().unwrap() = Some(Ok(vec![]));
                std::thread::spawn(move || {
                    *slot.lock().unwrap() = Some(api::list_models(&base, &key));
                });
            }
        });
        let models = self.models.lock().unwrap().clone();
        match models {
            Some(Ok(list)) if !list.is_empty() => {
                ui.colored_label(Color32::LIGHT_GREEN, format!("Connection OK – {} models. Audio models:", list.len()));
                let audio_models: Vec<_> = list
                    .into_iter()
                    .filter(|m| ["voxtral", "transcri", "whisper", "tts", "audio"].iter().any(|k| m.contains(k)))
                    .collect();
                egui::ScrollArea::vertical().id_salt("models").max_height(150.0).show(ui, |ui| {
                    for m in audio_models {
                        ui.horizontal(|ui| {
                            ui.monospace(&m);
                            match c.stt_provider {
                                SttProvider::Mistral => {
                                    if ui.small_button("→ transcription").clicked() {
                                        c.mistral_stt_model = m.clone();
                                    }
                                    if ui.small_button("→ realtime").clicked() {
                                        c.mistral_realtime_model = m.clone();
                                    }
                                    if ui.small_button("→ read aloud").clicked() {
                                        c.mistral_tts_model = m.clone();
                                    }
                                }
                                SttProvider::OpenAI => {
                                    if ui.small_button("→ transcription").clicked() {
                                        c.openai_stt_model = m.clone();
                                    }
                                    if ui.small_button("→ read aloud").clicked() {
                                        c.openai_tts_model = m.clone();
                                    }
                                }
                                SttProvider::Custom => {
                                    if ui.small_button("→ transcription").clicked() {
                                        c.custom_stt_model = m.clone();
                                    }
                                }
                            }
                        });
                    }
                });
            }
            Some(Ok(_)) => {
                ui.spinner();
            }
            Some(Err(e)) => {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
            None => {}
        }

        ui.add_space(8.0);
        ui.heading("Hotkeys");
        egui::Grid::new("hk").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label("Dictation");
            ui.add(egui::TextEdit::singleline(&mut c.hotkey_dictate).desired_width(160.0));
            ui.end_row();
            ui.label("Read selection aloud");
            ui.add(egui::TextEdit::singleline(&mut c.hotkey_read).desired_width(160.0));
            ui.end_row();
            ui.label("Agent (speak a task)");
            ui.add(egui::TextEdit::singleline(&mut c.hotkey_agent).desired_width(160.0));
            ui.end_row();
        });
        ui.label(RichText::new("Format: ctrl+alt+h, ctrl+shift+space, alt+F9, F8 … (Win+H itself belongs to Windows)").weak());
        if !self.hk_error.is_empty() {
            ui.colored_label(Color32::LIGHT_RED, &self.hk_error);
        }

        ui.add_space(8.0);
        ui.heading("Microphone");
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("mic")
                .width(300.0)
                .selected_text(if c.input_device.is_empty() { "Default microphone" } else { &c.input_device })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.input_device, String::new(), "Default microphone");
                    for d in &self.devices {
                        ui.selectable_value(&mut c.input_device, d.clone(), d);
                    }
                });
            if ui.button("↻").on_hover_text("Refresh list").clicked() {
                self.devices = audio::list_input_devices();
            }
        });
        ui.horizontal(|ui| {
            ui.label("Speech threshold");
            ui.add(egui::Slider::new(&mut c.vad_threshold, 0.002..=0.1).logarithmic(true));
        });
        ui.label(
            RichText::new("Lower = more sensitive. While recording you see the level at the top; speech must go above the threshold.")
                .weak(),
        );
        if self.shared.recording.load(Ordering::Relaxed) {
            let lvl = self.shared.level();
            let col = if lvl > c.vad_threshold { Color32::LIGHT_GREEN } else { Color32::GRAY };
            ui.colored_label(col, format!("Level now: {lvl:.3}  (threshold {:.3})", c.vad_threshold));
        }

        ui.add_space(8.0);
        ui.heading("Other");
        ui.checkbox(&mut c.beeps, "Beep on start/stop");
        ui.checkbox(&mut c.always_on_top, "Window always on top");
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "Settings (including API keys, unencrypted) are stored in {}",
                config::app_dir().join("config.json").display()
            ))
            .weak(),
        );
    }

    // ------------------------------------------------------------------ agent
    fn tab_agent(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Let the computer do things for you, like OpenAI Skydive: it takes a screenshot, an AI model decides \
             what to click or type, does it, checks the result with a new screenshot, and repeats until the task is done.",
        );
        ui.add_space(4.0);
        ui.label(RichText::new("How to use").strong());
        ui.label(format!(
            "• Press {} and speak a task (e.g. \"open Notepad and write a shopping list\"), press again to start.\n\
             • Or while dictating say \"{}\" followed by the task.\n\
             • Quick single click: say \"{}\" + what to click (e.g. \"klik op de stuur knop bij VS Code\").\n\
             • Press the agent hotkey again (or Stop task) to stop it, or say \"{}, stop\".\n\
             • Still busy? A new task waits until the current one is done. Ask \"{}, are you done?\" to hear what it is doing.",
            self.cfg.hotkey_agent,
            first_alt(&self.cfg.agent_words),
            first_alt(&self.cfg.ai_click_words),
            first_alt(&self.cfg.agent_words),
            first_alt(&self.cfg.agent_words)
        ));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.agent_task).hint_text("Type a task to test…").desired_width(330.0));
            if ui.button("Run (after 3 s)").clicked() && !self.agent_task.trim().is_empty() {
                let _ = self.tx.send(Cmd::RunAgent(self.agent_task.trim().to_string()));
                self.shared.log("Agent starts in 3 seconds – switch to the right window…".into());
            }
            if agent::is_running() && ui.button("Stop").clicked() {
                let _ = self.tx.send(Cmd::StopAgent);
            }
        });
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.ai_click_text).hint_text("Test a single AI click…").desired_width(330.0));
            if ui.button("Click (after 3 s)").clicked() && !self.ai_click_text.trim().is_empty() {
                let _ = self.tx.send(Cmd::AiClickTest(self.ai_click_text.trim().to_string()));
                self.shared.log("AI click in 3 seconds – switch to the right window…".into());
            }
        });
        ui.label(RichText::new("The screen under the mouse is used. Every step's screenshots appear in the History tab.").weak());

        ui.add_space(8.0);
        let c = &mut self.cfg;
        ui.heading("Talking");
        ui.horizontal_wrapped(|ui| {
            ui.label("The AI says aloud:");
            ui.radio_value(&mut c.talk, TalkLevel::All, "Everything (also its thoughts)");
            ui.radio_value(&mut c.talk, TalkLevel::Important, "Only questions, problems and results");
            ui.radio_value(&mut c.talk, TalkLevel::Off, "Nothing");
        });
        ui.checkbox(&mut c.agent_ask, "Ask me when something is unclear or can't be found")
            .on_hover_text("The AI asks its question aloud, then listens after the beep. You can also click or type the answer. Without an answer it does nothing risky.");
        ui.add_enabled(!c.agent_confirm_start, egui::Checkbox::new(&mut c.agent_repeat, "Repeat my task before starting"));
        ui.checkbox(&mut c.agent_confirm_start, "Wait for my \"yes\" before starting a task");
        ui.checkbox(&mut c.mute_while_talking, "Ignore the microphone while the AI talks")
            .on_hover_text("Keeps the AI from hearing itself through your speakers. With headphones you can turn this off, so you can keep dictating while it talks.");
        ui.checkbox(&mut c.status_panel, "Show a small status panel on the screen with the mouse (busy / waiting for you / ready)");
        ui.add_enabled(c.status_panel, egui::Checkbox::new(&mut c.status_always, "Keep it visible (small) while it is ready for the next task"));
        ui.label(RichText::new("The voice is the one from the Read aloud tab.").weak());

        ui.add_space(8.0);
        ui.heading("AI model (sees the screen)");
        ui.horizontal(|ui| {
            ui.radio_value(&mut c.vision_provider, VisionProvider::Mistral, "Mistral");
            ui.radio_value(&mut c.vision_provider, VisionProvider::OpenAI, "OpenAI");
            ui.radio_value(&mut c.vision_provider, VisionProvider::Claude, "Claude (best at this)");
        });
        let show = self.show_keys;
        egui::Grid::new("vision").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| match c.vision_provider {
            VisionProvider::Mistral => {
                ui.label("Speed");
                ui.vertical(|ui| {
                    ui.radio_value(&mut c.fast_mode, true, "Fast: only the fast model");
                    ui.radio_value(&mut c.fast_mode, false, "Accurate: the accurate model finds, the fast one checks");
                });
                ui.end_row();
                ui.label("Fast model");
                ui.text_edit_singleline(&mut c.mistral_fast_model);
                ui.end_row();
                ui.label("Command model");
                ui.text_edit_singleline(&mut c.mistral_command_model)
                    .on_hover_text("Turns what you say into commands (text only, no screenshots)");
                ui.end_row();
                ui.label("Accurate model");
                ui.add_enabled(!c.fast_mode, egui::TextEdit::singleline(&mut c.mistral_vision_model));
                ui.end_row();
                ui.label("Key");
                ui.label(RichText::new("uses your Mistral key from Settings").weak());
                ui.end_row();
            }
            VisionProvider::OpenAI => {
                ui.label("Model");
                ui.text_edit_singleline(&mut c.openai_vision_model);
                ui.end_row();
                ui.label("Key");
                ui.label(RichText::new("uses your OpenAI key from Settings").weak());
                ui.end_row();
            }
            VisionProvider::Claude => {
                ui.label("Model");
                ui.text_edit_singleline(&mut c.claude_vision_model);
                ui.end_row();
                ui.label("Claude API key");
                ui.add(egui::TextEdit::singleline(&mut c.claude_key).password(!show).desired_width(300.0));
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        ui.heading("Behaviour");
        egui::Grid::new("agentopts").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label("Agent trigger words");
            ui.add(egui::TextEdit::singleline(&mut c.agent_words).desired_width(260.0));
            ui.end_row();
            ui.label("Single-click trigger words");
            ui.add(egui::TextEdit::singleline(&mut c.ai_click_words).desired_width(260.0));
            ui.end_row();
            ui.label("Max steps per task");
            ui.add(egui::Slider::new(&mut c.agent_max_steps, 1..=50));
            ui.end_row();
        });
        ui.checkbox(&mut c.agent_confirm, "Ask before sending, posting, buying or deleting");
        ui.checkbox(&mut c.ai_verify, "Check every single click with a second screenshot");
        ui.checkbox(&mut c.ai_retry, "Retry once if the check fails");
        ui.label(RichText::new("Several trigger words: separate them with commas.").weak());

        ui.add_space(8.0);
        ui.heading("Detection (what can be clicked)");
        ui.checkbox(&mut c.screen_ocr, "Also find text (OCR) and icons on the screen, and look closer if nothing matches")
            .on_hover_text(
                "Windows does not report everything (e.g. text in images, some apps and icons). With this on, the \
                 screen is also read with the built-in Windows OCR and searched for icons. If the AI still finds \
                 nothing, it zooms in on the right area and searches again for small text and icons.",
            );
        ui.horizontal(|ui| {
            ui.checkbox(&mut c.live_boxes, "Show the clickable boxes live on screen");
            if c.live_boxes {
                let n = overlay::COUNT.load(Ordering::Relaxed);
                ui.label(RichText::new(format!("{n} boxes")).weak());
            }
        });
        ui.horizontal_wrapped(|ui| {
            let sw = |ui: &mut egui::Ui, c: [u8; 4], t: &str| {
                ui.label(RichText::new("■").color(Color32::from_rgb(c[0], c[1], c[2])));
                ui.label(RichText::new(t).weak());
            };
            sw(ui, vision::source_color(Source::Windows), "Windows element");
            sw(ui, vision::source_color(Source::Text), "text (OCR)");
            sw(ui, vision::source_color(Source::Icon), "icon (image analysis)");
        });
        ui.label(
            RichText::new(
                "The boxes follow the screen your mouse is on and refresh about every second. You can click straight \
                 through them, and they never appear in screenshots. The numbers are the ones the AI sees.",
            )
            .weak(),
        );
    }

    // ------------------------------------------------------------------ history
    fn tab_history(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.cfg.save_screenshots, "Save screenshots permanently on disk");
        });
        ui.label(
            RichText::new(if self.cfg.save_screenshots {
                format!("Saved in {}", history::history_dir().display())
            } else {
                "Off: screenshots are only kept in memory and are gone when you close SpeechControl.".to_string()
            })
            .weak(),
        );
        ui.horizontal(|ui| {
            if ui.button("Open folder").clicked() {
                let _ = std::fs::create_dir_all(history::history_dir());
                let _ = std::process::Command::new("explorer").arg(history::history_dir()).spawn();
            }
            if ui.button("Delete saved screenshots").clicked() {
                match history::delete_saved() {
                    Ok(()) => self.shared.log("Saved screenshots deleted".into()),
                    Err(e) => self.shared.log(format!("Deleting failed: {e}")),
                }
                self.hist_textures.clear();
                self.hist_selected = None;
            }
            if ui.button("Clear memory list").clicked() {
                history::clear_memory();
                self.hist_textures.clear();
            }
        });
        ui.separator();
        let entries = history::snapshot();
        if entries.is_empty() {
            ui.label("No screenshots yet. They appear here when an AI click, agent or image click runs.");
            return;
        }
        if self.hist_selected.is_none_or(|id| !entries.iter().any(|e| e.id == id)) {
            self.hist_selected = entries.first().map(|e| e.id);
        }
        egui::ScrollArea::vertical().id_salt("histlist").max_height(170.0).show(ui, |ui| {
            for e in &entries {
                let saved = if e.dir.is_some() { "💾" } else { "🧠" };
                let label = format!("{saved} {}  {} – {}   {}", e.when, e.title, e.detail, e.result);
                if ui.selectable_label(self.hist_selected == Some(e.id), label).clicked() {
                    self.hist_selected = Some(e.id);
                }
            }
        });
        ui.label(RichText::new("💾 = saved on disk, 🧠 = only in memory. Click a screenshot to enlarge it.").weak());
        ui.separator();
        let Some(e) = entries.iter().find(|e| Some(e.id) == self.hist_selected) else { return };
        ui.label(RichText::new(format!("{} – {}", e.title, e.detail)).strong());
        ui.label(&e.result);
        let ctx = ui.ctx().clone();
        let width = ui.available_width();
        for (i, img) in e.images.iter().enumerate() {
            ui.add_space(4.0);
            ui.label(&img.label);
            let tex = self.hist_textures.entry((e.id, i)).or_insert_with(|| load_history_texture(&ctx, e.id, i, &img.src));
            match tex {
                Some(t) => {
                    let zoomed = self.hist_zoom == Some((e.id, i));
                    let max = if zoomed { vec2(width, 2000.0) } else { vec2(width.min(420.0), 260.0) };
                    let resp = ui.add(egui::Image::new(&*t).max_size(max).sense(egui::Sense::click()));
                    if resp.clicked() {
                        self.hist_zoom = if zoomed { None } else { Some((e.id, i)) };
                    }
                }
                None => {
                    ui.colored_label(Color32::LIGHT_RED, "Image could not be loaded");
                }
            }
        }
    }

    fn tab_log(&mut self, ui: &mut egui::Ui) {
        if ui.button("Clear").clicked() {
            self.shared.log.lock().unwrap().clear();
        }
        let log = self.shared.log.lock().unwrap().clone();
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
            for line in log {
                ui.label(RichText::new(line).monospace().size(12.0));
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn step_editor(
    ui: &mut egui::Ui,
    step: &mut Step,
    ci: usize,
    si: usize,
    pick_pos: &mut Option<(Instant, usize, usize)>,
    textures: &mut HashMap<String, Option<egui::TextureHandle>>,
    ctx: &egui::Context,
    shared: &Arc<Shared>,
) {
    ui.label(RichText::new(step.label()).strong());
    match step {
        Step::Keys { keys } => {
            ui.add(egui::TextEdit::singleline(keys).desired_width(140.0).hint_text("ctrl+shift+s"));
            if let Err(e) = input::validate_combo(keys) {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
        }
        Step::Type { text } => {
            ui.add(egui::TextEdit::singleline(text).desired_width(200.0));
        }
        Step::Wait { ms } => {
            ui.add(egui::DragValue::new(ms).range(0..=60000).suffix(" ms"));
        }
        Step::AiClick { instruction, button, double } => {
            ui.add(egui::TextEdit::singleline(instruction).desired_width(190.0).hint_text("e.g. the Send button in VS Code"));
            button_combo(ui, button, ci, si);
            ui.checkbox(double, "double");
        }
        Step::Click { x, y, button, double } => {
            ui.label("x");
            ui.add(egui::DragValue::new(x));
            ui.label("y");
            ui.add(egui::DragValue::new(y));
            button_combo(ui, button, ci, si);
            ui.checkbox(double, "double");
            let picking = pick_pos.is_some_and(|(_, a, b)| a == ci && b == si);
            let label = if picking {
                format!("Move mouse to the spot… {:.0}", 3.0 - pick_pos.unwrap().0.elapsed().as_secs_f32())
            } else {
                "Capture".into()
            };
            if ui.button(label).on_hover_text("After 3 seconds the mouse position is saved").clicked() {
                *pick_pos = Some((Instant::now(), ci, si));
            }
        }
        Step::ClickImage { path, threshold, button, double, timeout_ms } => {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    if ui.button("Paste").on_hover_text("First take a snip of the button with Win+Shift+S").clicked() {
                        match paste_image() {
                            Ok(p) => *path = p,
                            Err(e) => shared.log(e),
                        }
                    }
                    if ui.button("File…").clicked() {
                        if let Some(f) = rfd::FileDialog::new().add_filter("Image", &["png", "jpg", "jpeg", "bmp"]).pick_file() {
                            let dest = config::templates_dir().join(format!("{}.png", unique()));
                            match xcap::image::open(&f).and_then(|i| i.save(&dest)) {
                                Ok(()) => *path = dest.to_string_lossy().to_string(),
                                Err(e) => shared.log(format!("Loading image failed: {e}")),
                            }
                        }
                    }
                    if ui.button("Find now").on_hover_text("Searches the screen for the image without clicking").clicked() {
                        let (p, t, sh) = (path.clone(), *threshold, shared.clone());
                        std::thread::spawn(move || {
                            let r = vision::load_template(&p).and_then(|tpl| vision::find_on_screen(&tpl));
                            match r {
                                Ok(Some(h)) if h.score >= t => {
                                    sh.log(format!("Found at ({}, {}), match {:.0}%", h.x, h.y, h.score * 100.0))
                                }
                                Ok(Some(h)) => sh.log(format!(
                                    "Not found: best match {:.0}% (threshold {:.0}%)",
                                    h.score * 100.0,
                                    t * 100.0
                                )),
                                Ok(None) => sh.log("Not found".into()),
                                Err(e) => sh.log(e),
                            }
                        });
                    }
                });
                ui.horizontal(|ui| {
                    button_combo(ui, button, ci, si);
                    ui.checkbox(double, "double");
                    ui.label("min.");
                    ui.add(egui::DragValue::new(threshold).range(0.5..=1.0).speed(0.01).fixed_decimals(2));
                    ui.label("wait up to");
                    ui.add(egui::DragValue::new(timeout_ms).range(0..=30000).speed(50).suffix(" ms"));
                });
                if !path.is_empty() {
                    let tex = textures.entry(path.clone()).or_insert_with(|| load_texture(ctx, path));
                    match tex {
                        Some(t) => {
                            ui.add(egui::Image::new(&*t).max_size(vec2(220.0, 70.0)));
                        }
                        None => {
                            ui.colored_label(Color32::LIGHT_RED, "Image file not found");
                        }
                    }
                } else {
                    ui.label(RichText::new("No image chosen yet").weak());
                }
            });
        }
    }
}

/// Use the Windows fonts (Segoe UI + symbols); costs nothing extra in the exe.
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::path::PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
    let mut prop_front = Vec::new();
    let mut fallback = Vec::new();
    for (name, file, front) in [("segoe", "segoeui.ttf", true), ("segoesym", "seguisym.ttf", false)] {
        if let Ok(bytes) = std::fs::read(dir.join(file)) {
            fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(bytes)));
            if front { prop_front.push(name.to_string()) } else { fallback.push(name.to_string()) }
        }
    }
    if let Some(p) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        for (i, n) in prop_front.iter().enumerate() {
            p.insert(i, n.clone());
        }
        p.extend(fallback.iter().cloned());
    }
    if let Some(m) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        m.extend(fallback.iter().cloned());
    }
    ctx.set_fonts(fonts);
}

fn first_alt(words: &str) -> String {
    words.split(',').map(str::trim).find(|w| !w.is_empty()).unwrap_or("").to_string()
}

fn load_history_texture(ctx: &egui::Context, id: u64, i: usize, src: &history::ImgSrc) -> Option<egui::TextureHandle> {
    let img = match src {
        history::ImgSrc::Mem(bytes) => xcap::image::load_from_memory(bytes).ok()?,
        history::ImgSrc::File(p) => xcap::image::open(p).ok()?,
    }
    .to_rgba8();
    let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
    Some(ctx.load_texture(format!("hist-{id}-{i}"), ci, Default::default()))
}

fn button_combo(ui: &mut egui::Ui, b: &mut MouseButton, ci: usize, si: usize) {
    let name = |b: MouseButton| match b {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    };
    egui::ComboBox::from_id_salt(("btn", ci, si)).width(70.0).selected_text(name(*b)).show_ui(ui, |ui| {
        for v in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            ui.selectable_value(b, v, name(v));
        }
    });
}

fn unique() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
}

fn paste_image() -> Result<String, String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let img = cb.get_image().map_err(|_| "No image on the clipboard (take a snip with Win+Shift+S)".to_string())?;
    let buf = xcap::image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())
        .ok_or("Invalid image on the clipboard")?;
    let dest = config::templates_dir().join(format!("{}.png", unique()));
    buf.save(&dest).map_err(|e| e.to_string())?;
    Ok(dest.to_string_lossy().to_string())
}

fn load_texture(ctx: &egui::Context, path: &str) -> Option<egui::TextureHandle> {
    let img = xcap::image::open(path).ok()?.to_rgba8();
    let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
    Some(ctx.load_texture(path, ci, Default::default()))
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("top").show(ui, |ui| self.top(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                Tab::Dictate => self.tab_dictate(ui),
                Tab::Speak => self.tab_speak(ui),
                Tab::Commands => self.tab_commands(ui),
                Tab::Agent => self.tab_agent(ui),
                Tab::History => self.tab_history(ui),
                Tab::Settings => self.tab_settings(ui),
                Tab::Log => self.tab_log(ui),
            });
        });
        if self.shared.recording.load(Ordering::Relaxed) || self.shared.pending.load(Ordering::Relaxed) > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        } else if self.shared.status().state != State::Ready || self.shared.speaking() {
            ctx.request_repaint_after(std::time::Duration::from_millis(300));
        } else if self.shared.finished.lock().unwrap().as_ref().is_some_and(|(t, _)| t.elapsed().as_secs() < 13) {
            // Tot de laatste melding weer verdwijnt
            ctx.request_repaint_after(std::time::Duration::from_millis(1000));
        }
        self.sync_config(&ctx);
    }
}
