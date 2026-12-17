//! The requests SaveVault sends to Google: one client with timeouts, an access token that is
//! renewed when it runs out, and Google's error answers turned into [`StorageError`].

use super::{DriveCredential, Endpoints, PROVIDER};
use crate::cloud_storage::StorageError;
use crate::models::Secret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use ureq::http::Response;
use ureq::{Agent, Body, SendBody};

const USER_AGENT: &str = concat!("savevault/", env!("CARGO_PKG_VERSION"));
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// For one request. Files travel in parts, each a request of its own, so this is generous
/// for a slow line and still ends a connection that went silent.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// A token this close to its end is renewed before it is used.
const TOKEN_MARGIN: Duration = Duration::from_secs(60);

pub(super) type Reply = Response<Body>;

/// A request to the Drive API, without the sign-in.
pub(super) struct ApiCall<'a> {
    /// What it is for, as the player would say it: "listing the backups".
    pub step: &'static str,
    pub method: Method,
    pub path: &'a str,
    pub query: &'a [(&'a str, &'a str)],
    pub headers: &'a [(&'a str, &'a str)],
    pub json: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Method {
    Get,
    Post,
    Patch,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
        }
    }
}

/// A client that hands every answer back, whatever its status.
pub(super) fn google_agent() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(REQUEST_TIMEOUT))
        // Drive says "send the next part" with a 308, which is no redirect; and a sign-in is
        // never carried to another address.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .user_agent(USER_AGENT)
        // A compressed answer would no longer have the length that was asked for.
        .accept_encoding("identity")
        .build()
        .into()
}

pub(super) fn unreachable(
    step: &'static str,
) -> impl FnOnce(ureq::Error) -> StorageError {
    move |err| StorageError::Unreachable {
        provider: PROVIDER,
        step,
        reason: err.to_string(),
    }
}

#[derive(Deserialize)]
pub(super) struct TokenReply {
    pub access_token: Secret,
    #[serde(default)]
    pub expires_in: u64,
    #[serde(default)]
    pub refresh_token: Option<Secret>,
    #[serde(default)]
    pub scope: String,
}

/// `{"error": "invalid_grant", "error_description": "..."}`: how the sign-in service refuses.
#[derive(Deserialize, Default)]
#[serde(default)]
struct TokenRefusal {
    error: String,
    error_description: String,
}

/// Asks the sign-in service for tokens.
pub(super) fn request_token(
    agent: &Agent,
    endpoints: &Endpoints,
    form: &[(&str, &str)],
) -> Result<TokenReply, StorageError> {
    const STEP: &str = "signing in";
    let mut reply = agent
        .post(&endpoints.token)
        .send_form(form.iter().copied())
        .map_err(unreachable(STEP))?;
    let status = reply.status().as_u16();
    if status == 200 {
        return read_json(&mut reply, STEP);
    }
    let refusal: TokenRefusal = read_json(&mut reply, STEP).unwrap_or_default();
    let reason = match (refusal.error_description.as_str(), refusal.error.as_str()) {
        ("", "") => format!("HTTP {status}"),
        ("", code) => code.to_string(),
        (text, _) => text.to_string(),
    };
    Err(match refusal.error.as_str() {
        "invalid_grant" | "invalid_client" | "unauthorized_client" => {
            StorageError::SignInExpired {
                provider: PROVIDER,
                reason,
            }
        }
        _ => StorageError::Rejected {
            provider: PROVIDER,
            step: STEP,
            status,
            reason,
        },
    })
}

pub(super) fn read_json<T: DeserializeOwned>(
    reply: &mut Reply,
    step: &'static str,
) -> Result<T, StorageError> {
    reply.body_mut().read_json().map_err(unreachable(step))
}

