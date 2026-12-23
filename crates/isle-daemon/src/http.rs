// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

use std::sync::LazyLock;
use std::time::Duration;

use ureq::typestate::{WithBody, WithoutBody};
use ureq::{Agent, RequestBuilder};

static AGENT: LazyLock<Agent> = LazyLock::new(|| Agent::config_builder().build().into());

/// A GET of `url` that gives up after `timeout` in all. Blocking once called.
pub fn get(url: &str, timeout: Duration) -> RequestBuilder<WithoutBody> {
    AGENT
        .get(url)
        .config()
        .timeout_global(Some(timeout))
        .build()
}

/// A POST to `url` that gives up after `timeout` in all; an error status is an answer too (its body says why).
/// Blocking once sent.
pub fn post(url: &str, timeout: Duration) -> RequestBuilder<WithBody> {
    AGENT
        .post(url)
        .config()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
}
