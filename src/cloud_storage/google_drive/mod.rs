//! Google Drive as a place for backups.
//!
//! Access is limited to the `drive.file` scope: SaveVault sees the files it made itself and
//! nothing else in the player's Drive. The backups are ordinary files in a folder called
//! "SaveVault Backups", so the player can look at, download or delete them there.

mod api;
#[cfg(test)]
mod fake_google;
mod sign_in;
mod store;

use super::{
    BackupStore, OAuthClient, SignInSession, StorageAccount, StorageError,
    StorageProvider, StorageProviderKind,
};
use crate::models::Secret;
use api::DriveApi;
use serde::{Deserialize, Serialize};
use store::DriveStore;

const PROVIDER: StorageProviderKind = StorageProviderKind::GoogleDrive;
const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
pub const CLIENT_ID_VARIABLE: &str = "SAVEVAULT_GOOGLE_CLIENT_ID";
pub const CLIENT_SECRET_VARIABLE: &str = "SAVEVAULT_GOOGLE_CLIENT_SECRET";

/// SaveVault's own registration with Google: the environment, then what this copy was
/// built with. Empty when it has neither.
fn built_in_client() -> OAuthClient {
    let resolve = |variable: &str, built_in: Option<&str>| {
        [std::env::var(variable).ok(), built_in.map(str::to_string)]
            .into_iter()
            .flatten()
            .map(|value| value.trim().to_string())
            .find(|value| !value.is_empty())
            .unwrap_or_default()
    };
    OAuthClient {
        id: resolve(
            CLIENT_ID_VARIABLE,
            option_env!("SAVEVAULT_GOOGLE_CLIENT_ID"),
        ),
        secret: Secret::new(resolve(
            CLIENT_SECRET_VARIABLE,
            option_env!("SAVEVAULT_GOOGLE_CLIENT_SECRET"),
        )),
    }
}

/// The player's own key when they made a whole one, else the built-in one, else why neither
/// can be used.
fn choose_client<'a>(
    own: Option<&'a OAuthClient>,
    built_in: &'a OAuthClient,
) -> Result<&'a OAuthClient, StorageError> {
    own.filter(|client| client.is_complete())
        .or_else(|| built_in.is_complete().then_some(built_in))
        .ok_or(StorageError::KeyNeeded {
            provider: PROVIDER,
            id_variable: CLIENT_ID_VARIABLE,
            secret_variable: CLIENT_SECRET_VARIABLE,
        })
}

/// Where Google answers; a test stands in a server of its own.
#[derive(Debug, Clone)]
struct Endpoints {
    authorize: String,
    token: String,
    api: String,
}

impl Endpoints {
    fn google() -> Self {
        Self {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            api: "https://www.googleapis.com".into(),
        }
    }
}

/// What opens the player's Drive again. It names the client it was made with, because a
/// refresh token only works for that one: an account keeps working when a later release (or
/// a build without one) has another.
#[derive(Serialize, Deserialize)]
struct DriveCredential {
    client_id: String,
    client_secret: Secret,
    refresh_token: Secret,
}

impl DriveCredential {
    fn to_secret(&self) -> Secret {
        Secret::new(
            serde_json::to_string(self).expect("three strings always serialize"),
        )
    }

    fn from_secret(secret: &Secret) -> Result<Self, StorageError> {
        serde_json::from_str(secret.expose()).map_err(|_| StorageError::SignInExpired {
            provider: PROVIDER,
            reason: "what is stored in secrets.json cannot be read".into(),
        })
    }
}

pub struct GoogleDrive {
    client: OAuthClient,
    endpoints: Endpoints,
}

impl GoogleDrive {
    pub fn from_environment() -> Self {
        Self {
            client: built_in_client(),
            endpoints: Endpoints::google(),
        }
    }
}

impl StorageProvider for GoogleDrive {
    fn kind(&self) -> StorageProviderKind {
        PROVIDER
    }

    fn has_built_in_client(&self) -> bool {
        self.client.is_complete()
    }

    fn sign_in(
        &self,
        session: &SignInSession<'_>,
    ) -> Result<StorageAccount, StorageError> {
        let client = choose_client(session.own_client, &self.client)?;
        let credential = sign_in::ask_player(client, &self.endpoints, session)?;
        let secret = credential.to_secret();
        let label =
            DriveApi::new(credential, self.endpoints.clone()).account_label()?;
        Ok(StorageAccount {
            provider: PROVIDER,
            label,
            credential: secret,
        })
    }

    fn open(
        &self,
        account: &StorageAccount,
    ) -> Result<Box<dyn BackupStore>, StorageError> {
        let credential = DriveCredential::from_secret(&account.credential)?;
        let api = DriveApi::new(credential, self.endpoints.clone());
        Ok(Box::new(DriveStore::new(api)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_without_a_client_says_which_setting_is_missing() {
        let drive = GoogleDrive {
            client: OAuthClient::default(),
            endpoints: Endpoints::google(),
        };
        let session = SignInSession {
            open_page: &|_| panic!("no page may open"),
            stop_requested: &|| false,
            own_client: None,
        };

        let refused = drive.sign_in(&session).unwrap_err();

        assert!(
            matches!(refused, StorageError::KeyNeeded { .. }),
            "{refused}"
        );
        assert!(
            refused.to_string().contains("Settings > Cloud"),
            "{refused}"
        );
        assert!(
            refused.to_string().contains(CLIENT_ID_VARIABLE),
            "{refused}"
        );
    }

    fn key(id: &str) -> OAuthClient {
        OAuthClient {
            id: id.into(),
            secret: Secret::new("secret"),
        }
    }

    #[test]
    fn the_players_own_key_wins_over_the_built_in_one() {
        let own = key("mine");
        let built_in = key("built-in");
        assert_eq!(choose_client(Some(&own), &built_in).unwrap().id, "mine");
        assert_eq!(choose_client(None, &built_in).unwrap().id, "built-in");
    }

    #[test]
    fn a_half_entered_own_key_falls_back_to_the_built_in_one() {
        let half = OAuthClient {
            id: "mine".into(),
            secret: Secret::default(),
        };
        let built_in = key("built-in");
        assert_eq!(
            choose_client(Some(&half), &built_in).unwrap().id,
            "built-in"
        );
        assert!(choose_client(Some(&half), &OAuthClient::default()).is_err());
    }

    #[test]
    fn a_credential_survives_storage_and_never_shows_in_debug_output() {
        let secret = DriveCredential {
            client_id: "client".into(),
            client_secret: Secret::new("s3cret"),
            refresh_token: Secret::new("refresh"),
        }
        .to_secret();

        let read = DriveCredential::from_secret(&secret).unwrap();

        assert_eq!(read.refresh_token.expose(), "refresh");
        assert_eq!(read.client_id, "client");
        assert!(!format!("{secret:?}").contains("refresh"));
        assert!(matches!(
            DriveCredential::from_secret(&Secret::new("{}")),
            Err(StorageError::SignInExpired { .. })
        ));
    }
}
