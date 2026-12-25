//! The MusicBrainz client this server enriches its libraries with (RFC-032
//! decision 3).
//!
//! **The core's client, built by this server.** The search, the lookups, the
//! pacing and the retries are `waveflow-core`'s `MusicBrainzClient`, so the
//! engine that decides (RFC-032 decision 1) calls the same code the desktop
//! does. What this module chooses is how it is built:
//!
//! - **This server's name.** The core's own agent names the desktop; the
//!   server says `WaveFlowServer/<version>` with its repository, the shape the
//!   radio directory already sends, so it never claims to be the desktop.
//! - **The server's outbound client** (`remote::outbound`): no proxy read from
//!   the environment, no redirect followed. MusicBrainz's API does not
//!   redirect; the Cover Art Archive does, and its covers are fetched another
//!   way (RFC-032 decision 7).
//! - **One pacer for the process.** [`MIN_INTERVAL`] between two requests,
//!   whoever sends them: every library, every pass and every review action
//!   share the one [`MusicBrainz`] built at boot, and the Cover Art Archive
//!   client will share its pacer, so twenty libraries are enriched at the
//!   pace of one.
//! - **One request's deadline, not the call's.** A call paces and may retry
//!   up to four times after the service's `Retry-After`; a deadline around it
//!   would count those waits. Each request is bounded by
//!   `WAVEFLOW_MUSICBRAINZ_REQUEST_TIMEOUT_SECS` on its own.
//!
//! **Off unless an operator sets `WAVEFLOW_MUSICBRAINZ`**: disabled, every
//! call returns [`MusicBrainzError::Off`] having sent nothing. Nothing about a
//! request is logged: its query is a library's titles.

use std::{sync::Arc, time::Duration};

use serde::Deserialize;
use waveflow_core::metadata::musicbrainz::{
    ArtistCredit, ArtistSummary, MusicBrainzClient, Pacer, Release, ReleaseGroup, ReleaseSummary,
};
use waveflow_core::metadata::LookupError;

use crate::config::MusicBrainzSettings;
use crate::remote::portrait::{AddressPolicy, Portrait};

mod cover;

pub use cover::{CoverUnanswered, COVER_ART_URL};

pub use waveflow_core::metadata::musicbrainz::MIN_INTERVAL;

/// The web service's address. A constant: [`MusicBrainz::with_base`] is the
/// test suite's seam, and nothing else names another.
pub const BASE_URL: &str = "https://musicbrainz.org/ws/2";

/// What MusicBrainz asks a client to send: the application, its version, and
/// a way to reach whoever runs it.
pub const USER_AGENT: &str = concat!(
    "WaveFlowServer/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/InstaZDLL/waveflow-server )"
);

/// The first wait after a throttled answer that names no `Retry-After`; it
/// doubles on each attempt. The core's own default.
const RETRY_FLOOR: Duration = Duration::from_secs(2);

/// Why MusicBrainz gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MusicBrainzError {
    /// `WAVEFLOW_MUSICBRAINZ` is off.
    #[error("the MusicBrainz enrichment is off")]
    Off,
    /// The service refused what was asked, and asking again will not change
    /// it: a query it calls malformed (`400`, `413`, `414`, `422`) or an
    /// answer past the size ceiling. It belongs to the album that was asked
    /// about, which is recorded as having no match.
    #[error("MusicBrainz refused the request")]
    Refused,
    /// The service could not answer: unreachable, throttled past every retry,
    /// another error status, or an answer that is not the JSON expected. The
    /// same for every album — a block, a change of format, an outage — so it
    /// never marks one unmatched; five in a row end a pass.
    #[error("MusicBrainz could not be reached")]
    Unreached,
}

impl From<LookupError> for MusicBrainzError {
    fn from(error: LookupError) -> Self {
        if is_refusal(&error) {
            Self::Refused
        } else {
            Self::Unreached
        }
    }
}

/// Whether a failure belongs to what was asked rather than to the service:
/// the desktop's rule, deliberately narrow. A `403`, a `401` or an answer that
/// no longer parses is the same for every album, and reading it as "this
/// album has no match" would mark a whole library unmatched for a month.
pub fn is_refusal(error: &LookupError) -> bool {
    match error {
        LookupError::TooLarge { .. } => true,
        LookupError::Status { status } => matches!(status, 400 | 413 | 414 | 422),
        LookupError::Decode(_) | LookupError::Refused { .. } | LookupError::Http(_) => false,
    }
}

/// The client, or nothing when the enrichment is off. Cheap to clone:
/// everything is behind one `Arc`, the pacer included.
#[derive(Clone, Default)]
pub struct MusicBrainz {
    engine: Option<Arc<Engine>>,
}

struct Engine {
    client: MusicBrainzClient,
    pacer: Arc<Pacer>,
    covers: cover::CoverArt,
    http: reqwest::Client,
    base_url: String,
    retry_floor: Duration,
}

