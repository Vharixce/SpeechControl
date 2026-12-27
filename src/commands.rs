//! Herkent spraakcommando's (verstuur-woord, stop-woord, macro's, AI-klik) in getranscribeerde tekst.
//! Elk trigger-veld mag meerdere alternatieven bevatten, gescheiden door komma's.
//!
//! - Na het commandowoord ("command" / "commando") volgt altijd een commando.
//! - Na het schrijfwoord ("write" / "schrijf") volgt altijd letterlijke tekst (tot het volgende commandowoord).
//! - Overige tekst: afhankelijk van `CommandDetection` alleen tekst, herkennen aan de zinnen,
//!   of herkennen en een AI laten beslissen of het als commando bedoeld was.
//! - De stand "alles is een commando" (`CommandDetection::Commands`) staat in plan.rs.

use crate::config::{CommandDetection, Config};
use crate::direct::{self, How};
use crate::plan;

#[derive(Debug, PartialEq, Clone)]
pub enum Piece {
    Text(String),
    Send,
    Stop,
    Command(usize),
    /// "click on <beschrijving>": klik met behulp van AI op het beschreven element.
    AiClick(String, How),
    /// Klik waar de muis nu staat.
    ClickHere(How),
    /// Toetscombinatie(s), zoals "ctrl+a, backspace".
    Keys(String),
    /// Stappen van het muiswiel, positief = omlaag.
    Scroll(i32),
    /// "hey computer, <taak>": de agent voert een taak in meerdere stappen uit.
    Agent(String),
    /// Een informatieve vraag of gespreksturn; nooit een actie op de pc.
    Chat(String),
    /// Na het commandowoord, maar niet herkend (en niet naar de agent gestuurd).
    Unknown(String),
    /// Geen opdracht en geen tekst om te typen ("oh my god").
    Ignored(String),
}

/// Wat er na het einde van een stuk tekst nog "openstaat": zei je alleen "commando" of
/// "schrijf" en daarna een pauze, dan geldt dat voor het volgende stuk.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Carry {
    #[default]
    None,
    Command,
    Write,
}

pub type Trigger = (Vec<String>, Kind);

#[derive(Clone, Debug)]
pub enum Kind {
    Piece(Piece),
    /// Alles na dit woord (tot het volgende commando) is de beschrijving.
    AiPrefix,
    /// Alles na dit woord (tot het einde) is een agent-taak.
    AgentPrefix,
}

/// Een mogelijk commando in vrije tekst, voor de AI om over te beslissen.
#[derive(Clone, Debug)]
pub struct Occurrence {
    /// Byte-positie in het tekststuk.
    pub start: usize,
    pub end: usize,
    /// Wat het commando doet (voor de AI).
    pub meaning: String,
}

/// Woorden (genormaliseerd) met hun byte-posities in de originele tekst.
pub fn tokenize(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices() {
        if c.is_alphanumeric() {
            if start.is_none() {
                start = Some(i);
            }
        } else if let Some(s) = start.take() {
            out.push((s, i, normalize(&text[s..i])));
        }
    }
    if let Some(s) = start {
        out.push((s, text.len(), normalize(&text[s..])));
    }
    out
}

fn normalize(w: &str) -> String {
    w.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            c => c,
        })
        .collect()
}

/// Splits "verstuur, send message" in alternatieven, elk als lijst van woorden.
pub fn alternatives(field: &str) -> Vec<Vec<String>> {
    field
        .split(',')
        .map(|p| tokenize(p).into_iter().map(|t| t.2).collect::<Vec<_>>())
        .filter(|w| !w.is_empty())
        .collect()
}

pub fn clean_before(s: &str) -> String {
    s.trim_end().trim_end_matches([',', ';', ':', '-']).trim().to_string()
}

pub fn clean_instruction(s: &str) -> String {
    s.trim().trim_matches(|c: char| ".,!?;:".contains(c) || c.is_whitespace()).to_string()
}

/// Letterlijke tekst na "schrijf": alleen leestekens/spaties vooraan weghalen.
pub fn clean_literal(s: &str) -> String {
    clean_before(s.trim_start_matches(|c: char| ",;:-".contains(c) || c.is_whitespace()))
}

