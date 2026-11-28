//! OpenID Connect configuration, read from the environment once at boot.
//!
//! `WAVEFLOW_AUTH_MODE` selects how people sign in. `local` keeps the
//! existing password-only behaviour. `hybrid` adds the provider's sign-in
//! button beside it. `oidc` removes local login everywhere: the provider is
//! the only way to create an account or connect.
//!
//! When `oidc` is selected, `WAVEFLOW_OIDC_ISSUER`, `WAVEFLOW_OIDC_CLIENT_ID`
//! and a client secret file are required, and `WAVEFLOW_OIDC_REQUIRED_GROUPS`
//! must be non-empty: an instance whose provider cannot say who is allowed in
//! refuses to boot rather than admitting everyone by accident.

use std::path::PathBuf;
use std::time::Duration;

use super::env::{parse_bool_env, parse_env, parse_positive_env, read_trimmed_env};
use super::AuthMode;

/// `WAVEFLOW_AUTH_MODE`: how people sign in. `local` by default.
pub(super) fn parse_auth_mode() -> anyhow::Result<AuthMode> {
    match read_trimmed_env("WAVEFLOW_AUTH_MODE")
        .as_deref()
        .unwrap_or("local")
    {
        "local" => Ok(AuthMode::Local),
        "hybrid" => Ok(AuthMode::Hybrid),
        "oidc" => Ok(AuthMode::Oidc),
        other => anyhow::bail!(
            "invalid WAVEFLOW_AUTH_MODE {other:?}: expected local, hybrid or oidc"
        ),
    }
}

/// `WAVEFLOW_OIDC_ISSUER`: the provider's issuer URL, as advertised by its
/// discovery document.
pub(super) fn parse_oidc_issuer() -> anyhow::Result<Option<String>> {
    Ok(read_trimmed_env("WAVEFLOW_OIDC_ISSUER"))
}

/// `WAVEFLOW_OIDC_CLIENT_ID`: the client id this server presents.
pub(super) fn parse_oidc_client_id() -> anyhow::Result<Option<String>> {
    Ok(read_trimmed_env("WAVEFLOW_OIDC_CLIENT_ID"))
}

/// `WAVEFLOW_OIDC_CLIENT_SECRET_FILE`: a file holding the client secret, read
/// at boot rather than carried in the unit environment.
pub(super) fn parse_oidc_client_secret_file() -> anyhow::Result<Option<PathBuf>> {
    Ok(read_trimmed_env("WAVEFLOW_OIDC_CLIENT_SECRET_FILE").map(PathBuf::from))
}

/// `WAVEFLOW_OIDC_PROVIDER_NAME`: the label on the sign-in button.
pub(super) fn parse_oidc_provider_name() -> anyhow::Result<String> {
    Ok(parse_env(
        "WAVEFLOW_OIDC_PROVIDER_NAME",
        "Sign in with Authelia",
    )?)
}

/// `WAVEFLOW_OIDC_REQUIRED_GROUPS`: comma-separated LLDAP/Authelia groups a
/// person must belong to (one of) to be admitted.
pub(super) fn parse_oidc_required_groups() -> anyhow::Result<Vec<String>> {
    Ok(std::env::var("WAVEFLOW_OIDC_REQUIRED_GROUPS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|group| !group.is_empty())
        .map(str::to_owned)
        .collect())
}

/// `WAVEFLOW_OIDC_ADMIN_GROUP`: the group whose members are administrators.
pub(super) fn parse_oidc_admin_group() -> anyhow::Result<String> {
    Ok(parse_env("WAVEFLOW_OIDC_ADMIN_GROUP", "waveflow_admin")?)
}

/// `WAVEFLOW_OIDC_AUTO_PROVISION`: whether a first sign-in creates an account
/// at once. `true` by default; `false` makes unknown identities wait for an
/// administrator to approve them.
pub(super) fn parse_oidc_auto_provision() -> anyhow::Result<bool> {
    Ok(parse_bool_env("WAVEFLOW_OIDC_AUTO_PROVISION", true)?)
}

/// `WAVEFLOW_OIDC_STATE_TTL_SECS`: how long the sign-in state/nonce is valid.
/// Five minutes by default.
pub(super) fn parse_oidc_state_ttl() -> anyhow::Result<Duration> {
    Ok(Duration::from_secs(parse_positive_env(
        "WAVEFLOW_OIDC_STATE_TTL_SECS",
        5 * 60u64,
    )?))
}

/// `WAVEFLOW_OIDC_REFRESH_TOKEN_TTL_SECS`: how long an OIDC-issued session's
/// refresh token may live. Twenty-four hours by default.
pub(super) fn parse_oidc_refresh_token_ttl() -> anyhow::Result<Duration> {
    Ok(Duration::from_secs(parse_positive_env(
        "WAVEFLOW_OIDC_REFRESH_TOKEN_TTL_SECS",
        24 * 60 * 60u64,
    )?))
}

/// `WAVEFLOW_REFRESH_TOKEN_TTL_SECS` is shortened when OIDC is the only way
/// in: LLDAP removal should cut sessions off promptly. Returns the value to
/// use when `auth_mode == Oidc`, otherwise the caller's existing value.
pub(super) fn refresh_token_ttl_for_mode(
    mode: AuthMode,
    configured: Duration,
) -> Duration {
    match mode {
        AuthMode::Oidc if configured > Duration::from_secs(24 * 60 * 60) => {
            Duration::from_secs(24 * 60 * 60)
        }
        _ => configured,
    }
}
