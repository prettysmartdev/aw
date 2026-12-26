//! The service, over HTTP: a `begin` and a request for the history are never
//! sent again after a failure, an `end` until it is acknowledged.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};
use std::pin::pin;
use std::time::{Duration, Instant};

use aw::Secret;
use aw::http;
use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use futures::future::{Either, select};
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

/// The wait before the second try of an `end`; it doubles for each try after
/// that, up to [`LONGEST_WAIT`].
const FIRST_WAIT: Duration = Duration::from_millis(50);
const LONGEST_WAIT: Duration = Duration::from_secs(1);

/// How many tries of an `end` that hang fit in the timeout: each has this
/// share of it.
const HANGING_TRIES: u32 = 3;

/// The statuses that refuse an `end` for good, as asking again would change
/// nothing: the service does not take the token (401), or has another output
/// for the call or gave it up (409).
const FINAL: [u16; 2] = [401, 409];

/// The most of a refusal's body that is read, in bytes, and of its `error`
/// that is shown, in characters.
const MAX_REFUSAL: usize = 64 * 1024;
const MAX_REASON: usize = 1000;

/// What an error shows in place of the token.
const REDACTED: &str = "<redacted>";

/// The service, as the hook's config names it.
pub(crate) struct Service {
    url: String,
    token: Option<Secret<String>>,
    timeout: Duration,
}

/// What the service says of a call about to run.
#[derive(Debug)]
pub(crate) enum Begun {
    Run,
    Replay(Box<RawValue>),
    Unknown,
    /// It does not have what a model call builds on.
    Whole,
}

/// Why a request got no usable answer, as the end of a sentence about the
/// journal.
#[derive(Debug, PartialEq)]
enum Failure {
    Unsent(String),
    Late(Duration),
    /// It answered with this status, and said this.
    Refused(u16, String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsent(reason) | Self::Refused(_, reason) => f.write_str(reason),
            Self::Late(timeout) => write!(f, "it did not answer within {} ms", timeout.as_millis()),
        }
    }
}