impl MusicBrainz {
    /// The enrichment switched off.
    pub fn disabled() -> Self {
        Self { engine: None }
    }

    /// The client `settings` describe, for the public service.
    pub fn new(settings: &MusicBrainzSettings) -> anyhow::Result<Self> {
        Self::build(
            settings,
            BASE_URL,
            (COVER_ART_URL, AddressPolicy::Public),
            MIN_INTERVAL,
            RETRY_FLOOR,
        )
    }

    /// [`Self::new`], sent to `base_url` and paced at `interval`, retrying
    /// after `retry_floor` when a throttled answer names no wait: the test
    /// suite's own listener, which is the only reason this exists. The covers
    /// of the Cover Art Archive are asked of the same listener.
    pub fn with_base(
        settings: &MusicBrainzSettings,
        base_url: &str,
        interval: Duration,
        retry_floor: Duration,
    ) -> anyhow::Result<Self> {
        // The same listener for the covers, which is why loopback is let in.
        Self::build(
            settings,
            base_url,
            (base_url, AddressPolicy::AllowLoopback),
            interval,
            retry_floor,
        )
    }

    fn build(
        settings: &MusicBrainzSettings,
        base_url: &str,
        covers: (&str, AddressPolicy),
        interval: Duration,
        retry_floor: Duration,
    ) -> anyhow::Result<Self> {
        if !settings.enabled {
            return Ok(Self::disabled());
        }
        settings.validate()?;
        let http = crate::remote::outbound::builder(settings.request_timeout)
            .timeout(settings.request_timeout)
            .user_agent(USER_AGENT)
            .build()
            .map_err(|_| anyhow::anyhow!("the outbound client could not be built"))?;
        let pacer = Arc::new(Pacer::new(interval));
        Ok(Self {
            engine: Some(Arc::new(Engine {
                client: MusicBrainzClient::with_http(
                    http.clone(),
                    base_url,
                    pacer.clone(),
                    retry_floor,
                ),
                covers: cover::CoverArt::new(
                    covers.0,
                    covers.1,
                    settings.request_timeout,
                    pacer.clone(),
                )?,
                pacer,
                http,
                base_url: base_url.to_owned(),
                retry_floor,
            })),
        })
    }

    /// The front cover of a release, or of its release group when the
    /// pressing has none, from the Cover Art Archive (RFC-032 decision 7).
    /// `Ok(None)` when the archive has none this server can keep.
    pub async fn front_cover(
        &self,
        release: &str,
        group: Option<&str>,
    ) -> Result<Option<Portrait>, MusicBrainzError> {
        self.engine()?
            .covers
            .front(release, group)
            .await
            .map_err(|CoverUnanswered| MusicBrainzError::Unreached)
    }

    pub fn is_enabled(&self) -> bool {
        self.engine.is_some()
    }

    fn engine(&self) -> Result<&Arc<Engine>, MusicBrainzError> {
        self.engine.as_ref().ok_or(MusicBrainzError::Off)
    }

    /// The core's client, for the parts of its engine that take one
    /// (`enrichment::resolve`). Its errors are the core's; [`MusicBrainzError`]
    /// reads them.
    pub fn client(&self) -> Result<&MusicBrainzClient, MusicBrainzError> {
        Ok(&self.engine()?.client)
    }

    /// The pacer every request of this process waits on, for a client of the
    /// Cover Art Archive to share (RFC-032 decision 3).
    pub fn pacer(&self) -> Result<Arc<Pacer>, MusicBrainzError> {
        Ok(self.engine()?.pacer.clone())
    }

    /// One release with its tracklist, credits and release group. `Ok(None)`
    /// when the service does not know it, or `mbid` is not an identifier at
    /// all, in which case nothing is sent.
    pub async fn release(&self, mbid: &str) -> Result<Option<Release>, MusicBrainzError> {
        Ok(self.client()?.get_release(mbid).await?)
    }

    /// Releases named like `title` by `artist`, in the service's relevance
    /// order: a phrase search, then the same words as loose terms when the
    /// phrase finds nothing.
    pub async fn search_releases(
        &self,
        title: &str,
        artist: Option<&str>,
        limit: u32,
    ) -> Result<Vec<ReleaseSummary>, MusicBrainzError> {
        Ok(self.client()?.search_releases(title, artist, limit).await?)
    }

    /// Recordings named like `title` by `artist`, with the releases they
    /// appear on, in the service's relevance order. A phrase query first,
    /// then loose terms when the phrase finds nothing.
    pub async fn search_recordings(
        &self,
        title: &str,
        artist: Option<&str>,
        limit: u32,
    ) -> Result<Vec<RecordingSummary>, MusicBrainzError> {
        let phrase = recording_query(title, artist, true);
        let found = self.search_recordings_raw(&phrase, limit).await?;
        if !found.is_empty() {
            return Ok(found);
        }
        let loose = recording_query(title, artist, false);
        if loose == phrase {
            return Ok(found);
        }
        self.search_recordings_raw(&loose, limit).await
    }

