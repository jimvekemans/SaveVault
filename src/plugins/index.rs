//! The signed plugin index: the one place SaveVault learns which plugin files to trust.

use super::PluginError;
use savevault_plugin_api::Index;

/// The minisign public key the index is signed with (the second line of `plugin-index.pub`,
/// made on 2026-12-18; `docs/PLUGINS.md`, section 7). Changing it means a new app release, and
/// plugins installed under the old key must be installed again.
pub const INDEX_PUBLIC_KEY: &str =
    "RWSohtY1rpmQc1YfzWexpTH4tjOlfe8qVnQEprFgT0WKzcqYBlVwHH04";

/// Where the index and its signature (`<URL>.minisig`) are published.
pub const INDEX_URL: &str =
    "https://github.com/jimvekemans/SaveVault/releases/download/plugins/plugins.json";

/// The public key an index must be signed with.
#[derive(Clone)]
pub struct TrustKey(minisign_verify::PublicKey);

impl std::fmt::Debug for TrustKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TrustKey(..)")
    }
}

impl TrustKey {
    /// From the base64 line of a minisign public key. `None` for an empty or unreadable key.
    pub fn from_base64(key: &str) -> Option<Self> {
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        minisign_verify::PublicKey::from_base64(key).ok().map(Self)
    }

    /// The key built into this program: `SAVEVAULT_PLUGIN_INDEX_KEY` when it was set at build
    /// time (a test build, or a fork with its own plugin list), else [`INDEX_PUBLIC_KEY`].
    pub fn built_in() -> Option<Self> {
        let key = option_env!("SAVEVAULT_PLUGIN_INDEX_KEY")
            .filter(|k| !k.trim().is_empty())
            .unwrap_or(INDEX_PUBLIC_KEY);
        Self::from_base64(key)
    }
}

/// An index whose signature has been checked, with the exact bytes and signature it came as
/// (kept next to an installed plugin, so it can be checked again before every start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIndex {
    pub index: Index,
    bytes: Vec<u8>,
    signature: String,
}

impl SignedIndex {
    /// Checks `signature` over `bytes` with `key`, then reads the index.
    pub fn verify(
        bytes: Vec<u8>,
        signature: String,
        key: &TrustKey,
    ) -> Result<Self, PluginError> {
        let parsed = minisign_verify::Signature::decode(&signature)
            .map_err(|_| PluginError::BadSignature)?;
        key.0
            .verify(&bytes, &parsed, false)
            .map_err(|_| PluginError::BadSignature)?;
        let index: Index = serde_json::from_slice(&bytes)
            .map_err(|err| PluginError::BadIndex(err.to_string()))?;
        Ok(Self {
            index,
            bytes,
            signature,
        })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn signature(&self) -> &str {
        &self.signature
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! A signing key for tests, made fresh in each test run.

    use super::*;

    pub struct TestSigner {
        secret: minisign::SecretKey,
        pub public_base64: String,
    }

    impl TestSigner {
        pub fn new() -> Self {
            let keys = minisign::KeyPair::generate_unencrypted_keypair(
                minisign::KeyAlgorithm::Ed25519,
            )
            .unwrap();
            let public_base64 = keys.pk.to_base64();
            Self {
                secret: keys.sk,
                public_base64,
            }
        }

        pub fn key(&self) -> TrustKey {
            TrustKey::from_base64(&self.public_base64).unwrap()
        }

        pub fn sign(&self, bytes: &[u8]) -> String {
            minisign::sign(None, &self.secret, bytes, None, None)
                .unwrap()
                .into_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::TestSigner;
    use super::*;

    #[test]
    fn an_index_signed_with_the_key_is_read() {
        let signer = TestSigner::new();
        let bytes = br#"{"sequence":3,"plugins":[]}"#.to_vec();
        let signature = signer.sign(&bytes);

        let signed = SignedIndex::verify(bytes, signature, &signer.key()).unwrap();

        assert_eq!(signed.index.sequence, 3);
    }

    #[test]
    fn an_index_changed_after_signing_or_signed_by_another_key_is_refused() {
        let signer = TestSigner::new();
        let stranger = TestSigner::new();
        let bytes = br#"{"sequence":3,"plugins":[]}"#.to_vec();
        let signature = signer.sign(&bytes);

        let changed = br#"{"sequence":9,"plugins":[]}"#.to_vec();
        assert!(matches!(
            SignedIndex::verify(changed, signature.clone(), &signer.key()),
            Err(PluginError::BadSignature)
        ));
        assert!(matches!(
            SignedIndex::verify(bytes, signature, &stranger.key()),
            Err(PluginError::BadSignature)
        ));
    }

    #[test]
    fn a_build_without_a_key_trusts_nothing() {
        assert!(TrustKey::from_base64("").is_none());
        assert!(TrustKey::from_base64("not a key").is_none());
    }

    #[test]
    fn the_key_built_into_savevault_is_a_readable_minisign_key() {
        assert!(
            TrustKey::from_base64(INDEX_PUBLIC_KEY).is_some(),
            "INDEX_PUBLIC_KEY must be the base64 line of plugin-index.pub"
        );
    }
}
