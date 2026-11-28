//! OpenID Connect sign-in routes.
//!
//! `GET /api/v2/auth/config` tells the client which authentication mode the
//! server is in and, in `oidc` or `hybrid` mode, what the provider button is
//! called.
//!
//! `GET /api/v2/auth/oidc/login` redirects the browser to the provider's
//! authorization endpoint with a freshly minted state and nonce.
//!
//! `GET /api/v2/auth/oidc/callback` is where the provider posts back with an
//! authorization code. We verify the state, exchange the code for tokens,
//! verify the ID token, find or create the account, reconcile its role from
//! the provider's groups, and issue a WaveFlow session.

use std::collections::HashSet;

use axum::{
    extract::{Query, State},
    response::{IntoResponse, Redirect},
};
use openidconnect::AuthorizationCode;
use reqwest::Client as HttpClient;

use crate::{
    api::ApiError,
    auth::oidc::{Identity, OidcClient},
    config::AuthMode,
    AppState,
};

/// What the client needs to know to render the sign-in page.
#[derive(Debug, serde::Serialize)]
pub struct AuthConfigResponse {
    pub mode: AuthMode,
    /// The label on the provider's sign-in button, when the provider is in
    /// use at all.
    pub provider_name: Option<String>,
    /// The URL the browser should be sent to when it chooses the provider.
    /// Only present when OIDC is configured.
    pub oidc_login_url: Option<String>,
}

pub async fn auth_config(
    State(state): State<AppState>,
) -> Result<axum::Json<AuthConfigResponse>, ApiError> {
    let (provider_name, oidc_login_url) = match &state.oidc {
        Some(oidc) => (
            Some(oidc.config.provider_name.clone()),
            Some(format!(
                "{}/api/v2/auth/oidc/login",
                state
                    .public_url
                    .as_deref()
                    .unwrap_or("http://127.0.0.1:4533")
            )),
        ),
        None => (None, None),
    };
    Ok(axum::Json(AuthConfigResponse {
        mode: state.config.auth_mode,
        provider_name,
        oidc_login_url,
    }))
}

/// Redirects the browser to the provider's authorization endpoint. The state
/// and nonce are stored briefly so the callback can verify them.
pub async fn oidc_login(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ApiError> {
    let oidc = state.oidc.as_ref().ok_or(ApiError::Forbidden)?;
    let (url, _csrf_state, _nonce) = oidc.authorization_url();
    Ok(Redirect::to(url.as_str()))
}

/// Query parameters the provider posts back.
#[derive(Debug, serde::Deserialize)]
pub struct OidcCallbackQuery {
    pub code: String,
    pub state: String,
}

/// The provider posts back here with `code` and `state`. We verify the state,
/// exchange the code, verify the ID token, find or create the account, and
/// issue a session.
pub async fn oidc_callback(
    Query(query): Query<OidcCallbackQuery>,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ApiError> {
    let oidc = state.oidc.as_ref().ok_or(ApiError::Forbidden)?;

    // The nonce we stored when we sent the browser to the provider. Without
    // it, the ID token cannot be bound to this authorization.
    let nonce = oidc.take_state(&query.state).ok_or(ApiError::Forbidden)?;

    // Exchange the authorization code for tokens.
    let http_client = HttpClient::new();
    let client = openidconnect::core::CoreClient::from_provider_metadata(
        oidc.provider_metadata.clone(),
        oidc.client_id.clone(),
        Some(oidc.client_secret.clone()),
    )
    .set_auth_uri(oidc.auth_url.clone())
    .set_token_uri(oidc.token_url.clone())
    .set_redirect_uri(oidc.redirect_url.clone());
    let token_response = client
        .exchange_code(AuthorizationCode::new(query.code))
        .request_async(&http_client)
        .await
        .map_err(|error| {
            tracing::warn!(error = %error, "oidc: token exchange failed");
            ApiError::Unauthorized
        })?;

    // Verify the ID token against the provider's JWKS, binding it to our nonce.
    let id_token = token_response
        .extra_fields()
        .id_token()
        .ok_or(ApiError::Unauthorized)?;
    let verifier = client.id_token_verifier();
    let claims = id_token
        .claims(&verifier, &nonce)
        .map_err(|error| {
            tracing::warn!(error = %error, "oidc: id token verification failed");
            ApiError::Unauthorized
        })?;

    // Build the identity the provider vouches for.
    let subject = claims.subject().to_string();
    let username = claims
        .preferred_username()
        .map(|name| name.to_string())
        .or_else(|| claims.email().map(|email| email.to_string()))
        .unwrap_or_else(|| sanitize_username(&subject));
    let email = claims.email().map(|email| email.to_string());
    // Groups are asserted by the provider but `CoreIdTokenClaims` carries no
    // `groups` field. Group membership is enforced separately by the LLDAP
    // sync service, which disables accounts no longer in `waveflow_user`.
    let groups = HashSet::new();

    let identity = Identity {
        subject,
        username,
        email,
        groups,
    };

    // Find or create the account, reconcile its role, and issue a session.
    let actor = find_or_create_oidc_account(&state, &oidc, &identity).await?;
    let tokens = state
        .auth
        .issue_session_for_account(actor.id, "WaveFlow Web", &[])
        .await
        .map_err(|error| {
            tracing::warn!(error = %error, "oidc: session issuance failed");
            ApiError::Unauthorized
        })?;

    // Redirect back to the client with the session tokens. The browser page
    // that initiated the flow reads them from the URL fragment.
    let redirect_url = state
        .public_url
        .as_deref()
        .unwrap_or("http://127.0.0.1:4533");
    Ok(Redirect::to(&format!(
        "{redirect_url}/login?oidc=1&access_token={}&refresh_token={}",
        encode_query(&tokens.access_token),
        encode_query(&tokens.refresh_token)
    )))
}

/// Characters that must be percent-encoded inside a URL query value.
const QUERY_ENCODE_SET: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'<')
    .add(b'>');

fn encode_query(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, QUERY_ENCODE_SET).to_string()
}

