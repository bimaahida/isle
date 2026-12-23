// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

/// An audio device's kind, finer than its class says: BlueZ and Windows call earbuds, headphones and many speakers
/// all "audio-headset" (class 0x240404). Its own name tells them apart ("Mi Bluetooth Speaker", "Galaxy Buds"),
/// else whether it has a microphone (`has_mic`, its hands-free or headset profile): one without is a speaker.
/// "audio-earbuds" is Isle's own name, not freedesktop's. Any other kind (a mouse) is left as it is.
// ponytail: name keywords, the only tell BlueZ gives; add a word when a device shows up wrong.
pub fn audio_kind<'a>(icon: &'a str, name: &str, has_mic: Option<bool>) -> &'a str {
    if !matches!(icon, "audio-headset" | "audio-headphones" | "audio-card") {
        return icon;
    }
    let name = name.to_lowercase();
    let says = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if says(&[
        "speaker",
        "soundbar",
        "sound bar",
        "boombox",
        "soundlink",
        "partybox",
        "soundcore motion",
    ]) {
        "audio-speakers"
    } else if says(&["bud", "pods", "tws", "earphone", "earbud", "in-ear", "kiip"]) {
        // kiiP (Indonesia) sells true-wireless earphones under model names only ("DTH5PRO").
        "audio-earbuds"
    } else if says(&["headphone", "headset"]) {
        icon
    } else if has_mic == Some(false) {
        "audio-speakers"
    } else {
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_audio_kinds_apart() {
        assert_eq!(
            audio_kind("audio-headset", "Mi Bluetooth Speaker", Some(false)),
            "audio-speakers"
        );
        assert_eq!(
            audio_kind("audio-headset", "kiiP DTH5PRO", Some(true)),
            "audio-earbuds"
        );
        assert_eq!(
            audio_kind("audio-headset", "Galaxy Buds2 Pro", None),
            "audio-earbuds"
        );
        assert_eq!(
            audio_kind("audio-headset", "EDIFIER WH700NB", Some(true)),
            "audio-headset"
        );
        assert_eq!(
            audio_kind("audio-headset", "JBL GO 3", Some(false)),
            "audio-speakers"
        );
        assert_eq!(
            audio_kind("audio-headset", "Unknown", None),
            "audio-headset"
        );
        assert_eq!(
            audio_kind("input-mouse", "Speaker-shaped mouse", None),
            "input-mouse"
        );
    }
}
