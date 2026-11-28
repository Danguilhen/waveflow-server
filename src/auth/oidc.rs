//! OpenID Connect relying party: sign people in through Authelia/LLDAP,
//! verify the ID token, create or link their account, and issue a WaveFlow
//! session.
//!
//! The flow is Authorization Code + PKCE (RFC 7636), with a nonce bound to
//! the ID token (OpenID Connect Core). The browser is redirected to the
//! provider, which posts back to `/api/v2/auth/oidc/callback` with a code and
//! the state we issued. We exchange the code, verify the ID token against the
//! provider's JSON Web Key Set, and map `groups` to WaveFlow roles.
//!
//! `WAVEFLOW_AUTH_MODE=oidc` makes this the only way in: local password login,
//! first-run setup and local account creation are all refused.
//!
//! A pending authorization lives for `WAVEFLOW_OIDC_STATE_TTL_SECS` (five
//! minutes by default). Expired ones are swept on every use, so no background
//! task is needed.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use dashmap::DashMap;
use openidconnect::core::{
    CoreClient, CoreProviderMetadata, CoreResponseType,
};
use openidconnect::{
    AdditionalClaims, AuthUrl, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce, RedirectUrl,
    Scope, TokenUrl,
};
use url::Url;

use crate::config::{AuthMode, Config};

/// Claims the provider may assert beyond the OIDC core set.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct GroupClaims {
    /// The groups the person belongs to, as strings.
    pub groups: Option<Vec<String>>,
}

impl AdditionalClaims for GroupClaims {}

/// What the provider vouches for, after the ID token has been verified.
#[derive(Debug, Clone)]
pub struct Identity {
    /// The provider's stable identifier for this person (`sub`).
    pub subject: String,
    /// The username to create or match on: `preferred_username`, then email
    /// local-part, then a sanitized form of the subject.
    pub username: String,
    /// The email address, if the provider sent one.
    pub email: Option<String>,
    /// The groups the provider says this person is in.
    pub groups: HashSet<String>,
}

/// A pending authorization: the state (CSRF) and nonce we issued, plus when
/// so an expired one can be swept.
#[derive(Debug, Clone)]
pub struct PendingAuthorization {
    pub state: CsrfToken,
    pub nonce: Nonce,
    pub created_at: i64,
}

/// Short-lived authorizations awaiting their callback.
#[derive(Debug, Default)]
pub struct PendingStore {
    /// `state` -> pending authorization. Swept lazily: entries older than the
    /// TTL are dropped whenever the map is touched.
    states: DashMap<String, PendingAuthorization>,
}

impl PendingStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a freshly minted state/nonce pair.
    pub fn insert(&self, state: CsrfToken, nonce: Nonce, ttl: std::time::Duration) {
        let now = now_ms();
        self.states.insert(
            state.secret().clone(),
            PendingAuthorization {
                state,
                nonce,
                created_at: now,
            },
        );
        self.sweep(ttl);
    }

    /// Takes and validates a state returned by the provider. Returns the
    /// stored nonce if the state exists and is still fresh.
    pub fn take(&self, state: &str, ttl: std::time::Duration) -> Option<Nonce> {
        let entry = self.states.remove(state);
        let pending = entry.map(|(_, pending)| pending);
        let now = now_ms();
        let fresh = pending
            .as_ref()
            .map(|pending| now.saturating_sub(pending.created_at) < ttl.as_millis() as i64)
            .unwrap_or(false);
        if fresh {
            pending.map(|p| p.nonce)
        } else {
            None
        }
    }

    /// Drops expired entries.
    pub fn sweep(&self, ttl: std::time::Duration) {
        let now = now_ms();
        self.states.retain(|_, pending| {
            now.saturating_sub(pending.created_at) < ttl.as_millis() as i64
        });
    }
}

/// Everything needed to build an OIDC client at boot: the provider's
/// discovery document and this server's client credentials. The actual
/// `CoreClient` is reconstructed on each use, so no generic parameter
/// leaks into `AppState`.
#[derive(Debug, Clone)]
pub struct OidcClient {
    pub provider_metadata: CoreProviderMetadata,
    pub client_id: ClientId,
    pub client_secret: ClientSecret,
    pub auth_url: AuthUrl,
    pub token_url: TokenUrl,
    pub redirect_url: RedirectUrl,
    pub config: OidcConfig,
    pub pending: Arc<PendingStore>,
}

/// The provider's settings, all from environment variables.
#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub provider_name: String,
    pub required_groups: HashSet<String>,
    pub admin_group: String,
    pub auto_provision: bool,
    pub state_ttl: std::time::Duration,
    pub refresh_token_ttl: std::time::Duration,
}

