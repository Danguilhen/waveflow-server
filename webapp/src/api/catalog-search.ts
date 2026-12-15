import { serverUrl } from "./base";
import {
  ApiError,
  call,
  forgetOnSessionChange,
  renewFor,
  session,
  sessionGeneration,
} from "./client";
import type { ReleaseTrack } from "./jobs";

// The catalogue search (RFC-033): MusicBrainz, asked by the server. One
// search runs at a time for an account and a second waits for the first, so
// a screen asks when the person has finished typing, never on every key.

/** The release group an edition belongs to: what a request names. */
export type CatalogueReleaseGroup = {
  release_group_mbid: string;
  title: string | null;
  /** `Album`, `Single`, `EP`, as MusicBrainz says it. */
  primary_type: string | null;
  secondary_types: string[];
  /** `YYYY`, `YYYY-MM` or `YYYY-MM-DD`. */
  first_release_date: string | null;
};

/** One edition of a record, as MusicBrainz lists it. */
export type CatalogueRelease = {
  /** The MusicBrainz release: what an approval names. */
  release_mbid: string;
  title: string;
  artist: string;
  /** `YYYY`, `YYYY-MM` or `YYYY-MM-DD`. */
  date: string | null;
  country: string | null;
  /** `Official`, `Promotion`, `Bootleg`, as MusicBrainz says it. */
  status: string | null;
  track_count: number | null;
  release_group: CatalogueReleaseGroup;
};

/** One edition with the tracklist an approval would freeze. */
export type CatalogueEdition = CatalogueRelease & { tracks: ReleaseTrack[] };

export type CatalogueSearch = {
  /** The record's title. */
  title: string;
  artist?: string;
  /** Keep only the editions of this release group. */
  releaseGroup?: string;
};

const RELEASES = "/api/v2/catalog-search/releases";

/** At most 25 releases, in MusicBrainz's order of relevance. */
export const searchCatalogueReleases = (
  search: CatalogueSearch,
  signal?: AbortSignal,
) =>
  call<{ releases: CatalogueRelease[] }>(
    `${RELEASES}?${new URLSearchParams({
      q: search.title,
      ...(search.artist ? { artist: search.artist } : {}),
      ...(search.releaseGroup ? { release_group: search.releaseGroup } : {}),
    })}`,
    { signal },
  ).then((found) => found.releases);

export const getCatalogueRelease = (
  releaseMbid: string,
  signal?: AbortSignal,
) =>
  call<CatalogueEdition>(`${RELEASES}/${encodeURIComponent(releaseMbid)}`, {
    signal,
  });

const MBID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i;

/**
 * The release a person pasted: a bare identifier, or the address of a
 * release's page on MusicBrainz. `null` for anything else, an address of
 * another kind of page included, since a release group's or a recording's
 * identifier would be sent as an edition and refused.
 */
export function pastedRelease(text: string): string | null {
  const pasted = text.trim();
  const bare = new RegExp(`^${MBID.source}$`, "i");
  if (bare.test(pasted)) return pasted.toLowerCase();
  const page = new RegExp(
    `^https?://(?:[a-z0-9-]+\\.)?musicbrainz\\.org/release/(${MBID.source})(?:[/?#].*)?$`,
    "i",
  ).exec(pasted);
  return page?.[1]?.toLowerCase() ?? null;
}

const coverUrls = new Map<string, Promise<string | null>>();
const settledCoverUrls = new Map<string, string | null>();

function clearCoverUrls(): void {
  for (const pending of coverUrls.values()) {
    void pending.then((url) => url && URL.revokeObjectURL(url));
  }
  coverUrls.clear();
  settledCoverUrls.clear();
}

forgetOnSessionChange(clearCoverUrls);

/** A catalogue cover already held in memory, readable without awaiting. */
export function cachedCatalogueCoverUrl(
  releaseGroupMbid: string | null,
): string | null {
  return releaseGroupMbid
    ? (settledCoverUrls.get(releaseGroupMbid) ?? null)
    : null;
}

async function loadCatalogueCoverUrl(
  releaseGroupMbid: string,
  retry = true,
): Promise<string | null> {
  const headers = new Headers();
  if (session) headers.set("authorization", `Bearer ${session.access_token}`);
  const generation = sessionGeneration;
  const response = await fetch(
    serverUrl(
      `/api/v2/catalog-search/release-groups/${encodeURIComponent(releaseGroupMbid)}/cover`,
    ),
    { headers },
  );
  if (response.status === 401 && retry && (await renewFor(generation))) {
    return loadCatalogueCoverUrl(releaseGroupMbid, false);
  }
  if (response.status === 404) return null;
  if (!response.ok) {
    throw new ApiError(
      response.status,
      `GET /api/v2/catalog-search/release-groups/${releaseGroupMbid}/cover`,
    );
  }
  return URL.createObjectURL(await response.blob());
}

/** The cover of a MusicBrainz release group, fetched through the server. */
export function catalogueCoverUrl(
  releaseGroupMbid: string | null,
): Promise<string | null> {
  if (!releaseGroupMbid) return Promise.resolve(null);
  const cached = coverUrls.get(releaseGroupMbid);
  if (cached) return cached;
  const pending: Promise<string | null> = loadCatalogueCoverUrl(
    releaseGroupMbid,
  ).then(
    (url) => {
      if (coverUrls.get(releaseGroupMbid) === pending) {
        settledCoverUrls.set(releaseGroupMbid, url);
      }
      return url;
    },
    () => {
      if (coverUrls.get(releaseGroupMbid) === pending) {
        coverUrls.delete(releaseGroupMbid);
      }
      return null;
    },
  );
  coverUrls.set(releaseGroupMbid, pending);
  return pending;
}