    async fn search_recordings_raw(
        &self,
        query: &str,
        limit: u32,
    ) -> Result<Vec<RecordingSummary>, MusicBrainzError> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 25).to_string();
        let page: Option<RecordingSearch> = self
            .get_json(
                "recording",
                &[("query", query), ("limit", &limit), ("fmt", "json")],
                MAX_RESPONSE_BYTES,
            )
            .await?;
        Ok(page.unwrap_or_default().recordings)
    }

    /// A MusicBrainz search answer this module reads directly, using the
    /// server's pacer and retry rules.
    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        limit: usize,
    ) -> Result<Option<T>, MusicBrainzError> {
        let engine = self.engine()?.clone();
        let url = format!("{}/{}", engine.base_url, path);
        let mut backoff = engine.retry_floor;
        for attempt in 1..=4 {
            engine.pacer.wait().await;
            let response = engine
                .http
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .query(query)
                .send()
                .await
                .map_err(|_| MusicBrainzError::Unreached)?;
            let status = response.status();
            if status == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if matches!(status.as_u16(), 429 | 502 | 503 | 504) {
                if attempt == 4 {
                    return Err(MusicBrainzError::Unreached);
                }
                let wait = retry_after(&response).unwrap_or(backoff);
                engine.pacer.back_off(wait);
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
            if !status.is_success() {
                return Err(if matches!(status.as_u16(), 400 | 413 | 414 | 422) {
                    MusicBrainzError::Refused
                } else {
                    MusicBrainzError::Unreached
                });
            }
            if response
                .content_length()
                .is_some_and(|length| length > limit as u64)
            {
                return Err(MusicBrainzError::Refused);
            }
            let body = response
                .bytes()
                .await
                .map_err(|_| MusicBrainzError::Unreached)?;
            if body.len() > limit {
                return Err(MusicBrainzError::Refused);
            }
            return serde_json::from_slice(&body)
                .map(Some)
                .map_err(|_| MusicBrainzError::Unreached);
        }
        Err(MusicBrainzError::Unreached)
    }

    /// Artists named like `name`, in the service's relevance order.
    pub async fn search_artists(
        &self,
        name: &str,
        limit: u32,
    ) -> Result<Vec<ArtistSummary>, MusicBrainzError> {
        Ok(self.client()?.search_artists(name, limit).await?)
    }

    /// One artist with its genres. `Ok(None)` as [`Self::release`].
    pub async fn artist(&self, mbid: &str) -> Result<Option<ArtistSummary>, MusicBrainzError> {
        Ok(self.client()?.get_artist(mbid).await?)
    }
}

const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let seconds: u64 = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds).min(Duration::from_secs(60)))
}

/// A Lucene query for a recording: the title, and the artist when known.
fn recording_query(title: &str, artist: Option<&str>, phrase: bool) -> String {
    let title = title.trim();
    if title.is_empty() {
        return String::new();
    }
    let field = |name: &str, value: &str| {
        if phrase {
            format!("{name}:\"{}\"", escape_phrase(value))
        } else {
            format!("{name}:({})", escape_terms(value))
        }
    };
    let mut query = field("recording", title);
    if let Some(artist) = artist.map(str::trim).filter(|a| !a.is_empty()) {
        query.push_str(" AND ");
        query.push_str(&field("artist", artist));
    }
    query
}

fn escape_phrase(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn escape_terms(value: &str) -> String {
    let value = value
        .split(' ')
        .map(|word| match word {
            "AND" | "OR" | "NOT" => word.to_lowercase(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    const SPECIAL: &[char] = &[
        '+', '-', '&', '|', '!', '(', ')', '{', '}', '[', ']', '^', '"', '~', '*', '?', ':', '\\',
        '/',
    ];
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if SPECIAL.contains(&ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[derive(Debug, Default, Deserialize)]
struct RecordingSearch {
    #[serde(default)]
    recordings: Vec<RecordingSummary>,
}

/// A recording as MusicBrainz search lists it, with the releases it is on.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RecordingSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub score: Option<i64>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub first_release_date: Option<String>,
    #[serde(default)]
    pub artist_credit: Vec<ArtistCredit>,
    #[serde(default)]
    pub releases: Vec<RecordingRelease>,
}

/// One release a recording appears on, as the search lists it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RecordingRelease {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub track_count: Option<i64>,
    #[serde(default)]
    pub artist_credit: Vec<ArtistCredit>,
    #[serde(default)]
    pub release_group: Option<ReleaseGroup>,
}

#[cfg(test)]
mod tests;
