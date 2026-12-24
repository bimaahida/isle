// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! Call notes: while a call (Google Meet, Slack…) is on, the microphone (the user) and what the speakers play (the
//! others) are recorded apart; once it ends, Gemini 3.5 Transcribe transcribes them (Indonesian, Javanese and
//! English), telling the others apart, and the AI writes the minutes. The notes go to
//! `~/Documents/Isle Meetings`; the recordings are deleted once they are written.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use isle_core::meeting_notes::{self, Line, RATE};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::mpsc;
use zbus::message::Header;
use zbus::object_server::InterfaceRef;
use zbus::{Connection, fdo, interface};

use crate::assistant::brain::{Installed, Provider};
use crate::assistant::child::{self, Group};
use crate::assistant::mic::takes_raw;
use crate::caller::shell_only;
use crate::store::{create_private_dir, data_dir, write_private};

/// The AI has this long to write the minutes.
const MINUTES_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Recordings shorter than this (Record pressed by mistake) leave no notes.
const MIN_CALL: Duration = Duration::from_secs(5);

/// What the extension starts a recording with: its settings at the time.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    /// "Google Meet", "Slack"…
    service: String,
    /// The user's name, for their own lines.
    me: String,
    /// The languages spoken ("id,jw,en").
    language: String,
    /// Names and terms the call may use, spelt as they should be ("Claude, EdgeProp, BigQuery").
    vocabulary: String,
    /// Who takes part, comma-separated, as typed on the Call page or taken from the calendar's invite.
    participants: String,
    /// The call's audio kept beside its notes (both sides mixed), to listen to again.
    keep_audio: bool,
    /// Google's Gemini API key, which hears the speech; never saved with the recording.
    #[serde(skip_serializing)]
    gemini_key: String,
    /// The AI that writes the minutes, as `voice-provider` names it, and its model ("" for its own).
    provider: String,
    model: String,
}

pub enum Request {
    Start(Config),
    Pause,
    Resume,
    /// The call's service as it was known by the end ("" to keep the one it started with).
    Stop(String),
    /// Writes the notes of the last recording whose notes could not be written, with this Gemini key.
    Retry(String),
    /// Who takes part in the call being recorded (see `Config::participants`).
    Participants(String),
}

/// The call notes D-Bus service: the user starts, pauses and stops a recording from the Call page; the extension
/// stops it when the call ends.
pub struct CallNotesService {
    requests: mpsc::UnboundedSender<Request>,
    /// JSON: `{state: idle|recording|paused|processing|done|error, file?, error?, minutes?}`; `minutes` is the
    /// MoM's text (Slack formatting), or null when the AI wrote none.
    state: String,
}

impl CallNotesService {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<Request>) {
        let (requests, receiver) = mpsc::unbounded_channel();
        let state = json!({"state": "idle"}).to_string();
        (Self { requests, state }, receiver)
    }
}

#[interface(name = "io.github.zickrian.isle.CallNotes1")]
impl CallNotesService {
    /// Starts recording the call, with `config` (JSON, see `Config`); nothing while one is recorded already.
    async fn start(
        &self,
        config: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        shell_only(connection, &header).await?;
        let config: Config = serde_json::from_str(config)
            .map_err(|err| fdo::Error::InvalidArgs(format!("bad config: {err}")))?;
        self.requests.send(Request::Start(config)).ok();
        Ok(())
    }

    /// Pauses the recording: nothing is recorded until `Resume`.
    async fn pause(
        &self,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        shell_only(connection, &header).await?;
        self.requests.send(Request::Pause).ok();
        Ok(())
    }

    /// Records again after `Pause`.
    async fn resume(
        &self,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        shell_only(connection, &header).await?;
        self.requests.send(Request::Resume).ok();
        Ok(())
    }

    /// The call ended: stops recording and writes its notes; `service` names it as it was known by then.
    async fn stop(
        &self,
        service: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        shell_only(connection, &header).await?;
        self.requests.send(Request::Stop(service.to_owned())).ok();
        Ok(())
    }

