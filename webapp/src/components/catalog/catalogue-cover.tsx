// The front cover of a MusicBrainz record in the request screens: fetched by
// the browser from the server, which reads the Cover Art Archive, and turned
// into an object URL. Gone before it is seen, it is never asked for.

import { useCallback, useEffect, useState } from "react";

import {
  cachedCatalogueCoverUrl,
  catalogueCoverUrl,
} from "../../api/catalog-search";

const AHEAD = "300px";
const observable = typeof IntersectionObserver !== "undefined";

export function CatalogueCover({
  releaseGroupMbid,
  title,
  className = "",
}: {
  releaseGroupMbid: string | null;
  title: string;
  className?: string;
}) {
  const held = cachedCatalogueCoverUrl(releaseGroupMbid);
  const [src, setSrc] = useState<string | null>(held);
  const [wanted, setWanted] = useState(!observable || held !== null);
  const [asked, setAsked] = useState(releaseGroupMbid);

  if (asked !== releaseGroupMbid) {
    setAsked(releaseGroupMbid);
    setSrc(held);
    setWanted(!observable || held !== null);
  }

  const observe = useCallback(
    (node: HTMLElement | null) => {
      if (!node || !observable || wanted) return;
      const observer = new IntersectionObserver(
        (entries) => {
          if (entries.some((entry) => entry.isIntersecting)) {
            setWanted(true);
            observer.disconnect();
          }
        },
        { rootMargin: AHEAD },
      );
      observer.observe(node);
      return () => observer.disconnect();
    },
    [wanted],
  );

  useEffect(() => {
    if (!wanted || !releaseGroupMbid) return;
    let cancelled = false;
    void catalogueCoverUrl(releaseGroupMbid).then((url) => {
      if (!cancelled) setSrc(url);
    });
    return () => {
      cancelled = true;
    };
  }, [releaseGroupMbid, wanted]);

  const classes = `cover ${className}`.trim();
  if (src) return <img ref={observe} className={classes} src={src} alt="" />;
  return (
    <span
      ref={observe}
      className={`${classes} cover-fallback`}
      aria-hidden="true"
    >
      <span>{(title[0] ?? "?").toUpperCase()}</span>
    </span>
  );
}
