// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

/// sherpa-onnx's two shared libraries are installed in `lib/isle` beside the `bin` this goes in.
fn main() {
    println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/../lib/isle:$ORIGIN");
}