    /// Who takes part in the call being recorded, comma-separated: the minutes name its speakers among them.
    async fn set_participants(
        &self,
        names: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        shell_only(connection, &header).await?;
        self.requests
            .send(Request::Participants(names.to_owned()))
            .ok();
        Ok(())
    }

    /// Tries again to write the notes of the last recording that has none, with `gemini_key` (the one in Settings
    /// now).
    async fn retry(
        &self,
        gemini_key: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        shell_only(connection, &header).await?;
        self.requests
            .send(Request::Retry(gemini_key.to_owned()))
            .ok();
        Ok(())
    }

    #[zbus(property)]
    fn state(&self) -> String {
        self.state.clone()
    }
}

/// Publishes the `State` property.
async fn publish(iface: &InterfaceRef<CallNotesService>, state: Value) {
    let mut service = iface.get_mut().await;
    service.state = state.to_string();
    if let Err(err) = service.state_changed(iface.signal_emitter()).await {
        warn!("could not publish the call notes' state: {err}");
    }
}

/// Serves the extension's requests: one recording at a time, its notes written in the background.
pub async fn run(
    iface: InterfaceRef<CallNotesService>,
    mut requests: mpsc::UnboundedReceiver<Request>,
) {
    let mut recording: Option<Recording> = None;
    while let Some(request) = requests.recv().await {
        match request {
            Request::Start(_) if recording.is_some() => {}
            Request::Start(config) => match Recording::start(config).await {
                Ok(started) => {
                    info!("recording the call for its notes");
                    recording = Some(started);
                    publish(&iface, json!({"state": "recording"})).await;
                }
                Err(err) => {
                    warn!("could not record the call: {err:#}");
                    publish(
                        &iface,
                        json!({"state": "error", "error": format!("{err:#}")}),
                    )
                    .await;
                }
            },
            Request::Pause => {
                if let Some(paused) = recording.as_mut().filter(|r| r.recorders.is_some()) {
                    paused.pause();
                    publish(&iface, json!({"state": "paused"})).await;
                }
            }
            Request::Resume => {
                if let Some(resumed) = recording.as_mut().filter(|r| r.recorders.is_none()) {
                    match resumed.resume().await {
                        Ok(()) => publish(&iface, json!({"state": "recording"})).await,
                        Err(err) => warn!("could not record the call again: {err:#}"),
                    }
                }
            }
            Request::Stop(service) => {
                let Some(mut ended) = recording.take() else {
                    continue;
                };
                if !service.trim().is_empty() {
                    ended.config.service = service;
                }
                if ended.started.elapsed() < MIN_CALL {
                    ended.discard();
                    // Said, not dropped quietly: Record was pressed by hand.
                    let error = format!(
                        "the recording was under {} seconds, so no notes were written",
                        MIN_CALL.as_secs()
                    );
                    publish(&iface, json!({"state": "error", "error": error})).await;
                    continue;
                }
                let Recording {
                    config,
                    dir,
                    started,
                    when,
                    date,
                    recorders,
                } = ended;
                drop(recorders);
                let saved = Saved {
                    config,
                    when,
                    date,
                    minutes_long: started.elapsed().as_secs().div_ceil(60),
                };
                // Kept beside the recording, to try again with should Gemini or the AI fail.
                if let Ok(text) = serde_json::to_vec(&saved) {
                    write_private(&dir.join(SAVED), &text).ok();
                }
                process(&iface, saved, dir).await;
            }
            Request::Participants(names) => {
                if let Some(recorded) = recording.as_mut() {
                    recorded.config.participants = names;
                }
            }
            Request::Retry(key) => match last_unwritten() {
                Some((mut saved, dir)) => {
                    saved.config.gemini_key = key;
                    process(&iface, saved, dir).await;
                }
                None => {
                    let error = "no recording is left to write notes for";
                    publish(&iface, json!({"state": "error", "error": error})).await;
                }
            },
        }
    }
}

/// What a recording's notes are written with, saved beside it (without the Gemini key).
#[derive(Deserialize, Serialize)]
struct Saved {
    config: Config,
    when: String,
    date: String,
    minutes_long: u64,
}

const SAVED: &str = "call.json";