pub fn triggers(cfg: &Config) -> Vec<Trigger> {
    let mut triggers: Vec<Trigger> = Vec::new();
    let mut add = |field: &str, k: Kind| {
        for w in alternatives(field) {
            triggers.push((w, k.clone()));
        }
    };
    add(&cfg.send_word, Kind::Piece(Piece::Send));
    add(&cfg.stop_word, Kind::Piece(Piece::Stop));
    for (i, c) in cfg.commands.iter().enumerate() {
        if c.enabled {
            add(&c.phrase, Kind::Piece(Piece::Command(i)));
        }
    }
    add(&cfg.ai_click_words, Kind::AiPrefix);
    add(&cfg.agent_words, Kind::AgentPrefix);
    // Langste zinnen eerst, zodat "verstuur alles" voor "verstuur" gaat
    triggers.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    triggers
}

pub fn words_at(tokens: &[(usize, usize, String)], i: usize, words: &[String]) -> bool {
    i + words.len() <= tokens.len() && words.iter().zip(&tokens[i..]).all(|(w, t)| *w == t.2)
}

/// Einde na token `last`, inclusief leestekens erna ("verstuur." -> niets over).
fn end_after(text: &str, tokens: &[(usize, usize, String)], last: usize) -> usize {
    let end = tokens[last].1;
    let rest = &text[end..];
    end + rest.len() - rest.trim_start_matches(|c: char| ".,!?;:".contains(c)).len()
}

fn meaning(kind: &Kind, cfg: &Config) -> String {
    match kind {
        Kind::Piece(Piece::Send) => format!("send the message (presses {})", cfg.send_keys),
        Kind::Piece(Piece::Stop) => "stop dictation".into(),
        Kind::Piece(Piece::Command(i)) => {
            format!("run the macro \"{}\"", cfg.commands.get(*i).map(|c| c.phrase.as_str()).unwrap_or(""))
        }
        Kind::AiPrefix => "click on something on the screen (the words after it describe what)".into(),
        Kind::AgentPrefix => "let the AI agent do a task on the computer (the rest is the task)".into(),
        _ => String::new(),
    }
}

/// Zoekt commando's aan de hand van de ingestelde zinnen.
/// `allow`: alleen commando's die op deze token-posities beginnen tellen (na het oordeel van de AI).
fn parse_phrases(
    text: &str,
    cfg: &Config,
    trig: &[Trigger],
    allow: Option<&[usize]>,
) -> (Vec<Piece>, Vec<Occurrence>) {
    let tokens = tokenize(text);
    let match_at = |i: usize| {
        if allow.is_some_and(|a| !a.contains(&tokens[i].0)) {
            return None;
        }
        trig.iter().find(|(words, _)| words_at(&tokens, i, words))
    };

    let mut out = Vec::new();
    let mut occ = Vec::new();
    let mut cursor = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let Some((words, kind)) = match_at(i) else {
            i += 1;
            continue;
        };
        let before = clean_before(&text[cursor..tokens[i].0]);
        if !before.is_empty() {
            out.push(Piece::Text(before));
        }
        let n = words.len();
        occ.push(Occurrence { start: tokens[i].0, end: tokens[i + n - 1].1, meaning: meaning(kind, cfg) });
        match kind {
            Kind::Piece(p) => {
                out.push(p.clone());
                cursor = end_after(text, &tokens, i + n - 1);
                i += n;
            }
            Kind::AgentPrefix => {
                // De hele rest is de taak (daarin worden geen andere commando's gezocht)
                let task = clean_instruction(&text[tokens[i + n - 1].1..]);
                if !task.is_empty() {
                    out.push(Piece::Agent(task));
                }
                cursor = text.len();
                i = tokens.len();
            }
            Kind::AiPrefix => {
                // Beschrijving loopt tot het volgende commando of het einde
                let start = tokens[i + n - 1].1;
                let mut j = i + n;
                while j < tokens.len() && match_at(j).is_none() {
                    j += 1;
                }
                let stop = if j < tokens.len() { tokens[j].0 } else { text.len() };
                let instr = clean_instruction(&text[start..stop]);
                if !instr.is_empty() {
                    out.push(Piece::AiClick(instr, How::Left));
                }
                cursor = stop;
                i = j;
            }
        }
    }
    let rest = text[cursor..].trim();
    if !rest.is_empty() {
        out.push(Piece::Text(rest.to_string()));
    }
    (out, occ)
}