/// `{"error": {"message": "...", "errors": [{"reason": "..."}]}}`: how the Drive API refuses.
#[derive(Deserialize, Default)]
#[serde(default)]
struct ApiRefusal {
    error: ApiRefusalDetails,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApiRefusalDetails {
    message: String,
    errors: Vec<ApiRefusalReason>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApiRefusalReason {
    reason: String,
}

/// Why the Drive API answered `reply`, which is not a success.
pub(super) fn refusal(reply: &mut Reply, step: &'static str) -> StorageError {
    let status = reply.status().as_u16();
    let details = read_json::<ApiRefusal>(reply, step)
        .unwrap_or_default()
        .error;
    if details
        .errors
        .iter()
        .any(|e| e.reason == "storageQuotaExceeded")
    {
        return StorageError::StorageFull { provider: PROVIDER };
    }
    if status == 401 {
        return StorageError::SignInExpired {
            provider: PROVIDER,
            reason: "Google does not accept it any more".into(),
        };
    }
    StorageError::Rejected {
        provider: PROVIDER,
        step,
        status,
        reason: if details.message.is_empty() {
            "no reason given".into()
        } else {
            details.message
        },
    }
}

struct AccessToken {
    value: Secret,
    valid_until: Instant,
}

/// The signed-in Drive API.
pub(super) struct DriveApi {
    pub agent: Agent,
    credential: DriveCredential,
    endpoints: Endpoints,
    token: Mutex<Option<AccessToken>>,
}

impl DriveApi {
    pub(super) fn new(credential: DriveCredential, endpoints: Endpoints) -> Self {
        Self {
            agent: google_agent(),
            credential,
            endpoints,
            token: Mutex::new(None),
        }
    }

    /// Sends `call` and returns the answer if it is a success. A token that Google stopped
    /// accepting early is renewed once.
    pub(super) fn send(&self, call: &ApiCall<'_>) -> Result<Reply, StorageError> {
        let mut reply = self.send_once(call)?;
        if reply.status().as_u16() == 401 {
            self.forget_token();
            reply = self.send_once(call)?;
        }
        if !reply.status().is_success() {
            return Err(refusal(&mut reply, call.step));
        }
        Ok(reply)
    }

    pub(super) fn fetch<T: DeserializeOwned>(
        &self,
        call: &ApiCall<'_>,
    ) -> Result<T, StorageError> {
        read_json(&mut self.send(call)?, call.step)
    }

    fn send_once(&self, call: &ApiCall<'_>) -> Result<Reply, StorageError> {
        let token = self.access_token()?;
        let mut request = ureq::http::Request::builder()
            .method(call.method.name())
            .uri(self.address(call))
            .header("Authorization", format!("Bearer {}", token.expose()));
        for (name, value) in call.headers {
            request = request.header(*name, *value);
        }
        let failed = unreachable(call.step);
        match &call.json {
            Some(json) => request
                .header("Content-Type", "application/json; charset=UTF-8")
                .body(json.to_string())
                .map_err(ureq::Error::from)
                .and_then(|request| self.agent.run(request)),
            None => request
                .body(SendBody::none())
                .map_err(ureq::Error::from)
                .and_then(|request| self.agent.run(request)),
        }
        .map_err(failed)
    }

    fn address(&self, call: &ApiCall<'_>) -> String {
        let query: Vec<String> = call
            .query
            .iter()
            .map(|(name, value)| format!("{name}={}", percent_encode(value)))
            .collect();
        format!("{}{}?{}", self.endpoints.api, call.path, query.join("&"))
    }

    fn access_token(&self) -> Result<Secret, StorageError> {
        let mut token = self.token.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(known) = token.as_ref()
            && known.valid_until > Instant::now()
        {
            return Ok(known.value.clone());
        }
        let reply = request_token(
            &self.agent,
            &self.endpoints,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &self.credential.client_id),
                ("client_secret", self.credential.client_secret.expose()),
                ("refresh_token", self.credential.refresh_token.expose()),
            ],
        )?;
        let lifetime =
            Duration::from_secs(reply.expires_in).saturating_sub(TOKEN_MARGIN);
        *token = Some(AccessToken {
            value: reply.access_token.clone(),
            valid_until: Instant::now() + lifetime,
        });
        Ok(reply.access_token)
    }

    fn forget_token(&self) {
        *self.token.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// The e-mail address of the account, so the player can see which one it is.
    pub(super) fn account_label(&self) -> Result<String, StorageError> {
        #[derive(Deserialize)]
        struct About {
            user: User,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct User {
            #[serde(default)]
            email_address: String,
            #[serde(default)]
            display_name: String,
        }
        let about: About = self.fetch(&ApiCall {
            step: "reading the account's name",
            method: Method::Get,
            path: "/drive/v3/about",
            query: &[("fields", "user(emailAddress,displayName)")],
            headers: &[],
            json: None,
        })?;
        let User {
            email_address,
            display_name,
        } = about.user;
        Ok([email_address, display_name]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or_else(|| "your account".into()))
    }
}

/// Encodes everything but the characters that never need it (RFC 3986).
pub(super) fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}
