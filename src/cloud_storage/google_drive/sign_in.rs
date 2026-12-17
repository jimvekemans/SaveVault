//! Signing in with the player's own browser (OAuth 2.0 for installed apps, RFC 8252, with
//! PKCE). SaveVault never sees the password: Google sends the browser back to an address only
//! this PC can reach, with a code that is worthless without the secret kept here.

use super::api::{google_agent, percent_encode, request_token};
use super::{DriveCredential, Endpoints, OAuthClient, PROVIDER, SCOPE};
use crate::cloud_storage::{SignInSession, StorageError};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

const WAIT_MINUTES: u64 = 5;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// A browser opens connections it then leaves unused; they may not hold up the real one.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const LONGEST_REQUEST: usize = 16 * 1024;

/// Random text that cannot be guessed: 256 bits, in characters an address may hold.
fn unguessable() -> Result<String, StorageError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| StorageError::SignInRefused {
        provider: PROVIDER,
        reason: format!("this PC gives no random numbers ({err})"),
    })?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// One attempt to sign in: what ties Google's answer to the question asked here.
struct Attempt {
    redirect_uri: String,
    state: String,
    verifier: String,
}

impl Attempt {
    fn new(port: u16) -> Result<Self, StorageError> {
        Ok(Self {
            redirect_uri: format!("http://127.0.0.1:{port}"),
            state: unguessable()?,
            verifier: unguessable()?,
        })
    }

    /// Google's page that asks the player for access.
    fn consent_page(&self, client: &OAuthClient, endpoints: &Endpoints) -> String {
        let challenge =
            URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()));
        let query = [
            ("client_id", client.id.as_str()),
            ("redirect_uri", &self.redirect_uri),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("state", &self.state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("access_type", "offline"),
            // Without it Google gives no refresh token the second time.
            ("prompt", "consent"),
        ]
        .map(|(name, value)| format!("{name}={}", percent_encode(value)))
        .join("&");
        format!("{}?{query}", endpoints.authorize)
    }
}

/// Sends the player to Google and waits for them to come back.
pub(super) fn ask_player(
    client: &OAuthClient,
    endpoints: &Endpoints,
    session: &SignInSession<'_>,
) -> Result<DriveCredential, StorageError> {
    let no_listener = |err: std::io::Error| StorageError::SignInRefused {
        provider: PROVIDER,
        reason: format!("this PC cannot wait for the browser's answer ({err})"),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(no_listener)?;
    listener.set_nonblocking(true).map_err(no_listener)?;
    let port = listener.local_addr().map_err(no_listener)?.port();

    let attempt = Attempt::new(port)?;
    let consent_page = attempt.consent_page(client, endpoints);
    // A short address without special characters survives every way to open a browser, and
    // can be typed over from a terminal.
    (session.open_page)(&format!("{}/start", attempt.redirect_uri));
    let code = wait_for_code(&listener, &attempt, &consent_page, session)?;
    exchange_code(client, endpoints, &attempt, &code)
}

fn wait_for_code(
    listener: &TcpListener,
    attempt: &Attempt,
    consent_page: &str,
    session: &SignInSession<'_>,
) -> Result<String, StorageError> {
    let deadline = Instant::now() + Duration::from_secs(WAIT_MINUTES * 60);
    while Instant::now() < deadline {
        if (session.stop_requested)() {
            return Err(StorageError::SignInCancelled { provider: PROVIDER });
        }
        let Ok((browser, _)) = listener.accept() else {
            std::thread::sleep(POLL_INTERVAL);
            continue;
        };
        if let Some(answer) = serve_browser(browser, attempt, consent_page) {
            return answer;
        }
    }
    Err(StorageError::SignInTimedOut {
        provider: PROVIDER,
        minutes: WAIT_MINUTES,
    })
}

/// What a request from the browser means.
#[derive(Debug, PartialEq, Eq)]
enum Visit {
    Start,
    Granted {
        code: String,
    },
    Denied {
        reason: String,
    },
    /// A favicon, or an answer to a question that was not asked here.
    Unrelated,
}

fn read_visit(target: &str, expected_state: &str) -> Visit {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path == "/start" {
        return Visit::Start;
    }
    let value = |wanted: &str| {
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(name, _)| *name == wanted)
            .map(|(_, value)| percent_decode(value))
    };
    if path != "/" || value("state").as_deref() != Some(expected_state) {
        return Visit::Unrelated;
    }
    match (value("code"), value("error")) {
        (Some(code), None) => Visit::Granted { code },
        (_, Some(error)) if error == "access_denied" => Visit::Denied {
            reason: "access was not given".into(),
        },
        (_, Some(error)) => Visit::Denied { reason: error },
        (None, None) => Visit::Unrelated,
    }
}

