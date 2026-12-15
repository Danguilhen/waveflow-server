//! Cover art for the catalogue request screens, read from the Cover Art
//! Archive through the server and cached in memory for a bounded time.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use axum::body::Bytes;

use super::*;
use crate::remote::coverart::CoverArtArchive;
use crate::remote::portrait::Refusal;

const COVER_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const COVER_MISS_TTL_MS: i64 = 30 * 60 * 1000;
const COVER_CACHE_ENTRIES: usize = 128;
const COVER_CACHE_BYTES: usize = 32 * 1024 * 1024;
const COVER_BACKOFF: Duration = Duration::from_secs(5);

/// One cover as the catalogue route serves it.
#[derive(Debug, Clone)]
pub struct CatalogueCover {
    pub content_type: &'static str,
    pub bytes: Bytes,
}

struct CachedCover {
    at: i64,
    cover: Option<CatalogueCover>,
    bytes: usize,
}

/// Bounded positive and negative cache for remote catalogue covers.
#[derive(Default)]
pub(in crate::services) struct CatalogueCovers {
    entries: Mutex<HashMap<Uuid, CachedCover>>,
}

impl CatalogueCovers {
    fn lookup(&self, group: Uuid) -> Option<Option<CatalogueCover>> {
        let now = now_ms();
        let mut entries = self.entries.lock().unwrap_or_else(|held| held.into_inner());
        let entry = entries.get(&group)?;
        let ttl = if entry.cover.is_some() {
            COVER_TTL_MS
        } else {
            COVER_MISS_TTL_MS
        };
        if now.saturating_sub(entry.at) > ttl {
            entries.remove(&group);
            return None;
        }
        Some(entry.cover.clone())
    }

    fn insert(&self, group: Uuid, cover: Option<CatalogueCover>) {
        let now = now_ms();
        let bytes = cover.as_ref().map_or(0, |cover| cover.bytes.len());
        let mut entries = self.entries.lock().unwrap_or_else(|held| held.into_inner());
        entries.insert(
            group,
            CachedCover {
                at: now,
                cover,
                bytes,
            },
        );
        while entries.len() > COVER_CACHE_ENTRIES
            || entries.values().map(|entry| entry.bytes).sum::<usize>() > COVER_CACHE_BYTES
        {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(id, _)| *id)
            else {
                break;
            };
            entries.remove(&oldest);
        }
    }
}

impl DomainServices {
    /// Places the Cover Art Archive client at boot, or a test double.
    pub fn use_coverart(&self, coverart: CoverArtArchive) {
        *self
            .coverart
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = coverart;
    }

    /// One release group's front cover, fetched from the Cover Art Archive
    /// under the same reader rule as catalogue search.
    pub async fn catalogue_cover(
        &self,
        user_id: Uuid,
        release_group_mbid: Uuid,
    ) -> Result<CatalogueCover, JobError> {
        self.require_catalogue_reader(user_id).await?;
        if let Some(cover) = self.catalogue_covers.lookup(release_group_mbid) {
            return cover.ok_or_else(|| ServiceError::NotFound.into());
        }
        let pacer = self
            .musicbrainz()
            .pacer()
            .map_err(|_| JobError::CatalogueUnavailable)?;
        let coverart = self
            .coverart
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        pacer.wait().await;
        match coverart.release_group_front(release_group_mbid).await {
            Ok(Some(portrait)) => {
                let content_type = crate::media::artwork_mime(portrait.format)
                    .ok_or(JobError::CatalogueUnavailable)?;
                let cover = CatalogueCover {
                    content_type,
                    bytes: Bytes::from(portrait.bytes),
                };
                self.catalogue_covers
                    .insert(release_group_mbid, Some(cover.clone()));
                Ok(cover)
            }
            Ok(None) => {
                self.catalogue_covers.insert(release_group_mbid, None);
                Err(ServiceError::NotFound.into())
            }
            Err(Refusal::Status(429 | 503)) => {
                pacer.back_off(COVER_BACKOFF);
                Err(JobError::CatalogueUnavailable)
            }
            Err(refusal) if refusal.is_answer() => {
                self.catalogue_covers.insert(release_group_mbid, None);
                Err(ServiceError::NotFound.into())
            }
            Err(_) => Err(JobError::CatalogueUnavailable),
        }
    }
}
