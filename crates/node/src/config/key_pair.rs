//! An Alpaca connection's key ID and secret key, from environment variables or delivered secrets.

use anyhow::{Context, ensure};
use serde::Deserialize;

use crate::config::{ApiKey, SecretName, VenueConnection};

/// An API key ID and its secret key, named as two environment variables or two delivered secrets,
/// never both. Until both of its delivered secrets arrive the connection stays off, under
/// `secret_missing`; a named variable that is unset stops the node's start. A production build
/// refuses the environment fields: the guest has no environment to set them in.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyPairSection {
    /// The environment variable holding the API key ID, in place of `key_id_secret`.
    pub key_id_env: Option<String>,
    /// The environment variable holding the API secret key, in place of `secret_key_secret`.
    pub secret_key_env: Option<String>,
    /// The delivered secret holding the API key ID, in place of `key_id_env`.
    pub key_id_secret: Option<SecretName>,
    /// The delivered secret holding the API secret key, in place of `secret_key_env`.
    pub secret_key_secret: Option<SecretName>,
}

impl KeyPairSection {
    /// Checks that the fields name one source, each half of it together.
    /// Error cases:
    /// - one of `key_id_env` and `secret_key_env`, or of `key_id_secret` and `secret_key_secret`,
    ///   is set without the other
    /// - both environment variables and delivered secrets are named, or neither
    pub(super) fn validate(&self, name: &str) -> anyhow::Result<()> {
        ensure!(
            self.key_id_env.is_some() == self.secret_key_env.is_some(),
            "{name} key_pair must set key_id_env and secret_key_env together"
        );
        ensure!(
            self.key_id_secret.is_some() == self.secret_key_secret.is_some(),
            "{name} key_pair must set key_id_secret and secret_key_secret together"
        );
        ensure!(
            self.key_id_env.is_none() || self.key_id_secret.is_none(),
            "{name} key_pair names both environment variables and delivered secrets"
        );
        ensure!(
            self.key_id_env.is_some() || self.key_id_secret.is_some(),
            "{name} key_pair must name its key ID and secret key by environment variable or delivered secret"
        );
        Ok(())
    }

    /// The key ID and secret key from the variables this section names, looked up through `env`, or
    /// `None` when it names no variables.
    /// Error cases:
    /// - a named variable is unset or empty
    pub fn from_env(&self, env: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<(ApiKey, ApiKey)>> {
        let (Some(id), Some(secret)) = (&self.key_id_env, &self.secret_key_env) else { return Ok(None) };
        let read =
            |var: &String, field: &str| ApiKey::from_env(var, &env).with_context(|| format!("alpaca key_pair.{field}"));
        Ok(Some((read(id, "key_id_env")?, read(secret, "secret_key_env")?)))
    }
}

impl VenueConnection {
    /// The environment variables the connection names for its credentials, as the fields that name
    /// them, which a production build refuses.
    pub(crate) fn environment_fields(&self) -> Vec<String> {
        let name = self.venue.name();
        let key = self.api_key_env.iter().map(|_| format!("{name} api_key_env"));
        let pair = self.key_pair.iter().flat_map(|pair| {
            [("key_id_env", &pair.key_id_env), ("secret_key_env", &pair.secret_key_env)]
                .into_iter()
                .filter(|(_, var)| var.is_some())
                .map(move |(field, _)| format!("{name} key_pair.{field}"))
        });
        key.chain(pair).collect()
    }
}
