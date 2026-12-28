//! Herkent spraakcommando's (verstuur-woord, stop-woord, macro's, AI-klik) in getranscribeerde tekst.
//! Elk trigger-veld mag meerdere alternatieven bevatten, gescheiden door komma's.
//!
//! - Na het commandowoord ("command" / "commando") volgt altijd een commando.
//! - Na het schrijfwoord ("write" / "schrijf") volgt altijd letterlijke tekst (tot het volgende commandowoord).
//! - Overige tekst is letterlijke tekst in de stand "Always text" (`CommandDetection::Explicit`);
//!   de standen Commands en Conversation routes de engine via plan.rs.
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

/// Vrije tekst (niet na commando- of schrijfwoord). Alleen de stand "Always text"
/// (Explicit) komt hier in productie bij de engine vandaan; die typt vrije tekst
/// letterlijk. Commands en Conversation routes de engine via plan.rs.
fn parse_free(text: &str) -> Vec<Piece> {
    let t = text.trim();
    if t.is_empty() { vec![] } else { vec![Piece::Text(t.to_string())] }
}

/// Tekst na het commandowoord: er volgt altijd een commando.
fn parse_command(text: &str, cfg: &Config, trig: &[Trigger]) -> Vec<Piece> {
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
            out.extend(parse_free(&text[rest_start..]));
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
    parse_from(text, cfg, Carry::None).0
}

/// Ontleed een stuk herkende tekst. `carry` komt van het vorige stuk (zelfde opname).
pub fn parse_from(text: &str, cfg: &Config, carry: Carry) -> (Vec<Piece>, Carry) {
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
            Carry::None => out.extend(parse_free(part)),
            Carry::Write => {
                let t = clean_literal(part);
                if !t.is_empty() {
                    out.push(Piece::Text(t));
                }
            }
            Carry::Command => out.extend(parse_command(part, cfg, &trig)),
        }
        // Alleen het laatste stuk telt: eindigde de tekst direct na "commando"/"schrijf"?
        next = if empty { k } else { Carry::None };
    }
    (out, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests voor de stand "Always text" (Explicit): vrije tekst wordt letterlijk getypt,
    /// commando's alleen na het commandowoord. Deze woorden gebruiken de tests; zet ze
    /// expliciet, zodat ze niet van de standaardinstellingen afhangen.
    fn cfg() -> Config {
        let mut c = Config { command_detection: CommandDetection::Explicit, ..Config::default() };
        c.send_word = "send message".into();
        c.stop_word = "stop dictation".into();
        c.write_words = "write, schrijf".into();
        c.commands[1].phrase = "select all".into();
        c
    }

    #[test]
    fn free_text_is_typed_literally() {
        let cfg = cfg();
        assert_eq!(parse("Just text.", &cfg), vec![Piece::Text("Just text.".into())]);
        // Ook commando-achtige zinnen zijn zonder commandowoord gewoon tekst
        assert_eq!(
            parse("Hi there, how are you? Send message.", &cfg),
            vec![Piece::Text("Hi there, how are you? Send message.".into())]
        );
        assert_eq!(
            parse("First line, new line. Second line", &cfg),
            vec![Piece::Text("First line, new line. Second line".into())]
        );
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
        // Alle alternatieven werken na het commandowoord
        assert_eq!(parse("Commando verstuur.", &cfg), vec![Piece::Send]);
        assert_eq!(parse("Commando vestuur.", &cfg), vec![Piece::Send]);
        assert_eq!(parse("Commando send.", &cfg), vec![Piece::Send]);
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
        let cfg = cfg();
        // Zonder commandowoord: alles tekst
        assert_eq!(parse("Thanks. Send message.", &cfg), vec![Piece::Text("Thanks. Send message.".into())]);
        assert_eq!(parse("Thanks. Command send message.", &cfg), vec![Piece::Text("Thanks.".into()), Piece::Send]);
        assert_eq!(
            parse("Commando, klik op de stuur knop", &cfg),
            vec![Piece::AiClick("de stuur knop".into(), How::Left)]
        );
        // Onbekend commando -> agent (of Unknown)
        assert_eq!(parse("Command open Spotify.", &cfg), vec![Piece::Agent("open Spotify".into())]);
        let mut quiet = cfg.clone();
        quiet.unknown_command_to_agent = false;
        assert_eq!(parse("Command open Spotify.", &quiet), vec![Piece::Unknown("open Spotify".into())]);
        // "the command line" midden in een zin is tekst
        assert_eq!(parse("Use the command line", &cfg), vec![Piece::Text("Use the command line".into())]);
    }

    #[test]
    fn carry_over_pause() {
        let cfg = cfg();
        let (p, c) = parse_from("Hallo. Commando.", &cfg, Carry::None);
        assert_eq!((p, c), (vec![Piece::Text("Hallo.".into())], Carry::Command));
        let (p, c) = parse_from("Select all.", &cfg, c);
        assert_eq!((p, c), (vec![Piece::Command(1)], Carry::None));
        let (_, c) = parse_from("Schrijf", &cfg, Carry::None);
        assert_eq!(c, Carry::Write);
        let (p, _) = parse_from("send message", &cfg, c);
        assert_eq!(p, vec![Piece::Text("send message".into())]);
    }
}