/// Writes a recording's notes in the background; the recording goes once they are written, else stays to try again.
async fn process(iface: &InterfaceRef<CallNotesService>, saved: Saved, dir: PathBuf) {
    publish(iface, json!({"state": "processing"})).await;
    let iface = iface.clone();
    tokio::spawn(async move {
        let notes = write_notes(
            &saved.config,
            &dir,
            &saved.when,
            &saved.date,
            saved.minutes_long,
        )
        .await;
        let state = match notes {
            Ok((file, minutes)) => {
                info!("call notes written to {}", file.display());
                std::fs::remove_dir_all(&dir).ok();
                json!({"state": "done", "file": file, "minutes": minutes})
            }
            Err(err) => {
                warn!("could not write the call notes: {err:#}");
                json!({"state": "error", "error": format!("{err:#}"), "retry": true})
            }
        };
        publish(&iface, state).await;
    });
}

/// Writes the notes of the recording kept in `dir`, with Gemini's `key`; the recording goes once they are written.
pub async fn write_saved(dir: &Path, key: String) -> anyhow::Result<PathBuf> {
    let text = std::fs::read(dir.join(SAVED)).context("no call.json in that folder")?;
    let mut saved: Saved = serde_json::from_slice(&text)?;
    saved.config.gemini_key = key;
    let (file, _) = write_notes(
        &saved.config,
        dir,
        &saved.when,
        &saved.date,
        saved.minutes_long,
    )
    .await?;
    std::fs::remove_dir_all(dir).ok();
    Ok(file)
}

/// The newest recording whose notes were not written, with what to write them with.
fn last_unwritten() -> Option<(Saved, PathBuf)> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(data_dir().join("call-notes"))
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|dir| dir.join(SAVED).is_file())
        .collect();
    dirs.sort();
    let dir = dirs.pop()?;
    let saved = serde_json::from_slice(&std::fs::read(dir.join(SAVED)).ok()?).ok()?;
    Some((saved, dir))
}

/// A call being recorded: the microphone and the speakers, each to a file of its own.
struct Recording {
    config: Config,
    dir: PathBuf,
    started: Instant,
    /// When it started, as the notes name it ("2026-12-23 10.05").
    when: String,
    /// Its day, as the minutes say it ("23 December 2026").
    date: String,
    /// The microphone's and the speakers' recorders; none while paused.
    recorders: Option<[Group; 2]>,
}

impl Recording {
    async fn start(config: Config) -> anyhow::Result<Self> {
        let now = jiff::ZonedDateTime::now();
        let dir = data_dir()
            .join("call-notes")
            .join(now.timestamp().as_millisecond().to_string());
        create_private_dir(&dir)?;
        for file in ["me.pcm", "others.pcm"] {
            write_private(&dir.join(file), b"")?;
        }
        let mut started = Self {
            config,
            dir,
            started: Instant::now(),
            when: now.strftime("%Y-%m-%d %H.%M").to_string(),
            date: now.strftime("%-d %B %Y").to_string(),
            recorders: None,
        };
        started.resume().await?;
        Ok(started)
    }

    /// Stops both recorders, the two files kept the same length so they stay in time with each other.
    fn pause(&mut self) {
        self.recorders = None;
        let files = [self.dir.join("me.pcm"), self.dir.join("others.pcm")];
        let longest = files
            .iter()
            .filter_map(|file| std::fs::metadata(file).ok())
            .map(|meta| meta.len())
            .max()
            .unwrap_or(0);
        for file in files {
            if let Ok(out) = std::fs::OpenOptions::new().write(true).open(&file) {
                // Padded with silence; never cut.
                out.set_len(longest.max(out.metadata().map_or(0, |m| m.len())))
                    .ok();
            }
        }
    }

    /// (Re)starts both recorders, adding to the files.
    async fn resume(&mut self) -> anyhow::Result<()> {
        let me = record(&self.dir.join("me.pcm"), false).await?;
        let others = record(&self.dir.join("others.pcm"), true).await?;
        self.recorders = Some([me, others]);
        Ok(())
    }

    /// A call too short for notes: its recording goes.
    fn discard(self) {
        let dir = self.dir.clone();
        drop(self);
        std::fs::remove_dir_all(dir).ok();
    }
}

