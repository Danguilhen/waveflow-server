//! The catalogue search: what a member looks a record up in before asking for
//! it, and what an owner or a manager picks an edition from before approving
//! (RFC-033 decision 1 and the order of the work's step 4).
//!
//! **The search is the server's.** It goes through RFC-032's client, with its
//! one pacer and its User-Agent, so the answer is the same whichever worker
//! will fetch the record, and no worker is on the path of a client's request.
//!
//! **Asked only for somebody who could act on the answer**: a member of a
//! library that lets releases be asked for, or an owner or a manager of one,
//! who may have a pending job to choose an edition for. Anybody else is
//! answered as if the route did not exist, and nothing is sent.
//!
//! **One search at a time for an account, and each to its end.** The pacer is
//! the whole process's: every search takes a turn that an approval then waits
//! behind, and a turn handed out is never taken back. So a question is put
//! in a task of its own, which runs on when the request that asked gives up,
//! and holds the account's turn until MusicBrainz has answered: a request
//! dropped while it waited leaves no turn unused, and one account is one
//! voice in that queue however many requests it opens or abandons. The
//! caller waits [`CATALOGUE_SEARCH_BUDGET`] at most.
//!
//! What comes back is MusicBrainz's text, edited by hand by anybody: every
//! field is made one line and cut to a length before it leaves, and an entry
//! whose identifiers do not parse is left out rather than passed on.

use std::collections::HashMap;

use super::edition::{clipped, edition_of, parse_mbid};
use super::*;
use crate::remote::musicbrainz::{MusicBrainzError, RecordingRelease, RecordingSummary};
use waveflow_core::metadata::musicbrainz::{credit_text, ReleaseGroup};

/// The longest a search or a lookup waits: its turn behind the account's
/// other search and the pacer, and MusicBrainz's answer. Past it the route
/// answers `musicbrainz_unavailable`; its timeout is the ordinary one and
/// this budget, so that answer is given whatever the ordinary one is set to.
pub const CATALOGUE_SEARCH_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

/// How many releases a search answers at most: MusicBrainz's own ceiling for
/// the core's client.
pub const CATALOGUE_SEARCH_MAX: u32 = 25;

/// The longest title or artist a search takes, in characters.
const QUERY_MAX_CHARS: usize = 200;

/// The longest short field MusicBrainz answers that is passed on: a date, a
/// country, a status, a type.
const LABEL_MAX_CHARS: usize = 32;

/// How many secondary types of a release group are passed on.
const SECONDARY_TYPES_MAX: usize = 8;

/// The most tracks a search's count is believed for: past it the count is
/// left out, as a negative one is.
const TRACK_COUNT_MAX: i64 = 10_000;

/// What a member or an approver searches the catalogue for.
#[derive(Debug, Clone)]
pub struct CatalogueQuery {
    /// The record's title.
    pub title: String,
    /// Its artist, to narrow the search.
    pub artist: Option<String>,
    /// Keep only the editions of this release group.
    pub release_group_mbid: Option<Uuid>,
    /// How many releases at most, up to [`CATALOGUE_SEARCH_MAX`].
    pub limit: Option<u32>,
}

/// The release group an edition belongs to: what a request names.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct CatalogueReleaseGroup {
    pub release_group_mbid: Uuid,
    pub title: Option<String>,
    /// `Album`, `Single`, `EP`, as MusicBrainz says it.
    pub primary_type: Option<String>,
    pub secondary_types: Vec<String>,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub first_release_date: Option<String>,
}

/// One edition of a record, as MusicBrainz lists it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct CatalogueRelease {
    /// The MusicBrainz release: what an approval names.
    pub release_mbid: Uuid,
    pub title: String,
    /// The credit as printed.
    pub artist: String,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub date: Option<String>,
    /// The country of this edition, as MusicBrainz codes it.
    pub country: Option<String>,
    /// `Official`, `Promotion`, `Bootleg`, as MusicBrainz says it.
    pub status: Option<String>,
    pub track_count: Option<i64>,
    pub release_group: CatalogueReleaseGroup,
}

