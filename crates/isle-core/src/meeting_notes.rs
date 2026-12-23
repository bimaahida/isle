// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! A call's notes: its recording cut into what each person said, the transcript, and what the AI is
//! asked to make of it (the minutes). Platform-free; isled records, transcribes and asks.

use std::collections::HashSet;

/// Recordings are 16 kHz mono.
pub const RATE: usize = 16_000;
/// Loudness is judged in frames this long.
const FRAME: usize = RATE * 30 / 1000;
/// Quietest frame level (RMS on the i16 scale) ever counted as speech.
const MIN_SPEECH: f32 = 300.0;
/// Speech must be this much louder than the noise floor.
const OVER_NOISE: f32 = 3.0;
/// A pause shorter than this keeps one utterance going.
const JOIN_GAP: usize = RATE * 800 / 1000;
/// Shorter bursts (a cough, a click) are not speech.
const MIN_LEN: usize = RATE * 400 / 1000;
/// Whisper hears 30 s at a time; longer speech is cut.
const MAX_LEN: usize = RATE * 28;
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
    let threshold = (floor * OVER_NOISE).max(MIN_SPEECH);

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

/// Of the diarizer's turns (`(start_s, end_s, speaker)`), the speaker who talks most within `span`.
pub fn speaker_in(turns: &[(f32, f32, i32)], span: Span) -> Option<i32> {
    let (from, to) = (span.0 as f32 / RATE as f32, span.1 as f32 / RATE as f32);
    let mut best: Option<(i32, f32)> = None;
    for &(start, end, speaker) in turns {
        let overlap = end.min(to) - start.max(from);
        if overlap > 0.0 && best.is_none_or(|(_, most)| overlap > most) {
            best = Some((speaker, overlap));
        }
    }
    best.map(|(speaker, _)| speaker)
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

/// The call's lines in time order, without empty ones or the microphone's echoes of the others.
pub fn merge(mut lines: Vec<Line>) -> Vec<Line> {
    lines.retain(|line| !line.text.trim().is_empty());
    let others: Vec<Line> = lines.iter().filter(|line| !line.mine).cloned().collect();
    let others: Vec<&Line> = others.iter().collect();
    lines.retain(|line| !line.mine || !echoes(line, &others));
    lines.sort_by_key(|line| line.start_ms);
    lines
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

/// What the AI is asked, to turn a call's transcript into its minutes (MoM).
pub fn minutes_prompt(service: &str, when: &str, me: &str, transcript: &str) -> String {
    format!(
        "Berikut transkrip otomatis sebuah meeting ({service}, {when}). Bahasanya bisa campuran Indonesia, \
Jawa dan Inggris. \"{me}\" adalah pemilik rekaman; \"Speaker N\" adalah peserta lain yang suaranya \
dibedakan otomatis (bisa keliru). Transkrip berasal dari speech recognition, jadi mungkin ada kata yang salah dengar.

Buat Minutes of Meeting (MoM) dalam Bahasa Indonesia, format Markdown, dengan bagian:
## Peserta
Siapa saja yang bicara. Jika nama seseorang bisa disimpulkan dari percakapan (dipanggil namanya, \
memperkenalkan diri), tulis \"Speaker N = Nama\"; jika tidak, biarkan \"Speaker N\".
## Ringkasan
3-6 kalimat tentang apa yang dibahas.
## Poin Pembahasan
Per topik: siapa menyampaikan apa.
## Keputusan
Hal yang disepakati. Tulis \"Tidak ada\" jika tidak ada.
## Action Items / Follow-up
Tabel Markdown: | No | Tugas | PIC | Tenggat |. PIC dan tenggat \"-\" jika tidak disebut.
## Pertanyaan Terbuka
Hal yang belum terjawab.

Jawab hanya dengan isi MoM (mulai dari \"## Peserta\"), tanpa pengantar. Jangan mengarang hal yang tidak \
ada di transkrip.

Transkrip:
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
    fn picks_the_speaker_who_talks_most() {
        let turns = [(0.0, 2.0, 0), (1.5, 6.0, 1), (7.0, 9.0, 0)];
        assert_eq!(speaker_in(&turns, (RATE, 4 * RATE)), Some(1));
        assert_eq!(speaker_in(&turns, (7 * RATE, 8 * RATE)), Some(0));
        assert_eq!(speaker_in(&turns, (20 * RATE, 21 * RATE)), None);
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
            line(5000, "Saya", "Oke, saya cek dulu ya", true),
            line(1000, "Speaker 1", "Besok deploy jam sepuluh pagi", false),
            line(1200, "Saya", "besok deploy jam sepuluh", true),
            line(9000, "Speaker 1", "  ", false),
        ];
        let merged = merge(lines);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].speaker, "Speaker 1");
        assert_eq!(merged[1].text, "Oke, saya cek dulu ya");
    }

    #[test]
    fn writes_the_transcript() {
        let lines = vec![
            line(65_000, "Saya", " Halo ", true),
            line(3_725_000, "Speaker 2", "Matur nuwun", false),
        ];
        assert_eq!(
            transcript(&lines),
            "[01:05] Saya: Halo\n[1:02:05] Speaker 2: Matur nuwun"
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
        assert!(minutes_prompt("Slack", "today", "Bima", "[00:01] Bima: hi").contains("Bima: hi"));
    }
}