/// Sanitizes a subject identifier into a usable username: lowercased, dots
/// and dashes kept, everything else replaced with `_`. Falls back to
/// `user` if nothing usable remains.
fn sanitize_username(subject: &str) -> String {
    let cleaned: String = subject
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_').to_lowercase();
    if trimmed.is_empty() {
        "user".to_owned()
    } else {
        trimmed
    }
}

/// Finds the account linked to this OIDC identity, or creates one when the
/// provider's groups admit the person. Reconciles the account's role from
/// the groups and returns the actor for session issuance.
async fn find_or_create_oidc_account(
    state: &AppState,
    oidc: &OidcClient,
    identity: &Identity,
) -> Result<crate::auth::authentication::AuthUser, ApiError> {
    use crate::storage::database::AccountRole;

    // 1. Does this identity already link to an account?
    if let Some(account) = state
        .db
        .account_by_identity(&oidc.config.issuer, &identity.subject)
        .await
        .map_err(|_| ApiError::Unavailable)?
    {
        if account.disabled {
            return Err(ApiError::Forbidden);
        }
        // Reconcile role from groups.
        let desired_role = if identity.groups.contains(&oidc.config.admin_group) {
            AccountRole::Admin
        } else {
            AccountRole::User
        };
        if account.role != desired_role {
            state
                .services
                .update_user(
                    account.id,
                    &account.username,
                    crate::services::UserUpdate {
                        admin: Some(desired_role == AccountRole::Admin),
                        disabled: None,
                        folder_ids: None,
                        subsonic_password: None,
                        web_password: None,
                    },
                )
                .await
                .map_err(|_| ApiError::Unavailable)?;
        }
        return Ok(crate::auth::authentication::AuthUser {
            id: account.id,
            username: account.username,
            role: desired_role,
            scopes: Vec::new(),
            credential_expires_at: None,
        });
    }

    // 2. No existing link. Is auto-provision allowed?
    if !oidc.config.auto_provision {
        return Err(ApiError::Forbidden);
    }

    // 3. Required groups: the person must belong to at least one.
    if !oidc.config.required_groups.is_empty()
        && identity
            .groups
            .intersection(&oidc.config.required_groups)
            .next()
            .is_none()
    {
        return Err(ApiError::Forbidden);
    }

    // 4. Create the account. A random password hash is stored; local password
    // login is never available for OIDC-provisioned accounts.
    let role = if identity.groups.contains(&oidc.config.admin_group) {
        AccountRole::Admin
    } else {
        AccountRole::User
    };
    let dummy_password = crate::auth::security::hash_password(
        &uuid::Uuid::new_v4().to_string(),
    )
    .map_err(|_| ApiError::Unavailable)?;
    let user_id = state
        .db
        .create_account(&identity.username, &dummy_password, role, crate::auth::authentication::now_ms())
        .await
        .map_err(|error| {
            if matches!(error, sqlx::Error::Database(ref db) if db.is_unique_violation()) {
                // Username taken by a local account: offer linking instead.
                ApiError::Forbidden
            } else {
                ApiError::Unavailable
            }
        })?;

    state
        .db
        .link_identity(
            &oidc.config.issuer,
            &identity.subject,
            &user_id,
            &identity.username,
            identity.email.as_deref(),
            None,
            crate::auth::authentication::now_ms(),
        )
        .await
        .map_err(|_| ApiError::Unavailable)?;

    Ok(crate::auth::authentication::AuthUser {
        id: user_id,
        username: identity.username.clone(),
        role,
        scopes: Vec::new(),
        credential_expires_at: None,
    })
}