/// Vrije tekst (niet na commando- of schrijfwoord), volgens de gekozen herkenning.
/// `judge` krijgt het tekststuk en de mogelijke commando's en geeft terug welke
/// (indexen in de lijst) echt als commando bedoeld zijn; `None` = geen oordeel (fout).
fn parse_free(text: &str, cfg: &Config, trig: &[Trigger], judge: &mut Judge) -> Vec<Piece> {
    if cfg.command_detection == CommandDetection::Explicit {
        let t = text.trim();
        return if t.is_empty() { vec![] } else { vec![Piece::Text(t.to_string())] };
    }
    // "press enter" als los zinsdeel is altijd een toets, ook zonder dat het bij de eigen zinnen staat
    let (text, keys) = plan::split_keys(text, cfg);
    let mut out = match cfg.command_detection {
        CommandDetection::Explicit | CommandDetection::Commands | CommandDetection::Phrases => parse_phrases(text, cfg, trig, None).0,
        CommandDetection::Conversation => plan::conversation(text, cfg),
        CommandDetection::Ai => {
            let (pieces, occ) = parse_phrases(text, cfg, trig, None);
            match if occ.is_empty() { None } else { judge(text, &occ) } {
                Some(chosen) => {
                    let allow: Vec<usize> = chosen.iter().filter_map(|&k| occ.get(k)).map(|o| o.start).collect();
                    parse_phrases(text, cfg, trig, Some(&allow)).0
                }
                None => pieces,
            }
        }
    };
    out.extend(keys);
    out
}

pub type Judge<'a> = dyn FnMut(&str, &[Occurrence]) -> Option<Vec<usize>> + 'a;

/// Tekst na het commandowoord: er volgt altijd een commando.
fn parse_command(text: &str, cfg: &Config, trig: &[Trigger], judge: &mut Judge) -> Vec<Piece> {
    let tokens = tokenize(text);
    if tokens.is_empty() {
        return vec![];
    }
    let Some((words, kind)) = trig.iter().find(|(w, _)| words_at(&tokens, 0, w)) else {
        // "command press enter": meteen, zonder de agent
        let words: Vec<&str> = tokens.iter().map(|t| t.2.as_str()).collect();
        if let Some((combo, _)) = direct::keys(&words) {
            return vec![Piece::Keys(combo)];
        }
        if let Some(n) = direct::scroll(&words) {
            return vec![Piece::Scroll(n)];
        }
        let what = clean_instruction(text);
        return if cfg.unknown_command_to_agent { vec![Piece::Agent(what)] } else { vec![Piece::Unknown(what)] };
    };
    let n = words.len();
    let after = &text[tokens[n - 1].1..];
    match kind {
        Kind::Piece(p) => {
            let mut out = vec![p.clone()];
            let rest_start = end_after(text, &tokens, n - 1);
            out.extend(parse_free(&text[rest_start..], cfg, trig, judge));
            out
        }
        Kind::AiPrefix => {
            let instr = clean_instruction(after);
            if instr.is_empty() { vec![] } else { vec![Piece::AiClick(instr, How::Left)] }
        }
        Kind::AgentPrefix => {
            let task = clean_instruction(after);
            if task.is_empty() { vec![] } else { vec![Piece::Agent(task)] }
        }
    }
}

/// Zonder AI (voor tests en eenvoudig gebruik).
#[cfg(test)]
pub fn parse(text: &str, cfg: &Config) -> Vec<Piece> {
    parse_from(text, cfg, Carry::None, &mut |_, _| None).0
}