/// What a search found, in MusicBrainz's order of relevance.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CatalogueReleases {
    pub releases: Vec<CatalogueRelease>,
}

/// One edition with its tracklist, as an approval would freeze it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CatalogueEdition {
    #[serde(flatten)]
    pub release: CatalogueRelease,
    pub tracks: Vec<ReleaseTrack>,
}

/// What an account puts a question to MusicBrainz for. One question of each
/// kind at a time: an account has a place or two in the queue everybody
/// shares, however many it asks, and a match it accepts, which may wait for
/// minutes, does not hold up its searches, which give up in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::services) enum CatalogueQuestion {
    /// A search, or one edition read.
    Read,
    /// The release of a match being accepted (RFC-032).
    Accept,
}

impl CatalogueQuestion {
    /// The longest the caller waits for the answer, its turn included.
    fn budget(self) -> std::time::Duration {
        match self {
            Self::Read => CATALOGUE_SEARCH_BUDGET,
            Self::Accept => super::APPROVAL_LOOKUP_BUDGET,
        }
    }
}

/// The questions under way, one lock per account and kind that has asked.
#[derive(Default)]
pub(in crate::services) struct CatalogueSearches {
    turns: dashmap::DashMap<(Uuid, CatalogueQuestion), Arc<tokio::sync::Mutex<()>>>,
}

impl CatalogueSearches {
    fn of(&self, user_id: Uuid, kind: CatalogueQuestion) -> Arc<tokio::sync::Mutex<()>> {
        self.turns.entry((user_id, kind)).or_default().clone()
    }
}

impl DomainServices {
    /// Searches MusicBrainz for the editions of a record.
    pub async fn search_catalogue(
        &self,
        user_id: Uuid,
        query: CatalogueQuery,
    ) -> Result<CatalogueReleases, JobError> {
        // Before what the query says is checked: an account the search is
        // not for is told the route is not there, not what was wrong with
        // its title or its limit.
        self.require_catalogue_reader(user_id).await?;
        let title = search_text(&query.title)?.ok_or(ServiceError::Invalid)?;
        let artist = query.artist.as_deref().map(search_text).transpose()?;
        let artist = artist.flatten();
        let limit = match query.limit {
            None => CATALOGUE_SEARCH_MAX,
            Some(limit) if (1..=CATALOGUE_SEARCH_MAX).contains(&limit) => limit,
            Some(_) => return Err(ServiceError::Invalid.into()),
        };
        // MusicBrainz cannot be asked for one group's releases through this
        // client, so the group is kept from what it answers: asked for all it
        // will give, or a record's editions would be cut to the first
        // `limit` releases of that title before the others are set aside.
        let asked = match query.release_group_mbid {
            Some(_) => CATALOGUE_SEARCH_MAX,
            None => limit,
        };
        let resolve_album = query.release_group_mbid.is_none();
        let title_for_search = title.clone();
        let artist_for_search = artist.clone();
        let answer = self
            .ask_catalogue(
                user_id,
                CatalogueQuestion::Read,
                move |musicbrainz| async move {
                    let found = musicbrainz
                        .search_releases(&title_for_search, artist_for_search.as_deref(), asked)
                        .await?;
                    let has_album = found.iter().any(|release| {
                        release
                            .release_group
                            .as_ref()
                            .and_then(|group| group.primary_type.as_deref())
                            .is_some_and(|kind| kind.eq_ignore_ascii_case("Album"))
                    });
                    let recordings = if resolve_album && !has_album {
                        Some(
                            musicbrainz
                                .search_recordings(
                                    &title_for_search,
                                    artist_for_search.as_deref(),
                                    CATALOGUE_SEARCH_MAX,
                                )
                                .await?,
                        )
                    } else {
                        None
                    };
                    Ok((found, recordings))
                },
            )
            .await?;
        let (found, recordings) = match answer {
            Ok(found) => found,
            // A query MusicBrainz will not take finds nothing.
            Err(MusicBrainzError::Refused) => (Vec::new(), None),
            Err(MusicBrainzError::Off | MusicBrainzError::Unreached) => {
                return Err(JobError::CatalogueUnavailable);
            }
        };
        let listed = found
            .iter()
            .filter_map(|release| {
                catalogue_release(
                    &release.id,
                    &release.title,
                    &credit_text(&release.artist_credit),
                    (&release.date, &release.country, &release.status),
                    release.track_count,
                    release.release_group.as_ref(),
                )
            })
            .filter(|release| {
                query
                    .release_group_mbid
                    .is_none_or(|group| release.release_group.release_group_mbid == group)
            });
        let releases = match recordings {
            Some(recordings) => {
                let albums = album_releases_for_track(
                    &title,
                    artist.as_deref(),
                    &recordings,
                    limit as usize,
                );
                if albums.is_empty() {
                    listed.take(limit as usize).collect()
                } else {
                    albums
                }
            }
            None => listed.take(limit as usize).collect(),
        };
        Ok(CatalogueReleases { releases })
    }