/// Starts `pw-record` into `file`: the default microphone, or with `speakers` what the default output plays.
async fn record(file: &Path, speakers: bool) -> anyhow::Result<Group> {
    let out = std::fs::OpenOptions::new().append(true).open(file)?;
    // Tagged as Isle's own, so the island does not take it for a call; `stream.capture.sink` records the speakers.
    let properties = if speakers {
        "{ application.id = \"io.github.zickrian.isle\" stream.capture.sink = true }"
    } else {
        "{ application.id = \"io.github.zickrian.isle\" }"
    };
    let mut command = Command::new("pw-record");
    if takes_raw().await {
        command.arg("--raw");
    }
    command
        .args(["--rate", "16000", "--channels", "1", "--format", "s16"])
        .args(["-P", properties, "-"])
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(Stdio::null());
    child::spawn(&mut command).context("could not start the recorder (pw-record)")
}

/// All a helper writes to its stdout, once it has finished.
async fn output_of(group: &mut Group) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut out = Vec::new();
    if let Some(mut stdout) = group.stdout.take() {
        stdout.read_to_end(&mut out).await?;
    }
    let status = group.wait().await?;
    if !status.success() {
        let said = String::from_utf8_lossy(&out);
        let said = said.trim().lines().last().unwrap_or_default();
        return Err(std::io::Error::other(format!("{status}: {said}")));
    }
    Ok(out)
}

/// A recording's samples.
fn samples(file: &Path) -> Vec<i16> {
    let bytes = std::fs::read(file).unwrap_or_default();
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| i16::from_le_bytes(pair))
        .collect()
}

/// Transcribes both recordings and writes the notes, with the minutes when the AI could write them (returned too, to
/// copy).
async fn write_notes(
    config: &Config,
    dir: &Path,
    when: &str,
    date: &str,
    minutes_long: u64,
) -> anyhow::Result<(PathBuf, Option<String>)> {
    let key = config.gemini_key.trim();
    if key.is_empty() {
        bail!("Gemini transcribes only with an API key: add it in Isle's Settings, Calls");
    }
    let (mine, theirs) = (
        samples(&dir.join("me.pcm")),
        samples(&dir.join("others.pcm")),
    );
    let me = if config.me.trim().is_empty() {
        "Me"
    } else {
        config.me.trim()
    };
    let language = if config.language.is_empty() {
        "id,jw,en"
    } else {
        &config.language
    };
    let vocabulary = config.vocabulary.trim();
    let languages = gemini_languages(language);
    // Each track whole, in pieces Gemini takes (2 requests for a call under 25 minutes): yours as you, the others
    // told apart by Gemini. Gemini takes no vocabulary with word times; the minutes' AI spells the names.
    let mut lines = Vec::new();
    for (track, mine) in [(&mine, true), (&theirs, false)] {
        if meeting_notes::utterances(track).is_empty() {
            continue;
        }
        let track = meeting_notes::normalized(track);
        for (n, piece) in track.chunks(GEMINI_PIECE).enumerate() {
            let answer = gemini(key, gemini_request(piece, &languages, !mine)).await?;
            let offset_ms = (n * GEMINI_PIECE * 1000 / RATE) as u64;
            lines.extend(gemini_turns(&answer).into_iter().map(
                |(start_ms, end_ms, speaker, text)| Line {
                    start_ms: offset_ms + start_ms,
                    end_ms: offset_ms + end_ms,
                    speaker: if mine {
                        me.to_owned()
                    } else {
                        format!("Speaker {speaker}")
                    },
                    text,
                    mine,
                },
            ));
        }
    }
    let lines = meeting_notes::merge(lines);
    if lines.is_empty() {
        bail!("no speech was heard in the call");
    }
    let transcript = meeting_notes::transcript(&lines);
    let service = if config.service.is_empty() {
        "Call"
    } else {
        &config.service
    };
    let prompt = meeting_notes::minutes_prompt(
        service,
        date,
        minutes_long,
        me,
        vocabulary,
        &config.participants,
        &transcript,
    );
    let mut transcript = transcript;
    let (minutes, written) = match write_minutes(&config.provider, &config.model, &prompt).await {
        Ok(minutes) => {
            // The others by the names the AI worked out, one person's labels as one.
            let (minutes, names) = meeting_notes::speaker_names(&minutes);
            if !names.is_empty() {
                let named = lines.into_iter().map(|mut line| {
                    if let Some((_, name)) = names.iter().find(|(label, _)| *label == line.speaker)
                    {
                        line.speaker = name.clone();
                    }
                    line
                });
                transcript = meeting_notes::transcript(&meeting_notes::merge(named.collect()));
            }
            (minutes, true)
        }
        Err(err) => {
            warn!("the AI did not write the call's minutes: {err:#}");
            (format!("_No minutes: {err:#}_"), false)
        }
    };
    // The minutes carry their own title and date; without them, the file says what it is.
    let head = if written {
        minutes.clone()
    } else {
        format!("**Meeting notes: {service}**\n**{date} | {minutes_long} minutes**\n\n{minutes}")
    };
    let notes = format!("{head}\n\n---\n\n**Transcript**\n\n{transcript}\n");
    let folder = dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_default()
        .join("Isle Meetings");
    std::fs::create_dir_all(&folder)?;
    let file = folder.join(meeting_notes::file_name(when, service));
    write_private(&file, notes.as_bytes())?;
    if config.keep_audio {
        keep_audio(&mine, &theirs, &file).await;
    }
    Ok((file, written.then_some(minutes)))
}