impl Service {
    pub(crate) fn new(
        url: &str,
        token: Option<Secret<String>>,
        plain_http_host: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Self, String> {
        check_url(url, token.is_some(), plain_http_host)?;
        Ok(Self {
            url: url.trim_end_matches('/').to_string(),
            token,
            timeout: Duration::from_millis(timeout_ms),
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// Names the service and the run, by the `url` and the `token`, without
    /// giving either away: 16 bytes of a SHA-256, in base64. The hook's state
    /// has it beside what holds for that service only.
    pub(crate) fn tag(&self) -> String {
        let mut hash = Sha256::new_with_prefix("aw-journal service tag, version 1\0");
        hash.update(&self.url);
        if let Some(token) = &self.token {
            // No header can carry a zero byte, so the two cannot run together.
            hash.update("\0");
            hash.update(token.expose());
        }
        let hash = hash.finalize();
        STANDARD_NO_PAD.encode(hash.get(..16).unwrap_or_default())
    }

    /// The error for a call that did not run because of `reason`.
    pub(crate) fn not_begun(&self, reason: &str) -> String {
        format!(
            "the call did not run, because the journal at {} did not accept it: {reason}",
            self.url
        )
    }

    /// The error for a call that did not run because the output stored for
    /// it cannot be read.
    pub(crate) fn unreadable(&self, key: &str, reason: &str) -> String {
        // The reason quotes the output, and the key can come from a replayed
        // answer.
        let (key, reason) = (self.shown(key), self.shown(reason));
        format!(
            "the call did not run, because the output the journal at {} has for {key} cannot be read by this aw: {reason}",
            self.url
        )
    }

    /// The error for a request to the model that was not made, because the
    /// history it should start with was not given.
    fn no_history(&self, reason: &Failure) -> String {
        format!("the journal at {} did not give the history: {reason}", self.url)
    }

    /// The error for a history that was given but cannot be read.
    pub(crate) fn unreadable_history(&self, reason: &str) -> String {
        format!(
            "the history the journal at {} gave cannot be read by this aw: {}",
            self.url,
            self.shown(reason)
        )
    }

    /// Asks for the conversation before this run, as the service sends it.
    /// The error is a whole message.
    pub(crate) async fn history(&self) -> Result<Vec<u8>, String> {
        let request = http::Request::get(format!("{}/v1/history", self.url));
        let answer = async {
            self.send(request)
                .await?
                .bytes()
                .await
                .map_err(|error| self.unsent(error))
        };
        self.within(self.timeout, answer)
            .await
            .map_err(|failure| self.no_history(&failure))
    }

    /// The failure of a request that got no whole answer.
    fn unsent(&self, error: http::HttpError) -> Failure {
        Failure::Unsent(self.shown(&error.to_string()))
    }

    /// `said`, which has something the service sent, as an error shows it.
    fn shown(&self, said: &str) -> String {
        without_token(said, self.token.as_ref())
    }

    /// Asks whether a call may run. The error is a whole message.
    pub(crate) async fn begin(&self, body: Vec<u8>) -> Result<Begun, String> {
        let answer = async {
            self.post("begin", body)
                .await?
                .bytes()
                .await
                .map_err(|error| self.unsent(error))
        };
        let answer = self
            .within(self.timeout, answer)
            .await
            .map_err(|failure| self.not_begun(&failure.to_string()))?;
        read_answer(&answer).map_err(|reason| self.not_begun(&self.shown(&reason)))
    }

    /// Stores an output, trying again while the timeout lasts, unless the
    /// service refuses it for [good](FINAL). The error is why the last try
    /// that got an answer failed.
    pub(crate) async fn end(&self, body: Vec<u8>) -> Result<(), String> {
        let started = Instant::now();
        let share = self.timeout / HANGING_TRIES;
        let mut wait = FIRST_WAIT;
        let mut last = Failure::Late(self.timeout);
        loop {
            let left = self.timeout.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Err(last.to_string());
            }
            match self.within(left.min(share), self.post("end", body.clone())).await {
                Ok(_) => return Ok(()),
                Err(Failure::Refused(status, reason)) if FINAL.contains(&status) => return Err(reason),
                // An answer to an earlier try says more.
                Err(Failure::Late(_)) => {}
                Err(failure) => last = failure,
            }
            aw::sleep(wait.min(self.timeout.saturating_sub(started.elapsed()))).await;
            wait = LONGEST_WAIT.min(wait * 2);
        }
    }

    /// `work`, dropped when it takes longer than `limit`.
    async fn within<T>(&self, limit: Duration, work: impl Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
        match select(pin!(work), pin!(aw::sleep(limit))).await {
            Either::Left((done, _)) => done,
            Either::Right(_) => Err(Failure::Late(self.timeout)),
        }
    }

    /// Sends `body` to a function for calls and returns what a success says.
    async fn post(&self, function: &str, body: Vec<u8>) -> Result<http::Body, Failure> {
        let request = http::Request::post(format!("{}/v1/calls/{function}", self.url))
            .header("content-type", "application/json")
            .body(body);
        self.send(request).await
    }

    /// Sends `request` with the token and returns what a success says.
    async fn send(&self, request: http::Request) -> Result<http::Body, Failure> {
        let mut request = request.header("accept", "application/json");
        if let Some(token) = &self.token {
            request = request.header("authorization", format!("Bearer {}", token.expose()));
        }
        let response = request.send().await.map_err(|error| self.unsent(error))?;
        let status = response.status();
        let mut body = response.into_body();
        if (200..300).contains(&status) {
            return Ok(body);
        }
        // Why it refused is worth a wait, but its status alone will do.
        let mut said = Vec::new();
        while said.len() < MAX_REFUSAL
            && let Ok(Some(chunk)) = body.chunk().await
        {
            said.extend(chunk);
        }
        Err(Failure::Refused(status, refusal(status, &said, self.token.as_ref())))
    }
}

/// `said` without the token, should the service repeat it: as it is, and as
/// it stands in a quoted text, where some characters are escaped.
fn without_token(said: &str, token: Option<&Secret<String>>) -> String {
    let Some(token) = token.map(Secret::expose).filter(|token| !token.is_empty()) else {
        return said.to_string();
    };
    let quoted = format!("{token:?}");
    let quoted = quoted.strip_prefix('"').and_then(|text| text.strip_suffix('"'));
    let escaped = token.escape_debug().to_string();
    [quoted.unwrap_or_default(), &escaped, token]
        .into_iter()
        .filter(|form| !form.is_empty())
        .fold(said.to_string(), |said, form| said.replace(form, REDACTED))
}

/// What a refusal says: its status, and the `error` of its body, without the
/// token.
fn refusal(status: u16, body: &[u8], token: Option<&Secret<String>>) -> String {
    #[derive(Deserialize)]
    struct Refusal {
        error: String,
    }
    let Ok(Refusal { error }) = serde_json::from_slice(body) else {
        return format!("it answered HTTP {status}");
    };
    let error = without_token(&error, token).replace(char::is_control, " ");
    let error = error.trim();
    if error.is_empty() {
        return format!("it answered HTTP {status}");
    }
    let cut = if error.chars().nth(MAX_REASON).is_some() {
        "…"
    } else {
        ""
    };
    let shown: String = error.chars().take(MAX_REASON).collect();
    format!("it answered HTTP {status}: {shown}{cut}")
}

fn read_answer(body: &[u8]) -> Result<Begun, String> {
    #[derive(Deserialize)]
    struct Answer {
        action: String,
        output: Option<Box<RawValue>>,
    }
    let Answer { action, output } =
        serde_json::from_slice(body).map_err(|error| format!("its answer cannot be read: {error}"))?;
    match action.as_str() {
        "run" => Ok(Begun::Run),
        "unknown" => Ok(Begun::Unknown),
        "whole" => Ok(Begun::Whole),
        "replay" => output
            .map(Begun::Replay)
            .ok_or_else(|| "it answered `replay` without an `output`".to_string()),
        other => Err(not_known(other)),
    }
}

/// One host and port. Two are equal when the host's `http` grants take them
/// for the same: letter case aside, but as written otherwise, so a name with
/// a trailing dot, or another spelling of an address, is another host.
#[derive(Debug, PartialEq)]
struct HostPort {
    /// A name or an address, lowercase, with the brackets of an IPv6 one.
    host: String,
    port: u16,
}

impl HostPort {
    /// Reads `host:port`, or `host` alone where there is a `default_port`.
    /// `None` for anything else, such as a pattern, user information or a
    /// name that ends in a dot.
    fn parse(text: &str, default_port: Option<u16>) -> Option<Self> {
        let (host, port) = match text.rsplit_once(':') {
            // Inside brackets the colon is the address's own.
            Some((host, port)) if !port.contains(']') => {
                // `u16` would also take `+80` and `0080`.
                let plain = !port.starts_with('0') && port.bytes().all(|byte| byte.is_ascii_digit());
                (host, port.parse().ok().filter(|_| plain)?)
            }
            _ => (text, default_port?),
        };
        let valid = match host.strip_prefix('[') {
            Some(v6) => v6.strip_suffix(']').is_some_and(|v6| v6.parse::<Ipv6Addr>().is_ok()),
            None => host.split('.').all(|label| {
                !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            }),
        };
        valid.then(|| Self {
            host: host.to_ascii_lowercase(),
            port,
        })
    }
}

/// Why an answer with this `action` is refused.
pub(crate) fn not_known(action: &str) -> String {
    format!(
        "it answered with the action `{}`, which this aw does not know",
        action.escape_debug()
    )
}

/// Checks that `url` is one the protocol's paths can be added to and that a
/// token may be sent to it: over `https`, on this machine, or over plain
/// `http` to exactly `plain_http_host` (`security.md` rule 4). That key only
/// lifts this refusal: whether the hook reaches the host is for its grants.
fn check_url(url: &str, token: bool, plain_http_host: Option<&str>) -> Result<(), String> {
    let plain_http_host = plain_http_host
        .map(|text| {
            // The text is not repeated: it may hold a password.
            HostPort::parse(text, None).ok_or(
                "`plain_http_host` must be exactly one host and port, such as `journal.internal:7071`: no scheme, path, user information, pattern or list",
            )
        })
        .transpose()?;
    let (plain, rest) = match url.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => (false, rest),
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => (true, rest),
        _ => return Err("`url` must start with `https://` or `http://`".to_string()),
    };
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() {
        return Err("`url` has no host".to_string());
    }
    if authority.contains('@') || url.contains(['?', '#']) {
        return Err("`url` must have no user information, query or fragment; a secret goes in `token`".to_string());
    }
    // The host is parsed, never matched by prefix: `127.evil.example` is a
    // name anyone can register.
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    let local = host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if !token || !plain || local {
        return Ok(());
    }
    match plain_http_host {
        None => Err(format!(
            "`token` is not sent over plain `http` to another machine: use an `https` URL instead of `{url}`"
        )),
        Some(named) if HostPort::parse(authority, Some(80)).as_ref() == Some(&named) => Ok(()),
        Some(HostPort { host, port }) => Err(format!(
            "`token` is not sent over plain `http` to another machine than `plain_http_host`, which is `{host}:{port}`: use an `https` URL instead of `{url}`, or name its host and port there"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_goes_only_over_https_or_to_this_machine() {
        for url in [
            "https://journal.example",
            "http://127.0.0.1:7071",
            "http://localhost:7071/runs/",
            "HTTP://[::1]:7071",
        ] {
            assert_eq!(check_url(url, true, None), Ok(()), "{url}");
        }
        for url in ["http://10.0.0.5:7071", "http://127.evil.example", "http://journal"] {
            assert_eq!(check_url(url, false, None), Ok(()), "{url}");
            assert_eq!(
                check_url(url, true, None),
                Err(format!(
                    "`token` is not sent over plain `http` to another machine: use an `https` URL instead of `{url}`"
                ))
            );
        }
    }

    #[test]
    fn a_token_goes_over_plain_http_to_exactly_the_host_that_is_named() {
        for (named, url) in [
            ("journal.internal:7071", "http://journal.internal:7071"),
            ("journal.internal:7071", "HTTP://journal.internal:7071/runs/"),
            // A name has no letter case, as in a grant.
            ("Journal.internal:7071", "http://journal.INTERNAL:7071"),
            ("journal:80", "http://journal"),
            ("journal:80", "http://journal:80/"),
            ("10.0.0.5:7071", "http://10.0.0.5:7071"),
            ("[fd00::5]:7071", "http://[FD00::5]:7071"),
            ("[fd00::5]:80", "http://[fd00::5]"),
        ] {
            assert_eq!(check_url(url, true, Some(named)), Ok(()), "{named} {url}");
            assert!(check_url(url, true, None).is_err(), "{url}");
        }
        for (named, url) in [
            // Another host, or one that only begins or ends the same.
            ("journal.internal:7071", "http://other.internal:7071"),
            ("journal.internal:7071", "http://journal.internal.evil.example:7071"),
            ("journal.internal:7071", "http://evil.journal.internal:7071"),
            ("journal.internal:7071", "http://journal:7071"),
            // Another port, also the one a URL has without saying so.
            ("journal.internal:7071", "http://journal.internal:7072"),
            ("journal.internal:7071", "http://journal.internal"),
            ("journal.internal:443", "http://journal.internal"),
            // The host's grants tell these apart too.
            ("journal.internal:7071", "http://journal.internal.:7071"),
            ("journal.internal:7071", "http://10.0.0.5:7071"),
            ("10.0.0.5:7071", "http://journal.internal:7071"),
            ("10.0.0.5:7071", "http://10.0.0.05:7071"),
            ("[fd00::5]:7071", "http://[fd00:0::5]:7071"),
            // What is not a host and port matches nothing.
            ("journal.internal:7071", "http://journal.internal:07071"),
            ("journal.internal:7071", "http://journal.internal:+7071"),
            ("journal.internal:80", "http://journal.internal:"),
            ("journal.internal:7071", "http://journal.internal:7071:7071"),
            ("journal.internal:7071", "http://journal.internal:7071\\evil.example"),
            ("[fd00::5]:80", "http://[fd00::5]evil.example"),
        ] {
            assert_eq!(
                check_url(url, true, Some(named)),
                Err(format!(
                    "`token` is not sent over plain `http` to another machine than `plain_http_host`, which is `{named}`: use an `https` URL instead of `{url}`, or name its host and port there"
                ))
            );
        }
    }

    #[test]
    fn naming_a_plain_http_host_changes_nothing_else() {
        let named = Some("journal.internal:7071");
        for url in [
            "https://other.example",
            "http://127.0.0.1:7071",
            "http://localhost",
            "http://[::1]:1",
        ] {
            assert_eq!(check_url(url, true, named), Ok(()), "{url}");
        }
        // No token, nothing to protect.
        assert_eq!(check_url("http://other.example", false, named), Ok(()));
        assert_eq!(
            check_url("http://me:pw@journal.internal:7071", true, named),
            Err("`url` must have no user information, query or fragment; a secret goes in `token`".to_string())
        );
    }

    #[test]
    fn a_plain_http_host_is_one_host_and_port() {
        for named in [
            "",
            " ",
            ":7071",
            "journal.internal",
            "journal.internal:",
            "journal.internal:0",
            "journal.internal:07071",
            "journal.internal:+7071",
            "journal.internal:65536",
            "journal.internal:http",
            "journal.internal:*",
            "*:7071",
            "*.internal:7071",
            "journal.internal.:7071",
            ".internal:7071",
            "journal..internal:7071",
            " journal.internal:7071",
            "journal.internal:7071 ",
            "http://journal.internal:7071",
            "journal.internal:7071/",
            "journal.internal/runs:7071",
            "me:pw@journal.internal:7071",
            "journal.internal:7071,other.internal:7071",
            "journal.internal:7071 other.internal:7071",
            "[\"journal.internal:7071\"]",
            "journal.internal:7071?x",
            "journal.internal:7071#x",
            "j\u{f6}urnal.internal:7071",
            "fd00::5:7071",
            "[fd00::5]",
            "[fd00::5:7071",
            "[fd00::5%eth0]:7071",
            "[journal.internal]:7071",
            "[10.0.0.5]:7071",
        ] {
            // Whatever the URL is, and with or without a token.
            for (url, token) in [("http://journal.internal:7071", true), ("https://h", false)] {
                assert_eq!(
                    check_url(url, token, Some(named)),
                    Err("`plain_http_host` must be exactly one host and port, such as `journal.internal:7071`: no scheme, path, user information, pattern or list".to_string()),
                    "{named}"
                );
            }
        }
    }

    #[test]
    fn urls_the_paths_cannot_follow_are_refused() {
        for (url, reason) in [
            ("127.0.0.1:7071", "`url` must start with `https://` or `http://`"),
            ("ftp://h", "`url` must start with `https://` or `http://`"),
            ("https:///v1", "`url` has no host"),
        ] {
            assert_eq!(check_url(url, false, None), Err(reason.to_string()), "{url}");
        }
        for url in ["https://me:pw@h", "https://h/?run=1", "https://h#x"] {
            assert_eq!(
                check_url(url, false, None),
                Err("`url` must have no user information, query or fragment; a secret goes in `token`".to_string())
            );
        }
        let service = Service::new("https://h/base/", None, None, 1).ok().unwrap();
        assert_eq!(service.url(), "https://h/base");
    }

    #[test]
    fn a_tag_is_that_of_one_url_and_token() {
        let tag = |url: &str, token: Option<&str>| {
            let token = token.map(|token| Secret::new(token.to_string()));
            Service::new(url, token, None, 1).ok().unwrap().tag()
        };
        // printf 'aw-journal service tag, version 1\0https://h\0t' | openssl dgst -sha256 -binary | head -c 16 | base64
        assert_eq!(tag("https://h", Some("t")), "2P8pZ2cAcajGovZiDucz4A");
        assert_eq!(tag("https://h/", Some("t")), tag("https://h", Some("t")));
        let tags = [
            tag("https://h", Some("t")),
            tag("https://h", Some("u")),
            tag("https://h", Some("")),
            tag("https://h", None),
            tag("https://ht", None),
        ];
        assert_eq!(std::collections::BTreeSet::from(tags).len(), 5);
    }

    #[test]
    fn a_refusal_shows_the_services_reason_without_the_token() {
        let token = Secret::new("t0k3n".to_string());
        let said = |body: &str| refusal(409, body.as_bytes(), Some(&token));
        assert_eq!(said(""), "it answered HTTP 409");
        assert_eq!(said("<html>"), "it answered HTTP 409");
        assert_eq!(said(r#"{"error":" \n"}"#), "it answered HTTP 409");
        assert_eq!(said(r#"{"error":"not\nmodel/2"}"#), "it answered HTTP 409: not model/2");
        assert_eq!(
            said(r#"{"error":"no run for t0k3n","more":1}"#),
            "it answered HTTP 409: no run for <redacted>"
        );
        let long = said(&format!(r#"{{"error":"{}"}}"#, "é".repeat(2000)));
        assert_eq!(long.chars().count(), "it answered HTTP 409: ".len() + MAX_REASON + 1);
        assert!(long.ends_with("é…"));
    }

    #[test]
    fn no_text_of_the_service_shows_the_token() {
        for token in ["t0k3n", r#"t0"k3'n\"#, r#"t0k3n""#] {
            let service = Service::new("https://h", Some(Secret::new(token.to_string())), None, 1)
                .ok()
                .unwrap();
            let json = |value: &str| serde_json::to_string(value).unwrap();
            let action = format!(r#"{{"action":{}}}"#, json(token));
            assert_eq!(
                service.shown(&read_answer(action.as_bytes()).unwrap_err()),
                "it answered with the action `<redacted>`, which this aw does not know"
            );
            // The parser quotes what it does not expect.
            let answer = json(&format!("no {token} here"));
            let error = service.shown(&read_answer(answer.as_bytes()).unwrap_err());
            assert!(
                error.starts_with("its answer cannot be read: invalid type: string \"no <redacted> here\", expected"),
                "{error}"
            );
            let output = format!(r#"[{{"type":{}}}]"#, json(token));
            let reason = crate::wire::read_events(&output).err().unwrap();
            let error = service.unreadable(token, &reason);
            assert!(!error.contains("t0"), "{error}");
            let history = format!(r#"{{"messages":[{{"role":{},"parts":[]}}]}}"#, json(token));
            let reason = crate::wire::read_history(history.as_bytes()).err().unwrap();
            let shown = service.unreadable_history(&reason);
            assert!(
                shown.starts_with(
                    "the history the journal at https://h gave cannot be read by this aw: unknown variant `<redacted>`"
                ),
                "{shown}"
            );
            assert!(
                error.contains("has for <redacted> cannot") && error.contains("unknown variant `<redacted>`"),
                "{error}"
            );
        }
        assert_eq!(without_token("as it is", None), "as it is");
        assert_eq!(without_token("as it is", Some(&Secret::new(String::new()))), "as it is");
    }

    #[test]
    fn answers_are_read_or_refused() {
        assert!(matches!(read_answer(br#"{"action":"run","later":1}"#), Ok(Begun::Run)));
        assert!(matches!(read_answer(br#"{"action":"unknown"}"#), Ok(Begun::Unknown)));
        assert!(matches!(read_answer(br#"{"action":"whole"}"#), Ok(Begun::Whole)));
        assert!(
            matches!(read_answer(br#"{"output": [1],"action":"replay"}"#), Ok(Begun::Replay(output)) if output.get() == "[1]")
        );
        assert_eq!(
            read_answer(br#"{"action":"replay"}"#).unwrap_err(),
            "it answered `replay` without an `output`"
        );
        assert_eq!(
            read_answer(br#"{"action":"skip"}"#).unwrap_err(),
            "it answered with the action `skip`, which this aw does not know"
        );
        assert!(
            read_answer(b"ok")
                .unwrap_err()
                .starts_with("its answer cannot be read: ")
        );
    }
}