    /// One edition with its tracklist, read from MusicBrainz.
    pub async fn catalogue_edition(
        &self,
        user_id: Uuid,
        release_mbid: Uuid,
    ) -> Result<CatalogueEdition, JobError> {
        self.require_catalogue_reader(user_id).await?;
        let mbid = release_mbid.to_string();
        let answer = self
            .ask_catalogue(
                user_id,
                CatalogueQuestion::Read,
                move |musicbrainz| async move { musicbrainz.release(&mbid).await },
            )
            .await?;
        let release = match answer {
            Ok(Some(release)) => release,
            Ok(None) | Err(MusicBrainzError::Refused) => {
                return Err(ServiceError::NotFound.into());
            }
            Err(MusicBrainzError::Off | MusicBrainzError::Unreached) => {
                return Err(JobError::CatalogueUnavailable);
            }
        };
        // A release filed under no group is one nobody can ask for.
        let group = release
            .release_group
            .as_ref()
            .ok_or(ServiceError::Invalid)?;
        // Read as an approval reads it, against its own group: what is shown
        // is what an approval would freeze, and an edition an approval would
        // refuse, for a tracklist out of bounds or a name left empty, is
        // refused here the same way.
        let edition = edition_of(&release, release_mbid, parse_mbid(&group.id)?)?;
        let listed = catalogue_release(
            &release.id,
            &edition.title,
            &edition.artist,
            (&release.date, &release.country, &release.status),
            Some(edition.tracks.len() as i64),
            Some(group),
        )
        .ok_or(ServiceError::Invalid)?;
        Ok(CatalogueEdition {
            release: listed,
            tracks: edition.tracks,
        })
    }

    /// Puts one question to MusicBrainz for `user_id`, after the account's
    /// question before it, and answers what MusicBrainz said, or
    /// [`JobError::CatalogueUnavailable`] past the kind's budget.
    ///
    /// The account's turn is waited for here, where giving up costs nothing.
    /// The question itself then runs in a task of its own, holding that turn
    /// to its end: the pacer hands a turn out when it is asked and never
    /// takes one back, so a question dropped with its request would leave a
    /// turn unused, and an account opening and closing requests would push
    /// every other caller as far away as it liked.
    pub(in crate::services) async fn ask_catalogue<T, Asked>(
        &self,
        user_id: Uuid,
        kind: CatalogueQuestion,
        question: impl FnOnce(crate::remote::musicbrainz::MusicBrainz) -> Asked + Send + 'static,
    ) -> Result<Result<T, MusicBrainzError>, JobError>
    where
        T: Send + 'static,
        Asked: std::future::Future<Output = Result<T, MusicBrainzError>> + Send + 'static,
    {
        let musicbrainz = self.musicbrainz();
        let searches = self.catalogue_searches.of(user_id, kind);
        let asked = async move {
            let turn = searches.lock_owned().await;
            tokio::spawn(async move {
                let _turn = turn;
                question(musicbrainz).await
            })
            .await
        };
        match tokio::time::timeout(kind.budget(), asked).await {
            Ok(Ok(answer)) => Ok(answer),
            // Past the budget, or a task that did not end as one should.
            Ok(Err(_)) | Err(_) => Err(JobError::CatalogueUnavailable),
        }
    }

