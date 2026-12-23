// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! Call notes: while a call (Google Meet, Slack…) is on, the microphone (the user) and what the speakers play (the
//! others) are recorded apart; once it ends, the others are told apart (`isle-diarize`), everything is transcribed
//! (`isle-whisper`, Indonesian, Javanese and English) and the AI writes the minutes. The notes go to
//! `~/Documents/Isle Meetings`; the recordings are deleted once they are written.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use isle_core::meeting_notes::{self, Line, RATE, Span};
use log::{info, warn};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::mpsc;
use zbus::message::Header;
use zbus::object_server::InterfaceRef;
use zbus::{Connection, fdo, interface};

use crate::assistant::brain::{Installed, Provider};
use crate::assistant::child::{self, Group};
use crate::assistant::mic::takes_raw;
use crate::assistant::whisper::{self, Whisper};
use crate::caller::shell_only;
use crate::store::{create_private_dir, data_dir, write_private};

/// The AI has this long to write the minutes.
const MINUTES_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Recordings shorter than this (Record pressed by mistake) leave no notes.
const MIN_CALL: Duration = Duration::from_secs(5);

/// What the extension starts a recording with: its settings at the time.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    /// "Google Meet", "Slack"…
    service: String,
    /// The user's name, for their own lines.
    me: String,
    whisper_model: String,
    /// The languages spoken, as isle-whisper takes them ("id,jw,en").
    language: String,
    /// Names and terms the call may use, spelt as they should be ("Claude, EdgeProp, BigQuery").
    vocabulary: String,
    /// What hears the speech: "whisper" (on this computer) or "gemini" (Google's Gemini API, with `gemini_key`).
    transcriber: String,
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
                publish(&iface, json!({"state": "processing"})).await;
                let iface = iface.clone();
                tokio::spawn(async move {
                    let state = match ended.finish().await {
                        Ok((file, minutes)) => {
                            info!("call notes written to {}", file.display());
                            json!({"state": "done", "file": file, "minutes": minutes})
                        }
                        Err(err) => {
                            warn!("could not write the call notes: {err:#}");
                            json!({"state": "error", "error": format!("{err:#}")})
                        }
                    };
                    publish(&iface, state).await;
                });
            }
        }
    }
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

    /// Stops recording and writes the notes; returns their file, and the minutes when the AI wrote them.
    async fn finish(self) -> anyhow::Result<(PathBuf, Option<String>)> {
        let Self {
            config,
            dir,
            started,
            when,
            date,
            recorders,
        } = self;
        let minutes_long = started.elapsed().as_secs().div_ceil(60);
        drop(recorders);
        let notes = write_notes(&config, &dir, &when, &date, minutes_long).await;
        // Kept to try again by hand only when nothing came of it.
        if notes.is_ok() {
            std::fs::remove_dir_all(&dir).ok();
        }
        notes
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

/// `isle-diarize` beside isled, else on the PATH.
fn diarizer() -> Option<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("isle-diarize")));
    let path = std::env::var_os("PATH").unwrap_or_default();
    beside
        .into_iter()
        .chain(std::env::split_paths(&path).map(|dir| dir.join("isle-diarize")))
        .find(|path| path.is_file())
}

