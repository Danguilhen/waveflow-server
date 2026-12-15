//! Cover Art Archive images for the request screens (RFC-032 decision 7).
//!
//! The archive answers an image request with a redirect to the Internet
//! Archive, which stores the files. The fetch follows redirects by hand under
//! the podcast fetcher's address rules, and every hop must stay on the
//! archive's own hosts over https.

use std::time::Duration;

use uuid::Uuid;

use crate::remote::podcast::FetchPolicy;
use crate::remote::portrait::{self, AddressPolicy, Portrait, Refusal};

pub const BASE_URL: &str = "https://coverartarchive.org";
pub const COVER_HOSTS: &[&str] = &["coverartarchive.org", "archive.org"];
const TIMEOUT: Duration = Duration::from_secs(30);

/// The archive client. The production client uses the public hosts; tests
/// point it at a loopback listener through [`Self::with_base`].
#[derive(Clone)]
pub struct CoverArtArchive {
    base_url: String,
    policy: FetchPolicy,
}

impl CoverArtArchive {
    pub fn production() -> Self {
        Self {
            base_url: BASE_URL.to_owned(),
            policy: FetchPolicy {
                addresses: AddressPolicy::Public,
                allow_http: false,
                timeout: TIMEOUT,
                allowed_hosts: Some(COVER_HOSTS),
            },
        }
    }

    /// A client aimed at a test listener over loopback.
    pub fn with_base(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            policy: FetchPolicy {
                addresses: AddressPolicy::AllowLoopback,
                allow_http: true,
                timeout: TIMEOUT,
                allowed_hosts: None,
            },
        }
    }

    /// The release group's front cover at about 500 pixels. `Ok(None)` when
    /// the archive has no cover for it.
    pub async fn release_group_front(
        &self,
        release_group_mbid: Uuid,
    ) -> Result<Option<Portrait>, Refusal> {
        let url = url::Url::parse(&format!(
            "{}/release-group/{release_group_mbid}/front-500",
            self.base_url
        ))
        .map_err(|_| Refusal::Destination)?;
        match portrait::fetch_followed(&url, self.policy).await {
            Ok(portrait) => Ok(Some(portrait)),
            Err(Refusal::Status(404)) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests;
