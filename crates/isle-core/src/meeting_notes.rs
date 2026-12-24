// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! A call's notes: its recording cut into what each person said, the transcript, and what the AI is
//! asked to make of it (the minutes). Platform-free; isled records, transcribes and asks.

use std::collections::HashSet;

/// Recordings are 16 kHz mono.
pub const RATE: usize = 16_000;
/// Loudness is judged in frames this long.
const FRAME: usize = RATE * 30 / 1000;
/// Quietest frame level (RMS on the i16 scale) ever counted as speech: below it is digital silence.
const MIN_SPEECH: f32 = 60.0;
/// The loudest stretches must be this much over the noise floor for the recording to hold any speech.
const LOUDEST_OVER_NOISE: f32 = 2.0;
/// A frame counted as speech is at least this much over the noise floor.
const OVER_NOISE: f32 = 1.5;
/// A pause shorter than this keeps one utterance going: Whisper hears a sentence whole, with its context, far better
/// than its pieces.
const JOIN_GAP: usize = RATE * 2;
/// Shorter bursts (a cough, a click) are not speech.
const MIN_LEN: usize = RATE * 400 / 1000;
/// Whisper hears 30 s at a time; longer speech is cut.
const MAX_LEN: usize = RATE * 25;
/// Kept around each utterance, so the first and last syllables are not cut.
const PAD: usize = RATE * 200 / 1000;

/// Where someone spoke in a recording, in samples: `start..end`.
pub type Span = (usize, usize);

/// The stretches of `samples` with speech in them, by loudness over the recording's own noise floor.
pub fn utterances(samples: &[i16]) -> Vec<Span> {
    let levels: Vec<f32> = samples
        .chunks(FRAME)
        .map(|frame| {
            let sum: f64 = frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
            (sum / frame.len() as f64).sqrt() as f32
        })
        .collect();
    if levels.is_empty() {
        return Vec::new();
    }
    // The noise floor: the 20th percentile of frame levels (calls are mostly not this person talking).
    let mut sorted = levels.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[sorted.len() / 5];
    let loudest = sorted[sorted.len() * 99 / 100];
    if loudest < (floor * LOUDEST_OVER_NOISE).max(MIN_SPEECH) {
        return Vec::new();
    }
    // Halfway between the floor and the loudest, on a log scale: a quiet microphone (speech at 3× its noise) and a
    // loud one alike. Whisper's own voice detector drops what was only noise.
    let threshold = (floor.max(1.0) * loudest)
        .sqrt()
        .max(floor * OVER_NOISE)
        .max(MIN_SPEECH);

    let mut spans: Vec<Span> = Vec::new();
    for (index, &level) in levels.iter().enumerate() {
        if level < threshold {
            continue;
        }
        let (start, end) = (index * FRAME, ((index + 1) * FRAME).min(samples.len()));
        match spans.last_mut() {
            Some(last) if start - last.1 <= JOIN_GAP && end - last.0 <= MAX_LEN => last.1 = end,
            _ => spans.push((start, end)),
        }
    }
    spans
        .into_iter()
        .filter(|(start, end)| end - start >= MIN_LEN)
        .map(|(start, end)| (start.saturating_sub(PAD), (end + PAD).min(samples.len())))
        .collect()
}

/// `samples` made louder so their peak is near full scale (never quieter, at most 20×): a quiet microphone
/// heard as clearly as a loud one.
pub fn normalized(samples: &[i16]) -> Vec<i16> {
    let peak = samples
        .iter()
        .map(|&s| i32::from(s).abs())
        .max()
        .unwrap_or(0);
    if peak == 0 {
        return samples.to_vec();
    }
    let gain = (23_000.0 / peak as f32).clamp(1.0, 20.0);
    samples
        .iter()
        .map(|&s| (f32::from(s) * gain).round().clamp(-32768.0, 32767.0) as i16)
        .collect()
}

/// One thing said in the call.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: String,
    pub text: String,
    /// Said into this computer's microphone (the user), not heard from the others.
    pub mine: bool,
}