/// Who speaks when among the others: `(start_s, end_s, speaker)`. None when `isle-diarize` or its models are
/// missing, or it failed: the others are then one "Peserta".
async fn diarize(recording: &Path) -> Vec<(f32, f32, i32)> {
    let Some(program) = diarizer() else {
        info!("isle-diarize is not installed: the others in the call are not told apart");
        return Vec::new();
    };
    let mut command = Command::new(program);
    command
        .arg(recording)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let output = match child::spawn(&mut command) {
        Ok(mut group) => output_of(&mut group).await,
        Err(err) => Err(err),
    };
    let reply: Value = output
        .ok()
        .and_then(|out| serde_json::from_slice(&out).ok())
        .unwrap_or_default();
    if let Some(error) = reply["error"].as_str() {
        warn!("could not tell the others in the call apart: {error}");
    }
    reply
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|turn| {
            Some((
                turn[0].as_f64()? as f32,
                turn[1].as_f64()? as f32,
                turn[2].as_i64()? as i32,
            ))
        })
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
    let gemini = config.transcriber == "gemini";
    if gemini && config.gemini_key.trim().is_empty() {
        bail!("Gemini transcribes only with an API key: add it in Isle's Settings, Calls");
    }
    if !gemini && !whisper::installed() {
        bail!("speech recognition is not set up: run isle-setup-voice --diarize");
    }
    let (mine, theirs) = (
        samples(&dir.join("me.pcm")),
        samples(&dir.join("others.pcm")),
    );
    let turns = diarize(&dir.join("others.pcm")).await;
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
    let mut transcriber = if gemini {
        Transcriber::Gemini {
            key: config.gemini_key.trim().to_owned(),
            languages: gemini_languages(language),
            vocabulary: vocabulary
                .split(',')
                .map(str::trim)
                .filter(|term| !term.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    } else {
        let model = if config.whisper_model.is_empty() {
            "small"
        } else {
            &config.whisper_model
        };
        let mut whisper = Whisper::start(model, language)?;
        // As text said just before: Whisper then spells those names so, and punctuates as the prompt does.
        whisper.set_prompt((!vocabulary.is_empty()).then(|| format!("Glossary: {vocabulary}.")));
        Transcriber::Whisper(Box::new(whisper))
    };
    // What to transcribe: your utterances; the others' turns as the diarizer found them (one person each), else
    // their utterances.
    let mut stretches: Vec<(&[i16], Span, String, bool)> = meeting_notes::utterances(&mine)
        .into_iter()
        .map(|span| (mine.as_slice(), span, me.to_owned(), true))
        .collect();
    let theirs_spans: Vec<(Span, String)> = if turns.is_empty() {
        meeting_notes::utterances(&theirs)
            .into_iter()
            .map(|span| (span, "Participant".to_owned()))
            .collect()
    } else {
        meeting_notes::turn_spans(&turns, theirs.len())
            .into_iter()
            .map(|(span, n)| (span, format!("Speaker {}", n + 1)))
            .collect()
    };
    stretches.extend(
        theirs_spans
            .into_iter()
            .map(|(span, speaker)| (theirs.as_slice(), span, speaker, false)),
    );
    let mut lines = Vec::new();
    for (audio, span, speaker, mine) in stretches {
        let text = transcriber
            .transcribe(&meeting_notes::normalized(&audio[span.0..span.1]))
            .await?;
        lines.push(Line {
            start_ms: (span.0 * 1000 / RATE) as u64,
            end_ms: (span.1 * 1000 / RATE) as u64,
            speaker,
            text,
            mine,
        });
    }
    drop(transcriber);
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
    let prompt =
        meeting_notes::minutes_prompt(service, date, minutes_long, me, vocabulary, &transcript);
    let (minutes, written) = match write_minutes(&config.provider, &config.model, &prompt).await {
        Ok(minutes) => (minutes.trim().to_owned(), true),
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
    Ok((file, written.then_some(minutes)))
}

/// Gemini's speech-to-text model; the stretches are cut and told apart here, so it only hears.
const GEMINI_MODEL: &str = "gemini-3.5-transcribe";
const GEMINI_TIMEOUT: Duration = Duration::from_secs(120);

enum Transcriber {
    Whisper(Box<Whisper>),
    Gemini {
        key: String,
        languages: Vec<&'static str>,
        vocabulary: Vec<String>,
    },
}

impl Transcriber {
    async fn transcribe(&mut self, audio: &[i16]) -> anyhow::Result<String> {
        match self {
            Self::Whisper(whisper) => whisper.transcribe(audio).await,
            Self::Gemini {
                key,
                languages,
                vocabulary,
            } => {
                let body = gemini_request(audio, languages, vocabulary);
                let key = key.clone();
                tokio::task::spawn_blocking(move || gemini_call(&key, &body)).await?
            }
        }
    }
}

/// isle-whisper's language codes ("id,jw,en") as Gemini's (BCP-47); ones it does not know are left to it to hear.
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

/// The Interactions API request transcribing `audio` (16 kHz mono) as a WAV file.
fn gemini_request(audio: &[i16], languages: &[&str], vocabulary: &[String]) -> Value {
    use base64::Engine;
    let mut config = json!({"mode": "smart", "language_codes": languages});
    if !vocabulary.is_empty() {
        config["custom_vocabulary"] = json!(vocabulary);
    }
    json!({
        "model": GEMINI_MODEL,
        "input": [{
            "type": "audio",
            "mime_type": "audio/wav",
            "data": base64::engine::general_purpose::STANDARD.encode(wav(audio)),
        }],
        "generation_config": {"transcription_config": config},
    })
}

/// 16 kHz mono 16-bit PCM in a WAV file.
fn wav(audio: &[i16]) -> Vec<u8> {
    let data = (audio.len() * 2) as u32;
    let mut file = Vec::with_capacity(44 + data as usize);
    for part in [
        b"RIFF".as_slice(),
        &(36 + data).to_le_bytes(),
        b"WAVEfmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &1u16.to_le_bytes(),
        &(RATE as u32).to_le_bytes(),
        &(RATE as u32 * 2).to_le_bytes(),
        &2u16.to_le_bytes(),
        &16u16.to_le_bytes(),
        b"data",
        &data.to_le_bytes(),
    ] {
        file.extend_from_slice(part);
    }
    file.extend(audio.iter().flat_map(|sample| sample.to_le_bytes()));
    file
}

fn gemini_call(key: &str, body: &Value) -> anyhow::Result<String> {
    let mut reply = crate::http::post(
        "https://generativelanguage.googleapis.com/v1beta/interactions",
        GEMINI_TIMEOUT,
    )
    .header("x-goog-api-key", key)
    .send_json(body)
    .context("could not reach Gemini")?;
    let status = reply.status();
    let answer: Value = reply
        .body_mut()
        .read_json()
        .context("Gemini answered no JSON")?;
    if !status.is_success() {
        let why = answer["error"]["message"]
            .as_str()
            .unwrap_or("no reason given");
        bail!("Gemini refused ({status}): {why}");
    }
    gemini_text(&answer).with_context(|| format!("Gemini answered no transcript: {answer}"))
}

/// The transcript in an interaction: the text its model output says; none at all when it heard no speech.
fn gemini_text(answer: &Value) -> Option<String> {
    let Some(steps) = answer["steps"].as_array() else {
        return (answer["status"] == "completed").then(String::new);
    };
    let text: String = steps
        .iter()
        .filter(|step| step["type"] == "model_output")
        .filter_map(|step| step["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "text")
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
        let file = wav(&[1, -1]);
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
}