/// Ontleed een stuk herkende tekst. `carry` komt van het vorige stuk (zelfde opname).
pub fn parse_from(text: &str, cfg: &Config, carry: Carry, judge: &mut Judge) -> (Vec<Piece>, Carry) {
    if cfg.command_detection == CommandDetection::Conversation {
        return (plan::conversation(text, cfg), Carry::None);
    }
    let trig = triggers(cfg);
    let cmd_words = alternatives(&cfg.command_words);
    let write_words = alternatives(&cfg.write_words);
    let tokens = tokenize(text);
    // Een commando-/schrijfwoord telt alleen aan het begin of na een leesteken,
    // zodat "the command line" of "ik schrijf je morgen" gewone tekst blijft.
    let at_boundary = |i: usize| {
        let before = text[..tokens[i].0].trim_end();
        before.is_empty() || before.ends_with(['.', '!', '?', ',', ';', ':', '\n'])
    };
    let longest = |list: &[Vec<String>], i: usize| list.iter().filter(|w| words_at(&tokens, i, w)).map(|w| w.len()).max();

    // Opsplitsen in stukken: (soort, begin, eind)
    let mut segs: Vec<(Carry, usize, usize)> = Vec::new();
    let mut kind = carry;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        if at_boundary(i) {
            let found = match longest(&cmd_words, i) {
                Some(n) => Some((Carry::Command, n)),
                // In letterlijke tekst stopt alleen het commandowoord de tekst
                None if kind != Carry::Write => longest(&write_words, i).map(|n| (Carry::Write, n)),
                None => None,
            };
            if let Some((k, n)) = found {
                segs.push((kind, start, tokens[i].0));
                kind = k;
                start = end_after(text, &tokens, i + n - 1);
                i += n;
                continue;
            }
        }
        i += 1;
    }
    segs.push((kind, start, text.len()));

    let mut out = Vec::new();
    let mut next = Carry::None;
    for (k, s, e) in segs {
        let part = &text[s..e];
        let empty = clean_instruction(part).is_empty();
        match k {
            Carry::None => out.extend(parse_free(part, cfg, &trig, judge)),
            Carry::Write => {
                let t = clean_literal(part);
                if !t.is_empty() {
                    out.push(Piece::Text(t));
                }
            }
            Carry::Command => out.extend(parse_command(part, cfg, &trig, judge)),
        }
        // Alleen het laatste stuk telt: eindigde de tekst direct na "commando"/"schrijf"?
        next = if empty { k } else { Carry::None };
    }
    (out, next)
}

/// Vraag voor de AI: welke van de gemarkeerde zinnen zijn als commando bedoeld?
pub fn ai_prompt(text: &str, occ: &[Occurrence]) -> String {
    let mut marked = String::new();
    let mut last = 0;
    for (n, o) in occ.iter().enumerate() {
        marked.push_str(&text[last..o.start]);
        marked.push_str(&format!("[#{}]", n + 1));
        last = o.start;
    }
    marked.push_str(&text[last..]);
    let list: Vec<String> = occ
        .iter()
        .enumerate()
        .map(|(n, o)| format!("#{}: \"{}\" = {}", n + 1, &text[o.start..o.end], o.meaning))
        .collect();
    format!(
        "Someone is dictating with their voice. What they say is typed as text, but some phrases can also be voice \
         commands for the computer. In the transcript below, each phrase that might be a command is marked with [#n] \
         right before it.\n\nTranscript: \"{marked}\"\n\nPossible commands:\n{}\n\n\
         For each one, decide whether the speaker meant it as a command, or as normal words that belong in the text \
         they are writing. Tips: if the sentence would be broken or incomplete without the phrase, it is text \
         (\"Can you send message to Bob?\" is text). Commands are usually said on their own, at the end, after a \
         full sentence (\"Thanks, see you. Send message.\" ends with a command). When unsure, choose text.\n\
         Answer with JSON only: {{\"decisions\": [{{\"n\": 1, \"why\": \"short reason\", \"command\": true or false}}]}}",
        list.join("\n")
    )
}