/// The call's audio beside its notes, as recorded: you on the left, the others on the right, so either side can be
/// heard, or taken apart again to try transcription on; Opus through ffmpeg (about 20 MB an hour), else WAV.
async fn keep_audio(mine: &[i16], theirs: &[i16], notes: &Path) {
    let stereo: Vec<i16> = (0..mine.len().max(theirs.len()))
        .flat_map(|i| {
            [
                mine.get(i).copied().unwrap_or(0),
                theirs.get(i).copied().unwrap_or(0),
            ]
        })
        .collect();
    match opus(&stereo, &notes.with_extension("ogg")).await {
        Ok(()) => return,
        Err(err) => warn!("could not keep the call's audio as Opus ({err:#}); keeping it as WAV"),
    }
    if let Err(err) = write_private(&notes.with_extension("wav"), &wav(&stereo, 2)) {
        warn!("could not keep the call's audio: {err:#}");
    }
}

/// `stereo` (16 kHz, interleaved) encoded by ffmpeg into `file`.
async fn opus(stereo: &[i16], file: &Path) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut ffmpeg = Command::new("ffmpeg")
        .args([
            "-v", "error", "-y", "-f", "s16le", "-ar", "16000", "-ac", "2", "-i", "-",
        ])
        .args(["-c:a", "libopus", "-b:a", "48k"])
        .arg(file)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = ffmpeg.stdin.take().expect("piped stdin");
    let pcm: Vec<u8> = stereo.iter().flat_map(|it| it.to_le_bytes()).collect();
    stdin.write_all(&pcm).await?;
    drop(stdin);
    let status = ffmpeg.wait().await?;
    if !status.success() {
        bail!("ffmpeg: {status}");
    }
    std::fs::set_permissions(file, std::os::unix::fs::PermissionsExt::from_mode(0o600)).ok();
    Ok(())
}

/// Gemini's speech-to-text model; the stretches are cut and told apart here, so it only hears.
const GEMINI_MODEL: &str = "gemini-3.5-transcribe";
const GEMINI_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The longest audio Gemini tells speakers apart in, at once (it takes 30 minutes).
// ponytail: each piece numbers its speakers anew, so past 25 minutes "Speaker 1" may be another person; the minutes'
// AI names them from the talk. Upload the whole call (Files API) if Gemini ever diarizes longer audio.
const GEMINI_PIECE: usize = 25 * 60 * RATE;

/// How long to wait before each retry of a request Gemini could not answer (network, 429, 5xx).
const GEMINI_RETRIES: [u64; 3] = [2, 4, 8];

