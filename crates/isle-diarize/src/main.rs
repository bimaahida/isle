// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

//! `isle-diarize <recording>`: who speaks when in a call's recording (raw 16 kHz mono s16le), for
//! isled's call notes. Prints one JSON line: `[[start_s, end_s, speaker], ...]`, or `{"error": ...}`.

use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::json;
use sherpa_rs::diarize::{Diarize, DiarizeConfig};

const USAGE: &str = "\
Usage: isle-diarize <recording.pcm>
  The recording is raw 16 kHz mono s16le. The models are the ones isle-setup-voice --diarize downloads.
ISLE_DIARIZE_THRESHOLD: how unlike two voices must be to count as two people (default 0.9; lower: more people).";

/// Where `isle-setup-voice --diarize` puts the two models.
fn models_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_default()
        .join(isle_core::speech::DIARIZE_DIR)
}

fn run(recording: &str) -> Result<String, String> {
    let dir = models_dir();
    let (segmentation, embedding) = (dir.join("segmentation.onnx"), dir.join("embedding.onnx"));
    if !segmentation.is_file() || !embedding.is_file() {
        return Err("diarization models not downloaded (run isle-setup-voice --diarize)".into());
    }
    let bytes = std::fs::read(recording).map_err(|err| format!("{recording}: {err}"))?;
    let samples: Vec<f32> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| f32::from(i16::from_le_bytes(pair)) / 32768.0)
        .collect();
    let threshold = std::env::var("ISLE_DIARIZE_THRESHOLD")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0.9);
    let config = DiarizeConfig {
        // Unknown how many people: clustered by `threshold`.
        num_clusters: Some(-1),
        threshold: Some(threshold),
        min_duration_on: Some(0.3),
        min_duration_off: Some(0.5),
        ..DiarizeConfig::default()
    };
    let mut diarize = Diarize::new(&segmentation, &embedding, config)
        .map_err(|err| format!("could not load the diarization models: {err}"))?;
    let turns = diarize
        .compute(samples, None)
        .map_err(|err| format!("diarization failed: {err}"))?;
    // Numbered 0, 1, 2… as each first speaks: the clusters' own numbers skip some.
    let mut order: Vec<i32> = Vec::new();
    let turns: Vec<_> = turns
        .iter()
        .map(|turn| {
            let speaker = order
                .iter()
                .position(|&s| s == turn.speaker)
                .unwrap_or_else(|| {
                    order.push(turn.speaker);
                    order.len() - 1
                });
            json!([turn.start, turn.end, speaker])
        })
        .collect();
    Ok(serde_json::Value::from(turns).to_string())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [recording] = args.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if recording == "-h" || recording == "--help" {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(recording) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            println!("{}", json!({ "error": err }));
            ExitCode::FAILURE
        }
    }
}