/// Leest {"decisions":[{"n":1,"command":true}]} of {"commands":[1,3]} -> indexen (vanaf 0).
pub fn parse_ai_answer(answer: &str, count: usize) -> Option<Vec<usize>> {
    let a = answer.find('{')?;
    let b = answer.rfind('}')?;
    let v: serde_json::Value = serde_json::from_str(answer.get(a..=b)?).ok()?;
    if let Some(d) = v.get("decisions").and_then(|d| d.as_array()) {
        let truthy = |x: Option<&serde_json::Value>| match x {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::String(s)) => s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("yes"),
            _ => false,
        };
        return Some(
            d.iter()
                .filter(|e| truthy(e.get("command")))
                .filter_map(|e| e.get("n").and_then(|n| n.as_u64()))
                .filter(|&n| n >= 1 && (n as usize) <= count)
                .map(|n| n as usize - 1)
                .collect(),
        );
    }
    let arr = v.get("commands")?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.trim_start_matches('#').parse().ok())))
            .filter(|&n| n >= 1 && (n as usize) <= count)
            .map(|n| n as usize - 1)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deze tests gaan over de stand die commando's aan de zinnen herkent.
    fn cfg() -> Config {
        let mut c = Config { command_detection: CommandDetection::Phrases, ..Config::default() };
        // Deze woorden gebruiken de tests; zet ze expliciet, zodat ze niet van de standaardinstellingen afhangen.
        c.send_word = "send message".into();
        c.stop_word = "stop dictation".into();
        c.write_words = "write, schrijf".into();
        c.commands[1].phrase = "select all".into();
        c
    }

    #[test]
    fn send_at_end() {
        let cfg = cfg();
        assert_eq!(
            parse("Hi there, how are you? Send message.", &cfg),
            vec![Piece::Text("Hi there, how are you?".into()), Piece::Send]
        );
    }

    #[test]
    fn command_in_middle() {
        let cfg = cfg();
        assert_eq!(
            parse("First line, new line. Second line", &cfg),
            vec![Piece::Text("First line".into()), Piece::Command(0), Piece::Text("Second line".into())]
        );
    }

    #[test]
    fn plain_text() {
        let cfg = cfg();
        assert_eq!(parse("Just text.", &cfg), vec![Piece::Text("Just text.".into())]);
        assert_eq!(parse("Stop dictation", &cfg), vec![Piece::Stop]);
    }

    #[test]
    fn conversation_mode_bypasses_command_parsing() {
        let mut cfg = cfg();
        cfg.command_detection = CommandDetection::Conversation;
        assert_eq!(parse("Type hello", &cfg), vec![Piece::Chat("Type hello".into())]);
        assert_eq!(parse("Press enter", &cfg), vec![Piece::Chat("Press enter".into())]);
    }

    #[test]
    fn comma_alternatives() {
        let mut cfg = cfg();
        cfg.send_word = "verstuur, vestuur , send".into();
        cfg.stop_word = "stop dicteren,stop".into();
        assert_eq!(parse("Hallo. Vestuur.", &cfg), vec![Piece::Text("Hallo.".into()), Piece::Send]);
        assert_eq!(parse("Klaar, send", &cfg), vec![Piece::Text("Klaar".into()), Piece::Send]);
        assert_eq!(parse("Stop.", &cfg), vec![Piece::Stop]);
    }

    #[test]
    fn agent_task() {
        let cfg = cfg();
        assert_eq!(
            parse("Hey computer, open Spotify and send message to Bob.", &cfg),
            vec![Piece::Agent("open Spotify and send message to Bob".into())]
        );
    }

    #[test]
    fn ai_click() {
        let mut cfg = cfg();
        cfg.send_word = "verstuur".into();
        assert_eq!(
            parse("Klik op de stuur knop bij VS Code.", &cfg),
            vec![Piece::AiClick("de stuur knop bij VS Code".into(), How::Left)]
        );
        assert_eq!(
            parse("Hallo daar. Click on the send button, verstuur", &cfg),
            vec![Piece::Text("Hallo daar.".into()), Piece::AiClick("the send button".into(), How::Left), Piece::Send]
        );
    }

    #[test]
    fn write_is_literal() {
        let mut cfg = cfg();
        cfg.send_word = "verstuur".into();
        // Na "schrijf" wordt "verstuur" gewoon getypt, tot het commandowoord.
        assert_eq!(
            parse("Schrijf: ik verstuur het morgen. Commando verstuur.", &cfg),
            vec![Piece::Text("ik verstuur het morgen.".into()), Piece::Send]
        );
        assert_eq!(parse("Write select all of it", &cfg), vec![Piece::Text("select all of it".into())]);
        // Midden in een zin is "schrijf" gewoon tekst
        assert_eq!(parse("Ik schrijf je morgen", &cfg), vec![Piece::Text("Ik schrijf je morgen".into())]);
    }

    #[test]
    fn command_word() {
        let mut cfg = cfg();
        cfg.command_detection = CommandDetection::Explicit;
        // Zonder commandowoord: alles tekst
        assert_eq!(parse("Thanks. Send message.", &cfg), vec![Piece::Text("Thanks. Send message.".into())]);
        assert_eq!(parse("Thanks. Command send message.", &cfg), vec![Piece::Text("Thanks.".into()), Piece::Send]);
        assert_eq!(
            parse("Commando, klik op de stuur knop", &cfg),
            vec![Piece::AiClick("de stuur knop".into(), How::Left)]
        );
        // Onbekend commando -> agent (of Unknown)
        assert_eq!(parse("Command open Spotify.", &cfg), vec![Piece::Agent("open Spotify".into())]);
        cfg.unknown_command_to_agent = false;
        assert_eq!(parse("Command open Spotify.", &cfg), vec![Piece::Unknown("open Spotify".into())]);
        // "the command line" midden in een zin is tekst
        assert_eq!(parse("Use the command line", &cfg), vec![Piece::Text("Use the command line".into())]);
    }

    #[test]
    fn carry_over_pause() {
        let cfg = cfg();
        let mut no = |_: &str, _: &[Occurrence]| None;
        let (p, c) = parse_from("Hallo. Commando.", &cfg, Carry::None, &mut no);
        assert_eq!((p, c), (vec![Piece::Text("Hallo.".into())], Carry::Command));
        let (p, c) = parse_from("Select all.", &cfg, c, &mut no);
        assert_eq!((p, c), (vec![Piece::Command(1)], Carry::None));
        let (_, c) = parse_from("Schrijf", &cfg, Carry::None, &mut no);
        assert_eq!(c, Carry::Write);
        let (p, _) = parse_from("send message", &cfg, c, &mut no);
        assert_eq!(p, vec![Piece::Text("send message".into())]);
    }

    #[test]
    fn ai_decides() {
        let mut cfg = cfg();
        cfg.command_detection = CommandDetection::Ai;
        let text = "I will send message to Bob. Thanks. Send message.";
        let mut seen = 0;
        let mut judge = |t: &str, occ: &[Occurrence]| {
            seen = occ.len();
            assert!(ai_prompt(t, occ).contains("[#2]Send message"));
            assert_eq!(parse_ai_answer("{\"commands\": [2]}", occ.len()), Some(vec![1]));
            parse_ai_answer(
                "```json\n{\"decisions\": [{\"n\": 1, \"why\": \"part of sentence\", \"command\": false}, \
                 {\"n\": 2, \"why\": \"on its own\", \"command\": true}]}\n```",
                occ.len(),
            )
        };
        let (p, _) = parse_from(text, &cfg, Carry::None, &mut judge);
        assert_eq!(seen, 2);
        assert_eq!(p, vec![Piece::Text("I will send message to Bob. Thanks.".into()), Piece::Send]);
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// Echte AI-gok met de opgeslagen instellingen (Mistral-key). Klikt of typt niets.
    #[test]
    #[ignore]
    fn ai_guess_real() {
        let mut cfg = Config::load();
        cfg.command_detection = CommandDetection::Ai;
        cfg.vision_provider = crate::config::VisionProvider::Mistral;
        cfg.send_word = "verstuur, send message".into();
        let cases = [
            ("Ik verstuur het pakketje morgen naar je toe.", false),
            ("Oké, tot morgen. Verstuur.", true),
            ("Can you send message to the team about the meeting?", false),
            ("See you tomorrow, send message", true),
            ("Je moet even klikken op de knop rechtsboven als je klaar bent.", false),
            ("Please don't send message threads to the whole company anymore.", false),
            ("Dat is alles voor vandaag, groetjes Alex. Verstuur", true),
            ("Hoe verstuur ik een bestand via WeTransfer?", false),
            ("Om het te openen moet je klik op het icoontje doen.", false),
        ];
        for (text, expect_cmd) in cases {
            let mut judge = |seg: &str, occ: &[Occurrence]| {
                let a = crate::api::vision(&cfg, &ai_prompt(seg, occ), &[]);
                println!("   AI: {a:?}");
                parse_ai_answer(&a.ok()?, occ.len())
            };
            let (p, _) = parse_from(text, &cfg, Carry::None, &mut judge);
            let has_cmd = p.iter().any(|x| !matches!(x, Piece::Text(_)));
            println!("{text:?} -> {p:?}");
            assert_eq!(has_cmd, expect_cmd, "{text}");
        }
    }
}