/// Gemini's answer to a request, retried when it is busy or unreachable; a refusal (bad key, bad request) is final.
async fn gemini(key: &str, body: Value) -> anyhow::Result<Value> {
    let body = std::sync::Arc::new(body);
    for wait in GEMINI_RETRIES.into_iter().map(Some).chain([None]) {
        let (key, request) = (key.to_owned(), body.clone());
        match tokio::task::spawn_blocking(move || gemini_call(&key, &request)).await? {
            Ok(answer) => return Ok(answer),
            Err(Failure::Again(err, asked)) => match wait {
                Some(seconds) => {
                    // As long as Gemini asks ("retry in 33s": a minute's requests used up), at least.
                    let seconds = seconds.max(asked.map_or(0, |asked| asked + 1));
                    warn!("{err:#}; again in {seconds} s");
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                }
                None => return Err(err),
            },
            Err(Failure::Final(err)) => return Err(err),
        }
    }
    unreachable!("the last try returns")
}

enum Failure {
    /// Busy or unreachable: worth asking again, after the seconds Gemini asks to wait if it said.
    Again(anyhow::Error, Option<u64>),
    Final(anyhow::Error),
}

/// The language codes ("id,jw,en") as Gemini's (BCP-47); ones it does not know are left to it to hear.
fn gemini_languages(language: &str) -> Vec<&'static str> {
    language
        .split(',')
        .filter_map(|code| match code.trim() {
            "id" => Some("id-ID"),
            "jw" | "jv" => Some("jv-ID"),
            "en" => Some("en-US"),
            "ms" => Some("ms-MY"),
            _ => None,
        })
        .collect()
}

/// The Interactions API request transcribing `audio` (16 kHz mono) as a WAV file, word by word with their times;
/// with `speakers`, each word's speaker told too.
fn gemini_request(audio: &[i16], languages: &[&str], speakers: bool) -> Value {
    use base64::Engine;
    let mut mode = json!({"type": "verbatim", "timestamp_granularities": ["word"]});
    if speakers {
        mode["diarization_mode"] = json!("speaker");
    }
    json!({
        "model": GEMINI_MODEL,
        "input": [{
            "type": "audio",
            "mime_type": "audio/wav",
            "data": base64::engine::general_purpose::STANDARD.encode(wav(audio, 1)),
        }],
        "generation_config": {"transcription_config": {"mode": mode, "language_codes": languages}},
    })
}

/// The seconds an error message asks to wait ("Please retry in 33s").
fn retry_after(message: &str) -> Option<u64> {
    let after = message.split("retry in ").nth(1)?;
    let seconds: String = after
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    seconds.parse::<f64>().ok().map(|it| it.ceil() as u64)
}

/// 16 kHz 16-bit PCM (`channels` interleaved) in a WAV file.
fn wav(audio: &[i16], channels: u16) -> Vec<u8> {
    let data = (audio.len() * 2) as u32;
    let mut file = Vec::with_capacity(44 + data as usize);
    for part in [
        b"RIFF".as_slice(),
        &(36 + data).to_le_bytes(),
        b"WAVEfmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &channels.to_le_bytes(),
        &(RATE as u32).to_le_bytes(),
        &(RATE as u32 * 2 * u32::from(channels)).to_le_bytes(),
        &(2 * channels).to_le_bytes(),
        &16u16.to_le_bytes(),
        b"data",
        &data.to_le_bytes(),
    ] {
        file.extend_from_slice(part);
    }
    file.extend(audio.iter().flat_map(|sample| sample.to_le_bytes()));
    file
}

fn gemini_call(key: &str, body: &Value) -> Result<Value, Failure> {
    let mut reply = crate::http::post(
        "https://generativelanguage.googleapis.com/v1beta/interactions",
        GEMINI_TIMEOUT,
    )
    .header("x-goog-api-key", key)
    .send_json(body)
    .map_err(|err| {
        Failure::Again(
            anyhow::Error::new(err).context("could not reach Gemini"),
            None,
        )
    })?;
    let status = reply.status();
    let answer: Value = reply.body_mut().read_json().unwrap_or_default();
    if !status.is_success() {
        let why = answer["error"]["message"]
            .as_str()
            .unwrap_or("no reason given");
        let err = anyhow::anyhow!("Gemini refused ({status}): {why}");
        return Err(if status == 429 || status.is_server_error() {
            Failure::Again(err, retry_after(why))
        } else {
            Failure::Final(err)
        });
    }
    if gemini_text(&answer).is_none() {
        return Err(Failure::Final(anyhow::anyhow!(
            "Gemini answered no transcript: {answer}"
        )));
    }
    Ok(answer)
}