    /// Refuses, as a route that is not there, an account that could neither
    /// ask for a release nor decide a job in any library.
    pub(super) async fn require_catalogue_reader(&self, user_id: Uuid) -> Result<(), ServiceError> {
        let may: i64 = sqlx::query_scalar(
            "SELECT EXISTS( \
               SELECT 1 FROM library_member m JOIN account a ON a.id = m.user_id \
               WHERE m.user_id = ?1 AND a.disabled = 0 \
                 AND (m.role IN ('owner', 'manager') \
                      OR EXISTS (SELECT 1 FROM library_job_policy p \
                                 WHERE p.library_id = m.library_id AND p.kind = ?2 \
                                   AND p.policy <> 'off')))",
        )
        .bind(user_id.to_string())
        .bind(KIND_ACQUIRE_RELEASE)
        .fetch_one(self.db.pool())
        .await?;
        if may == 0 {
            return Err(ServiceError::NotFound);
        }
        Ok(())
    }
}

/// A title or an artist to search for: one line, trimmed, and not past
/// [`QUERY_MAX_CHARS`]. `None` when nothing is left.
fn search_text(value: &str) -> Result<Option<String>, ServiceError> {
    let text = clipped(value, usize::MAX);
    if text.chars().count() > QUERY_MAX_CHARS {
        return Err(ServiceError::Invalid);
    }
    Ok((!text.is_empty()).then_some(text))
}

/// A short field MusicBrainz answered, or `None` when it is empty.
fn label(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(|value| clipped(value, LABEL_MAX_CHARS))
        .filter(|value| !value.is_empty())
}

/// One release as the search passes it on, or `None` for an entry whose
/// identifiers do not parse, which has no title, or which is filed under no
/// release group: none of them can be asked for.
/// The original album a requested song belongs to, from recordings that carry
/// it. Singles, compilations, live and remix records are left out; the
/// earliest studio album (a soundtrack when that is the original home) comes
/// first, with other albums after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct AlbumRank {
    secondary: u8,
    status: u8,
    year: i32,
    score: i64,
}

fn album_releases_for_track(
    title: &str,
    artist: Option<&str>,
    recordings: &[RecordingSummary],
    limit: usize,
) -> Vec<CatalogueRelease> {
    let wanted_title = normalize_name(title);
    let mut by_group: HashMap<Uuid, (AlbumRank, CatalogueRelease)> = HashMap::new();
    for recording in recordings {
        if normalize_name(&recording.title) != wanted_title {
            continue;
        }
        let recording_artist = credit_text(&recording.artist_credit);
        if !artist_matches(&recording_artist, artist) {
            continue;
        }
        let recording_year = first_year(recording.first_release_date.as_deref());
        let score = recording.score.unwrap_or(0);
        for release in &recording.releases {
            let Some(candidate) = album_candidate(release, &recording_artist, recording_year)
            else {
                continue;
            };
            if !artist_matches(&candidate.release.artist, artist) {
                continue;
            }
            let group_id = candidate.release.release_group.release_group_mbid;
            let rank = AlbumRank {
                secondary: candidate.secondary_rank,
                status: candidate.status_rank,
                year: candidate.year,
                score: -score,
            };
            let replace = by_group.get(&group_id).is_none_or(|(seen, _)| rank < *seen);
            if replace {
                by_group.insert(group_id, (rank, candidate.release));
            }
        }
    }
    let mut candidates: Vec<_> = by_group.into_values().collect();
    candidates.sort_by_key(|(rank, _)| *rank);
    candidates
        .into_iter()
        .take(limit)
        .map(|(_, release)| release)
        .collect()
}

struct AlbumCandidate {
    release: CatalogueRelease,
    secondary_rank: u8,
    status_rank: u8,
    year: i32,
}

