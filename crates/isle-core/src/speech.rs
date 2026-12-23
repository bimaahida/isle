// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

/// The model sizes offered, smallest first.
pub const MODELS: [&str; 5] = ["tiny", "base", "small", "medium", "large-v3-turbo"];

/// Where the models are kept, within the user's data folder (`~/.local/share`).
pub const MODELS_DIR: &str = "isle/models";

/// Silero's voice activity detector, so Whisper only hears the parts where someone speaks.
pub const VAD_FILE: &str = "ggml-silero-v5.1.2.bin";

/// Where `isle-setup-voice --diarize` puts the call notes' speaker models (`segmentation.onnx`,
/// `embedding.onnx`), within the user's data folder.
pub const DIARIZE_DIR: &str = "isle/models/diarize";

/// The file a model is kept in, if it is one of [`MODELS`]: 8-bit, about half the size of the
/// full model and as accurate; `large-v3-turbo` 5-bit (574 MB), smaller than `medium` and better for Indonesian.
pub fn model_file(model: &str) -> Option<String> {
    let bits = if model == "large-v3-turbo" {
        "q5_0"
    } else {
        "q8_0"
    };
    MODELS
        .contains(&model)
        .then(|| format!("ggml-{model}-{bits}.bin"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_quantized_file() {
        assert_eq!(model_file("small").as_deref(), Some("ggml-small-q8_0.bin"));
        assert_eq!(model_file("tiny").as_deref(), Some("ggml-tiny-q8_0.bin"));
        assert_eq!(
            model_file("large-v3-turbo").as_deref(),
            Some("ggml-large-v3-turbo-q5_0.bin")
        );
    }

    #[test]
    fn refuses_what_is_not_a_model() {
        assert_eq!(model_file("large"), None);
        assert_eq!(model_file(""), None);
        assert_eq!(model_file("../small"), None);
    }
}
