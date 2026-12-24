//! Herkent spraakcommando's (verstuur-woord, stop-woord, macro's, AI-klik) in getranscribeerde tekst.
//! Elk trigger-veld mag meerdere alternatieven bevatten, gescheiden door komma's.

use crate::config::Config;

#[derive(Debug, PartialEq, Clone)]
pub enum Piece {
    Text(String),
    Send,
    Stop,
    Command(usize),
    /// "click on <beschrijving>": klik met behulp van AI op het beschreven element.
    AiClick(String),
    /// "hey computer, <taak>": de agent voert een taak in meerdere stappen uit.
    Agent(String),
}

#[derive(Clone)]
enum Kind {
    Piece(Piece),
    /// Alles na dit woord (tot het volgende commando) is de beschrijving.
    AiPrefix,
    /// Alles na dit woord (tot het einde) is een agent-taak.
    AgentPrefix,
}

/// Woorden (genormaliseerd) met hun byte-posities in de originele tekst.
fn tokenize(text: &str) -> Vec<(usize, usize, String)> {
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

fn clean_before(s: &str) -> String {
    s.trim_end().trim_end_matches([',', ';', ':', '-']).trim().to_string()
}

fn clean_instruction(s: &str) -> String {
    s.trim().trim_matches(|c: char| ".,!?;:".contains(c) || c.is_whitespace()).to_string()
}

pub fn parse(text: &str, cfg: &Config) -> Vec<Piece> {
    let mut triggers: Vec<(Vec<String>, Kind)> = Vec::new();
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

    let tokens = tokenize(text);
    let match_at = |i: usize| {
        triggers
            .iter()
            .find(|(words, _)| i + words.len() <= tokens.len() && words.iter().zip(&tokens[i..]).all(|(w, t)| *w == t.2))
    };
    // Einde van een commando, inclusief leestekens erna ("verstuur." -> niets over)
    let end_after = |last_token: usize| {
        let end = tokens[last_token].1;
        let rest = &text[end..];
        end + rest.len() - rest.trim_start_matches(|c: char| ".,!?;:".contains(c)).len()
    };

    let mut out = Vec::new();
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
        match kind {
            Kind::Piece(p) => {
                out.push(p.clone());
                cursor = end_after(i + n - 1);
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
                    out.push(Piece::AiClick(instr));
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
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_at_end() {
        let cfg = Config::default();
        assert_eq!(
            parse("Hi there, how are you? Send message.", &cfg),
            vec![Piece::Text("Hi there, how are you?".into()), Piece::Send]
        );
    }

    #[test]
    fn command_in_middle() {
        let cfg = Config::default();
        assert_eq!(
            parse("First line, new line. Second line", &cfg),
            vec![Piece::Text("First line".into()), Piece::Command(0), Piece::Text("Second line".into())]
        );
    }

    #[test]
    fn plain_text() {
        let cfg = Config::default();
        assert_eq!(parse("Just text.", &cfg), vec![Piece::Text("Just text.".into())]);
        assert_eq!(parse("Stop dictation", &cfg), vec![Piece::Stop]);
    }

    #[test]
    fn comma_alternatives() {
        let mut cfg = Config::default();
        cfg.send_word = "verstuur, vestuur , send".into();
        cfg.stop_word = "stop dicteren,stop".into();
        assert_eq!(parse("Hallo. Vestuur.", &cfg), vec![Piece::Text("Hallo.".into()), Piece::Send]);
        assert_eq!(parse("Klaar, send", &cfg), vec![Piece::Text("Klaar".into()), Piece::Send]);
        assert_eq!(parse("Stop.", &cfg), vec![Piece::Stop]);
    }

    #[test]
    fn agent_task() {
        let cfg = Config::default();
        assert_eq!(
            parse("Hey computer, open Spotify and send message to Bob.", &cfg),
            vec![Piece::Agent("open Spotify and send message to Bob".into())]
        );
    }

    #[test]
    fn ai_click() {
        let mut cfg = Config::default();
        cfg.send_word = "verstuur".into();
        assert_eq!(
            parse("Klik op de stuur knop bij VS Code.", &cfg),
            vec![Piece::AiClick("de stuur knop bij VS Code".into())]
        );
        assert_eq!(
            parse("Hallo daar. Click on the send button, verstuur", &cfg),
            vec![Piece::Text("Hallo daar.".into()), Piece::AiClick("the send button".into()), Piece::Send]
        );
    }
}