fn album_candidate(
    release: &RecordingRelease,
    recording_artist: &str,
    recording_year: Option<i32>,
) -> Option<AlbumCandidate> {
    let mut group = release.release_group.as_ref()?.clone();
    if group.first_release_date.is_none() {
        group.first_release_date = release.date.clone();
    }
    if !group
        .primary_type
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("Album"))
    {
        return None;
    }
    let secondary_rank = secondary_rank(&group.secondary_types)?;
    let status_rank = release_status_rank(release.status.as_deref())?;
    let artist = if release.artist_credit.is_empty() {
        recording_artist.to_owned()
    } else {
        credit_text(&release.artist_credit)
    };
    if artist.trim().is_empty() {
        return None;
    }
    let title = if release.title.trim().is_empty() {
        group.title.as_deref()?
    } else {
        &release.title
    };
    let year = first_year(
        group
            .first_release_date
            .as_deref()
            .or(release.date.as_deref()),
    )
    .unwrap_or(9999);
    // A soundtrack is an album's home only when it came with the song, not
    // a compilation of old songs made decades later.
    if secondary_rank == 1
        && recording_year.is_some_and(|original| year > original.saturating_add(1))
    {
        return None;
    }
    let release_listed = catalogue_release(
        &release.id,
        title,
        &artist,
        (&release.date, &release.country, &release.status),
        release.track_count,
        Some(&group),
    )?;
    Some(AlbumCandidate {
        release: release_listed,
        secondary_rank,
        status_rank,
        year,
    })
}

/// Studio albums first, soundtracks next, and nothing made of other people's
/// records (compilations, live, remixes).
fn secondary_rank(kinds: &[String]) -> Option<u8> {
    let mut rank = 0;
    for kind in kinds {
        let kind = kind.trim();
        if kind.is_empty() {
            continue;
        }
        if kind.eq_ignore_ascii_case("Soundtrack") {
            rank = 1;
        } else {
            return None;
        }
    }
    Some(rank)
}

fn release_status_rank(status: Option<&str>) -> Option<u8> {
    match status.map(str::trim) {
        Some(status) if status.eq_ignore_ascii_case("Official") => Some(0),
        Some(status) if status.eq_ignore_ascii_case("Promotion") => Some(1),
        None => Some(2),
        Some(_) => None,
    }
}

fn first_year(date: Option<&str>) -> Option<i32> {
    date.and_then(|date| date.get(..4))
        .and_then(|year| year.parse().ok())
}

fn normalize_name(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn artist_matches(credited: &str, wanted: Option<&str>) -> bool {
    let Some(wanted) = wanted.map(normalize_name).filter(|name| !name.is_empty()) else {
        return true;
    };
    let credited = normalize_name(credited);
    if credited.is_empty() {
        return false;
    }
    let credited = format!(" {credited} ");
    let wanted = format!(" {wanted} ");
    credited.contains(&wanted) || wanted.contains(&credited)
}

fn catalogue_release(
    id: &str,
    title: &str,
    artist: &str,
    (date, country, status): (&Option<String>, &Option<String>, &Option<String>),
    track_count: Option<i64>,
    group: Option<&ReleaseGroup>,
) -> Option<CatalogueRelease> {
    let group = group?;
    let title = clipped(title, TEXT_MAX_CHARS);
    if title.is_empty() {
        return None;
    }
    Some(CatalogueRelease {
        release_mbid: id.parse().ok()?,
        title,
        artist: clipped(artist, TEXT_MAX_CHARS),
        date: label(date),
        country: label(country),
        status: label(status),
        track_count: track_count.filter(|count| (0..=TRACK_COUNT_MAX).contains(count)),
        release_group: CatalogueReleaseGroup {
            release_group_mbid: group.id.parse().ok()?,
            title: group
                .title
                .as_deref()
                .map(|title| clipped(title, TEXT_MAX_CHARS))
                .filter(|title| !title.is_empty()),
            primary_type: label(&group.primary_type),
            secondary_types: group
                .secondary_types
                .iter()
                .map(|kind| clipped(kind, LABEL_MAX_CHARS))
                .filter(|kind| !kind.is_empty())
                .take(SECONDARY_TYPES_MAX)
                .collect(),
            first_release_date: label(&group.first_release_date),
        },
    })
}