impl OidcClient {
    /// Discovers the provider at `issuer` and stores everything needed to
    /// build a client on each request. Fails at boot if the issuer cannot be
    /// reached or its JWKS endpoint cannot be fetched.
    pub async fn discover(
        config: &Config,
        http_client: &reqwest::Client,
    ) -> anyhow::Result<Option<Self>> {
        match &config.auth_mode {
            AuthMode::Oidc => {
                let issuer = config.oidc_issuer.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("WAVEFLOW_AUTH_MODE=oidc requires WAVEFLOW_OIDC_ISSUER")
                })?;
                let client_id_str = config.oidc_client_id.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("WAVEFLOW_AUTH_MODE=oidc requires WAVEFLOW_OIDC_CLIENT_ID")
                })?;
                let secret_file = config.oidc_client_secret_file.as_deref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "WAVEFLOW_AUTH_MODE=oidc requires WAVEFLOW_OIDC_CLIENT_SECRET_FILE"
                    )
                })?;
                let client_secret_str = std::fs::read_to_string(secret_file)
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "could not read OIDC client secret file {}: {error}",
                            secret_file.display()
                        )
                    })?
                    .trim()
                    .to_owned();

                let issuer_url = IssuerUrl::new(issuer.to_owned()).map_err(|error| {
                    anyhow::anyhow!("invalid WAVEFLOW_OIDC_ISSUER {issuer}: {error}")
                })?;

                let provider_metadata = CoreProviderMetadata::discover_async(issuer_url, http_client)
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "could not discover OIDC provider at {issuer}: {error}"
                        )
                    })?;

                let auth_url = provider_metadata.authorization_endpoint().clone();
                let token_url = provider_metadata
                    .token_endpoint()
                    .ok_or_else(|| anyhow::anyhow!("provider has no token endpoint"))?
                    .clone();

                let public_url = config
                    .public_url
                    .as_deref()
                    .unwrap_or("http://127.0.0.1:4533");
                let redirect_url = RedirectUrl::new(format!(
                    "{public_url}/api/v2/auth/oidc/callback"
                ))
                .map_err(|error| anyhow::anyhow!("invalid redirect URL: {error}"))?;

                let required_groups: HashSet<String> = config
                    .oidc_required_groups
                    .iter()
                    .cloned()
                    .collect();

                Ok(Some(Self {
                    provider_metadata,
                    client_id: ClientId::new(client_id_str.to_owned()),
                    client_secret: ClientSecret::new(client_secret_str),
                    auth_url,
                    token_url,
                    redirect_url,
                    config: OidcConfig {
                        issuer: issuer.to_owned(),
                        client_id: client_id_str.to_owned(),
                        provider_name: config.oidc_provider_name.clone(),
                        required_groups,
                        admin_group: config.oidc_admin_group.clone(),
                        auto_provision: config.oidc_auto_provision,
                        state_ttl: config.oidc_state_ttl,
                        refresh_token_ttl: config.oidc_refresh_token_ttl,
                    },
                    pending: Arc::new(PendingStore::new()),
                }))
            }
            AuthMode::Local | AuthMode::Hybrid => Ok(None),
        }
    }

    /// Returns the issuer URL this server authenticates against.
    pub fn issuer(&self) -> &str {
        &self.config.issuer
    }

    /// The URL to send a browser to: the provider's authorization endpoint
    /// with our client id, scopes, a fresh state and nonce.
    pub fn authorization_url(&self) -> (Url, CsrfToken, Nonce) {
        let client = CoreClient::from_provider_metadata(
            self.provider_metadata.clone(),
            self.client_id.clone(),
            Some(self.client_secret.clone()),
        )
        .set_auth_uri(self.auth_url.clone())
        .set_token_uri(self.token_url.clone())
        .set_redirect_uri(self.redirect_url.clone());
        let (auth_url, csrf_state, nonce) = client
            .authorize_url(
                openidconnect::AuthenticationFlow::<CoreResponseType>::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .add_scope(Scope::new("openid".to_owned()))
            .add_scope(Scope::new("profile".to_owned()))
            .add_scope(Scope::new("email".to_owned()))
            .add_scope(Scope::new("groups".to_owned()))
            .url();

        self.pending.insert(csrf_state.clone(), nonce.clone(), self.config.state_ttl);
        (auth_url, csrf_state, nonce)
    }

    /// Takes the pending state matching `presented` and returns its nonce, or
    /// `None` when it is unknown or expired.
    pub fn take_state(&self, presented: &str) -> Option<Nonce> {
        self.pending.take(presented, self.config.state_ttl)
    }
}

/// Current time in epoch milliseconds.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock is before the epoch")
        .as_millis() as i64
}