/// The transcript in an interaction: the text its model output says; none at all when it heard no speech.
fn gemini_text(answer: &Value) -> Option<String> {
    if answer["steps"].as_array().is_none() {
        return (answer["status"] == "completed").then(String::new);
    }
    let text: String = gemini_outputs(answer)
        .filter_map(|part| part["text"].as_str())
        .collect();
    Some(text.trim().to_owned())
}

/// The minutes, as the AI chosen for the assistant writes them from `prompt`: Claude Code or Codex; on "auto",
/// whichever of them is signed in and answers first.
async fn write_minutes(provider: &str, model: &str, prompt: &str) -> anyhow::Result<String> {
    if !provider.is_empty() && provider != "auto" {
        let provider = Provider::pick(provider).context("that AI is not installed")?;
        return ask(provider, model, prompt).await;
    }
    let mut last = anyhow::anyhow!("neither Claude Code nor Codex is installed and signed in");
    for provider in [Provider::Claude, Provider::Codex] {
        if provider.program().is_none() || !provider.signed_in() {
            continue;
        }
        match ask(provider, "", prompt).await {
            Ok(minutes) => return Ok(minutes),
            Err(err) => {
                warn!("{} did not write the minutes: {err:#}", provider.name());
                last = err;
            }
        }
    }
    Err(last)
}

/// The minutes, as `provider` writes them from `prompt`.
async fn ask(provider: Provider, model: &str, prompt: &str) -> anyhow::Result<String> {
    let program = provider.program().context("its CLI is missing")?;
    let workdir = data_dir().join("call-notes");
    let answer = workdir.join(format!("minutes-{}.md", std::process::id()));
    let mut command = Command::new(&program);
    match provider {
        Provider::Claude => {
            command.args(["-p", "--output-format", "text"]);
            if !model.is_empty() {
                command.args(["--model", model]);
            }
        }
        Provider::Codex => {
            command.args([
                "exec",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "-o",
            ]);
            command.arg(&answer);
            if !model.is_empty() {
                command.args(["-m", model]);
            }
            command.arg("-");
        }
        other => bail!(
            "{} cannot write minutes yet; pick Claude Code or Codex",
            other.name()
        ),
    }
    command
        .current_dir(&workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut group = child::spawn(&mut command).context("could not start the AI")?;
    let mut stdin = group.stdin.take().expect("piped stdin");
    let prompt = prompt.to_owned();
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        stdin.write_all(prompt.as_bytes()).await.ok();
    });
    let output = tokio::time::timeout(MINUTES_TIMEOUT, output_of(&mut group))
        .await
        .context("the AI took too long")??;
    let text = if provider == Provider::Codex {
        let text = std::fs::read_to_string(&answer).unwrap_or_default();
        std::fs::remove_file(&answer).ok();
        text
    } else {
        String::from_utf8_lossy(&output).into_owned()
    };
    if text.trim().is_empty() {
        bail!("{} answered nothing", provider.name());
    }
    Ok(text)
}