/// Answers one request. `Some` ends the waiting.
fn serve_browser(
    mut browser: TcpStream,
    attempt: &Attempt,
    consent_page: &str,
) -> Option<Result<String, StorageError>> {
    let target = read_request_target(&mut browser)?;
    let (reply, outcome) = match read_visit(&target, &attempt.state) {
        Visit::Start => (redirect_to(consent_page), None),
        Visit::Granted { code } => (
            page(
                "200 OK",
                "Google Drive is connected",
                "You can close this tab and go back to SaveVault.",
            ),
            Some(Ok(code)),
        ),
        Visit::Denied { reason } => (
            page(
                "200 OK",
                "Google Drive was not connected",
                "Nothing was changed. You can close this tab.",
            ),
            Some(Err(StorageError::SignInRefused {
                provider: PROVIDER,
                reason,
            })),
        ),
        Visit::Unrelated => (
            page("404 Not Found", "Nothing here", "Go back to SaveVault."),
            None,
        ),
    };
    let _ = browser.write_all(reply.as_bytes());
    let _ = browser.flush();
    outcome
}

/// `/start` from `GET /start HTTP/1.1`.
fn read_request_target(browser: &mut TcpStream) -> Option<String> {
    // Some systems hand the listener's non-blocking mode down.
    browser.set_nonblocking(false).ok()?;
    browser.set_read_timeout(Some(READ_TIMEOUT)).ok()?;
    let mut request = Vec::new();
    let mut part = [0u8; 2048];
    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = browser.read(&mut part).ok().filter(|read| *read > 0)?;
        request.extend_from_slice(&part[..read]);
        if request.len() > LONGEST_REQUEST {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&request);
    let mut words = head.lines().next()?.split(' ');
    (words.next()? == "GET").then(|| words.next().map(str::to_string))?
}

fn redirect_to(address: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {address}\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn page(status: &str, title: &str, text: &str) -> String {
    let body = format!(
        "<!DOCTYPE html><html lang=\"en\"><meta charset=\"utf-8\"><title>{title}</title><body style=\"font-family:system-ui;max-width:32rem;margin:20vh auto;text-align:center\"><h1>{title}</h1><p>{text}</p></body></html>"
    );
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Trades the code for a sign-in that lasts.
fn exchange_code(
    client: &OAuthClient,
    endpoints: &Endpoints,
    attempt: &Attempt,
    code: &str,
) -> Result<DriveCredential, StorageError> {
    let refused = |reason: &str| StorageError::SignInRefused {
        provider: PROVIDER,
        reason: reason.to_string(),
    };
    let reply = request_token(
        &google_agent(),
        endpoints,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &client.id),
            ("client_secret", client.secret.expose()),
            ("code", code),
            ("code_verifier", &attempt.verifier),
            ("redirect_uri", &attempt.redirect_uri),
        ],
    )
    // There is no earlier sign-in that could have expired.
    .map_err(|err| match err {
        StorageError::SignInExpired { reason, .. } => refused(&reason),
        other => other,
    })?;
    // The player can untick a permission on Google's page and still continue.
    if !reply.scope.split(' ').any(|scope| scope == SCOPE) {
        return Err(refused(
            "the permission to keep files in Google Drive was not ticked. Connect again and tick it",
        ));
    }
    let refresh_token = reply
        .refresh_token
        .filter(|token| !token.is_blank())
        .ok_or_else(|| refused("Google gave a sign-in that does not last"))?;
    Ok(DriveCredential {
        client_id: client.id.clone(),
        client_secret: client.secret.clone(),
        refresh_token,
    })
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = (bytes[at] == b'%')
            .then(|| text.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                at += 3;
            }
            None => {
                decoded.push(if bytes[at] == b'+' { b' ' } else { bytes[at] });
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Secret;

    #[test]
    fn only_an_answer_with_the_state_asked_for_counts() {
        let visit = |target: &str| read_visit(target, "expected");

        assert_eq!(visit("/start"), Visit::Start);
        assert_eq!(
            visit("/?state=expected&code=4%2F0Ab_c&scope=x"),
            Visit::Granted {
                code: "4/0Ab_c".into()
            }
        );
        assert_eq!(visit("/?state=forged&code=abc"), Visit::Unrelated);
        assert_eq!(visit("/?code=abc"), Visit::Unrelated);
        assert_eq!(visit("/favicon.ico"), Visit::Unrelated);
        assert!(matches!(
            visit("/?state=expected&error=access_denied"),
            Visit::Denied { .. }
        ));
    }

    #[test]
    fn the_consent_page_asks_only_for_savevaults_own_files_and_keeps_the_verifier() {
        let attempt = Attempt::new(4321).unwrap();
        let client = OAuthClient {
            id: "my client".into(),
            secret: Secret::new("s3cret"),
        };

        let address = attempt.consent_page(&client, &Endpoints::google());

        assert!(address.contains("client_id=my%20client"));
        assert!(address.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A4321&"));
        assert!(address.contains("auth%2Fdrive.file&"));
        assert!(address.contains("code_challenge_method=S256"));
        assert!(!address.contains(&attempt.verifier));
        assert!(!address.contains("s3cret"));
    }

    #[test]
    fn every_attempt_has_its_own_secrets() {
        let (one, other) = (Attempt::new(1).unwrap(), Attempt::new(1).unwrap());

        assert_ne!(one.state, other.state);
        assert_ne!(one.verifier, other.verifier);
        assert!(one.verifier.len() >= 43, "RFC 7636 asks for 43 characters");
    }

    #[test]
    fn decoding_survives_broken_escapes() {
        assert_eq!(percent_decode("a%2Fb+c"), "a/b c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        assert_eq!(percent_decode("%é"), "%é");
    }
}