/// The words of `text`, lowercased, without punctuation.
fn words(text: &str) -> HashSet<String> {
    text.split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether a line from the microphone is only the others' voices coming back out of the speakers
/// (no headphones): heard from the others at about the same time, in mostly the same words.
fn echoes(mine: &Line, others: &[&Line]) -> bool {
    let said = words(&mine.text);
    others.iter().any(|other| {
        let near = other.start_ms <= mine.end_ms + 1000 && mine.start_ms <= other.end_ms + 1000;
        let heard = words(&other.text);
        let shared = said.intersection(&heard).count();
        near && !said.is_empty() && shared * 2 >= said.len()
    })
}

/// One person's lines this close together read as one: a pause for breath is not a new turn.
pub const SAME_TURN_MS: u64 = 2000;

/// The call's lines in time order, without empty ones or the microphone's echoes of the others, and one person's
/// lines in a row (each under [`SAME_TURN_MS`] after the last) joined into one.
pub fn merge(mut lines: Vec<Line>) -> Vec<Line> {
    lines.retain(|line| !line.text.trim().is_empty());
    let others: Vec<Line> = lines.iter().filter(|line| !line.mine).cloned().collect();
    let others: Vec<&Line> = others.iter().collect();
    lines.retain(|line| !line.mine || !echoes(line, &others));
    lines.sort_by_key(|line| line.start_ms);
    let mut turns: Vec<Line> = Vec::new();
    for line in lines {
        match turns.last_mut() {
            Some(turn)
                if turn.speaker == line.speaker && line.start_ms <= turn.end_ms + SAME_TURN_MS =>
            {
                turn.text = format!("{} {}", turn.text.trim(), line.text.trim());
                turn.end_ms = turn.end_ms.max(line.end_ms);
            }
            _ => turns.push(line),
        }
    }
    turns
}

/// `[mm:ss] Speaker: words`, a line each.
pub fn transcript(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|line| {
            let seconds = line.start_ms / 1000;
            let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
            let at = if h > 0 {
                format!("{h}:{m:02}:{s:02}")
            } else {
                format!("{m:02}:{s:02}")
            };
            format!("[{at}] {}: {}", line.speaker, line.text.trim())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The minutes without the `SPEAKERS: {…}` line the AI ends them with, and the names it gave each `Speaker N`.
pub fn speaker_names(minutes: &str) -> (String, Vec<(String, String)>) {
    let Some((head, tail)) = minutes.rsplit_once("SPEAKERS:") else {
        return (minutes.trim().to_owned(), Vec::new());
    };
    let names: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(tail.trim()).unwrap_or_default();
    let names = names
        .into_iter()
        .filter_map(|(label, name)| Some((label, name.as_str()?.trim().to_owned())))
        .filter(|(_, name)| !name.is_empty())
        .collect();
    (head.trim().to_owned(), names)
}

/// What the AI is asked, to turn a call's transcript into its minutes (MoM): Markdown laid out like a good Slack
/// post (bold section titles, points, tables), which the extension copies as rich text.
pub fn minutes_prompt(
    service: &str,
    date: &str,
    minutes: u64,
    me: &str,
    vocabulary: &str,
    participants: &str,
    transcript: &str,
) -> String {
    let participants = if participants.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n\nWho was in the call (from the invite, or typed in by {me}; some may not have come or spoken): {}. \
Name each Speaker N among them; one who speaks at length but is never called by name is most likely an invited \
person no other label was given. List participants from this list, those who spoke or were spoken to.",
            participants.trim()
        )
    };
    let vocabulary = if vocabulary.trim().is_empty() {
        String::new()
    } else {
        format!(
            " Names and terms used here, spelt right: {}; a word that sounds like one of them (\"cloud\" for \
\"Claude\") most likely is it.",
            vocabulary.trim()
        )
    };
    format!(
        "Below is an automatic transcript of a meeting on {service} ({date}, about {minutes} minutes). It may mix \
Indonesian, Javanese and English. \"{me}\" made the recording and reads these minutes; \"Speaker N\" are the \
others, told apart by voice automatically (it can be wrong). The transcript comes from speech recognition, so some \
words may be misheard.{vocabulary}

Name people: work out who each Speaker N is from the talk (someone greeted or addressed by name, introducing \
themselves, answering when called, saying what they own) and use that name everywhere, for {me} too. The automatic \
separation often splits one person into several Speaker N (a short \"yes\" or \"okay\" is easily given a label of \
its own): when the talk shows two labels are one person (one is called on and the other answers, the same update \
goes on), they are one participant. Count participants as people, not labels: an unnamed label that only \
interjects (a word, a short question) is most likely one of the named people, not someone more; count one as an \
extra person only when it gives an update of its own. Write \"Speaker N\" only where a name cannot be worked out.{participants}

Write the Minutes of Meeting in English, in Markdown, to paste into Slack. Bold section titles on their own line \
(**Title**, never # headings), short points (- ), **bold** for the few words that matter most, tables where a \
point has two parts. Concise and specific: names, numbers, dates as said. Follow this layout, leaving out a section \
with nothing to say:

**<A short title for the meeting>**
**{date} | {minutes} minutes**
Participants: <{me}, then each other person by name; those who cannot be named counted at the end, e.g. \
\"and 2 others\"; never a list of Speaker N>

**TL;DR**
<2 or 3 sentences: what the meeting was about and where it stands, the key open risk in **bold**.>

**<A title that fits what was presented or discussed, e.g. What has been built>**
- <point>

**Key concerns raised by <name>**
| Concern | Details |
|---|---|
| <concern> | <details> |

**Agreed rules and decisions**
- <decision>

**Action items**
| Owner | Action |
|---|---|
| <name> | <action> |

**Still open**
- <unanswered question>

**What concerns you**
<What was asked of you, or \"There was no explicit action item assigned to you.\", then where your input would \
matter, as points.>
**My take:** <one or two sentences: what to prioritise.>

Answer with the minutes only, no preamble and no code fence, then one last line: SPEAKERS: and a JSON object \
naming each Speaker N you could tell (the same name for labels that are one person), e.g. \
SPEAKERS: {{\"Speaker 1\": \"Romah\", \"Speaker 3\": \"Romah\"}}; {{}} if none. Do not make up anything that is not \
in the transcript.

Transcript:
{transcript}"
    )
}

/// A file name for the notes, from the call's start (`2026-12-23 10.05`) and service, without
/// characters a file name may not hold.
pub fn file_name(when: &str, service: &str) -> String {
    let service: String = service
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '\0'))
        .collect();
    let service = service.trim();
    let service = if service.is_empty() { "Call" } else { service };
    format!("{when} {service}.md")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_minutes_name_the_speakers() {
        let (minutes, names) = speaker_names(
            "**Daily**\nParticipants: Bima, Romah\n\nSPEAKERS: {\"Speaker 1\": \"Romah\", \"Speaker 3\": \"Romah\"}\n",
        );
        assert_eq!(minutes, "**Daily**\nParticipants: Bima, Romah");
        assert_eq!(
            names,
            [
                ("Speaker 1".to_owned(), "Romah".to_owned()),
                ("Speaker 3".to_owned(), "Romah".to_owned())
            ]
        );
        assert_eq!(speaker_names("no line").1, []);
    }

    fn tone(seconds: f32, level: i16) -> Vec<i16> {
        let n = (seconds * RATE as f32) as usize;
        (0..n)
            .map(|i| if i % 2 == 0 { level } else { -level })
            .collect()
    }

    #[test]
    fn finds_speech_over_the_noise_floor() {
        let mut audio = tone(2.0, 20);
        audio.extend(tone(1.5, 5000));
        audio.extend(tone(0.5, 20)); // a short pause: the same utterance
        audio.extend(tone(1.0, 5000));
        audio.extend(tone(3.0, 20));
        audio.extend(tone(0.1, 5000)); // a click
        audio.extend(tone(2.0, 20));
        let spans = utterances(&audio);
        assert_eq!(spans.len(), 1, "{spans:?}");
        let (start, end) = spans[0];
        assert!((start as f32 / RATE as f32 - 1.8).abs() < 0.05);
        assert!((end as f32 / RATE as f32 - 5.2).abs() < 0.05);
    }

    #[test]
    fn hears_a_quiet_microphone() {
        // A real call's microphone: noise at ~150, speech at no more than ~450.
        let mut audio = tone(5.0, 150);
        audio.extend(tone(2.0, 420));
        audio.extend(tone(4.0, 150));
        audio.extend(tone(1.5, 380));
        audio.extend(tone(5.0, 150));
        assert_eq!(utterances(&audio).len(), 2);
        // Only noise, however loud: none.
        assert!(utterances(&tone(10.0, 400)).is_empty());
    }

    #[test]
    fn cuts_long_speech_for_whisper() {
        let mut audio = tone(30.0, 20);
        audio.extend(tone(70.0, 5000));
        let spans = utterances(&audio);
        assert!(spans.len() >= 3);
        assert!(spans.iter().all(|(s, e)| e - s <= MAX_LEN + 2 * PAD));
        assert!(utterances(&[]).is_empty());
        assert!(utterances(&tone(5.0, 0)).is_empty());
    }

    #[test]
    fn makes_a_quiet_recording_louder() {
        assert_eq!(normalized(&[100, -1150, 0]), vec![2000, -23000, 0]);
        // Never more than 20×, never quieter.
        assert_eq!(normalized(&[10, -10]), vec![200, -200]);
        assert_eq!(normalized(&[30000, -100]), vec![30000, -100]);
        assert!(normalized(&[]).is_empty());
    }

    fn line(start: u64, speaker: &str, text: &str, mine: bool) -> Line {
        Line {
            start_ms: start,
            end_ms: start + 2000,
            speaker: speaker.into(),
            text: text.into(),
            mine,
        }
    }

    #[test]
    fn drops_the_microphones_echo_and_sorts() {
        let lines = vec![
            line(5000, "Me", "Oke, saya cek dulu ya", true),
            line(1000, "Speaker 1", "Besok deploy jam sepuluh pagi", false),
            line(1200, "Me", "besok deploy jam sepuluh", true),
            line(9000, "Speaker 1", "  ", false),
        ];
        let merged = merge(lines);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].speaker, "Speaker 1");
        assert_eq!(merged[1].text, "Oke, saya cek dulu ya");
    }

    #[test]
    fn joins_one_persons_lines_in_a_row() {
        let mut lines = vec![
            line(0, "Me", "Itu nanti akan", true),
            line(3000, "Me", "ngebantu kita", true),
            line(9000, "Me", "Next topic.", true),
            line(11_500, "Speaker 1", "Oke", false),
            line(12_000, "Me", "Sip", true),
        ];
        // 3000 starts 1 s after the first ends (2000); 9000 starts 4 s after the second (5000).
        lines[1].end_ms = 5000;
        let merged = merge(lines);
        let said: Vec<&str> = merged.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            said,
            ["Itu nanti akan ngebantu kita", "Next topic.", "Oke", "Sip"]
        );
        assert_eq!(merged[0].end_ms, 5000);
    }

    #[test]
    fn writes_the_transcript() {
        let lines = vec![
            line(65_000, "Me", " Halo ", true),
            line(3_725_000, "Speaker 2", "Matur nuwun", false),
        ];
        assert_eq!(
            transcript(&lines),
            "[01:05] Me: Halo\n[1:02:05] Speaker 2: Matur nuwun"
        );
    }

    #[test]
    fn names_the_file_safely() {
        assert_eq!(
            file_name("2026-12-23 10.05", "Google Meet"),
            "2026-12-23 10.05 Google Meet.md"
        );
        assert_eq!(
            file_name("2026-12-23 10.05", "a/b:c"),
            "2026-12-23 10.05 abc.md"
        );
        assert_eq!(
            file_name("2026-12-23 10.05", " "),
            "2026-12-23 10.05 Call.md"
        );
        let prompt = minutes_prompt(
            "Slack",
            "23 December 2026",
            12,
            "Bima",
            "Claude, EdgeProp",
            "Romah, Rafif",
            "[00:01] Bima: {hi}",
        );
        assert!(prompt.contains("spelt right: Claude, EdgeProp;"));
        assert!(
            prompt.contains("typed in by Bima; some may not have come or spoken): Romah, Rafif.")
        );
        let bare = minutes_prompt("Slack", "today", 1, "Bima", " ", "", "x");
        assert!(!bare.contains("spelt right"));
        assert!(!bare.contains("Who was in the call"));
        assert!(prompt.contains("[00:01] Bima: {hi}"));
        assert!(prompt.contains("**23 December 2026 | 12 minutes**"));
    }
}