/// The texts of an interaction's model output, with their words.
fn gemini_outputs(answer: &Value) -> impl Iterator<Item = &Value> {
    answer["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| step["type"] == "model_output")
        .filter_map(|step| step["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "text")
}

/// Who said what when in an interaction: `(start_ms, end_ms, speaker from 1, text)`, a turn for each run of words
/// by one speaker without a pause of [`meeting_notes::SAME_TURN_MS`]; speakers numbered as they first speak.
fn gemini_turns(answer: &Value) -> Vec<(u64, u64, usize, String)> {
    let ms = |offset: &Value| {
        offset
            .as_str()
            .and_then(|it| it.strip_suffix('s')?.parse::<f64>().ok())
            .map_or(0, |seconds| (seconds * 1000.0) as u64)
    };
    let mut speakers: Vec<String> = Vec::new();
    let mut turns: Vec<(u64, u64, usize, usize, usize, &str)> = Vec::new();
    for part in gemini_outputs(answer) {
        let text = part["text"].as_str().unwrap_or_default();
        let words = part["annotations"].as_array().into_iter().flatten();
        for word in words.filter(|word| word["type"] == "word_info") {
            let who = word["speaker"].as_str().unwrap_or_default().to_owned();
            let speaker = match speakers.iter().position(|known| *known == who) {
                Some(index) => index + 1,
                None => {
                    speakers.push(who);
                    speakers.len()
                }
            };
            let (from, to) = (
                word["start_index"].as_u64().unwrap_or(0) as usize,
                word["end_index"].as_u64().unwrap_or(0) as usize,
            );
            let start = ms(&word["start_offset"]);
            match turns.last_mut() {
                Some(turn)
                    if turn.2 == speaker
                        && std::ptr::eq(turn.5, text)
                        && start <= turn.1 + meeting_notes::SAME_TURN_MS =>
                {
                    turn.1 = ms(&word["end_offset"]);
                    turn.4 = to;
                }
                _ => turns.push((start, ms(&word["end_offset"]), speaker, from, to, text)),
            }
        }
    }
    turns
        .into_iter()
        .map(|(start, end, speaker, from, to, text)| {
            let said = text.get(from..to).unwrap_or_default().trim().to_owned();
            (start, end, speaker, said)
        })
        .filter(|turn| !turn.3.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_gets_bcp47_codes() {
        assert_eq!(
            gemini_languages("id, jw,en,xx"),
            ["id-ID", "jv-ID", "en-US"]
        );
    }

    #[test]
    fn wav_has_its_header_and_samples() {
        let file = wav(&[1, -1], 1);
        assert_eq!(file.len(), 48);
        assert_eq!(&file[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(file[24..28].try_into().unwrap()), 16_000);
        assert_eq!(&file[44..], [1, 0, 0xff, 0xff]);
    }

    #[test]
    fn gemini_text_is_the_model_output() {
        let answer = json!({"steps": [
            {"type": "user_input", "content": [{"type": "text", "text": "no"}]},
            {"type": "model_output", "content": [{"type": "text", "text": " Halo semua. "}]},
        ]});
        assert_eq!(gemini_text(&answer).as_deref(), Some("Halo semua."));
        assert_eq!(gemini_text(&json!({})), None);
        // Silence: done, and nothing said.
        assert_eq!(
            gemini_text(&json!({"status": "completed"})).as_deref(),
            Some("")
        );
    }

    #[test]
    fn waits_as_long_as_gemini_asks() {
        let message =
            "Rate limit exceeded (limit: 3 requests per minute). Please retry in 32.4s or upgrade";
        assert_eq!(retry_after(message), Some(33));
        assert_eq!(retry_after("Internal error"), None);
    }

    #[test]
    fn gemini_turns_are_runs_of_one_speaker() {
        let word = |from: u64, to: u64, start: &str, end: &str, who: &str| {
            json!({"type": "word_info", "start_index": from, "end_index": to, "start_offset": start,
                "end_offset": end, "speaker": who})
        };
        let answer = json!({"steps": [{"type": "model_output", "content": [{"type": "text",
            "text": "Halo semua. Iya halo. Oke.",
            "annotations": [word(0, 4, "0.5s", "0.9s", "spk:3"), word(5, 11, "1s", "1.400s", "spk:3"),
                word(12, 15, "2s", "2.2s", "spk:0"), word(16, 21, "2.3s", "2.6s", "spk:0"),
                // The same speaker after a long pause: a turn of its own.
                word(22, 26, "9s", "9.5s", "spk:0")]}]}]});
        assert_eq!(
            gemini_turns(&answer),
            [
                (500, 1400, 1, "Halo semua.".to_owned()),
                (2000, 2600, 2, "Iya halo.".to_owned()),
                (9000, 9500, 2, "Oke.".to_owned()),
            ]
        );
    }
}
