// A record under a search: what MusicBrainz lists about one edition of it,
// its tracklist included, before the member decides to ask for it.

import { useQuery } from "@tanstack/react-query";
import { useEffect, useId, useRef } from "react";

import { formatDuration } from "../../api";
import { catalogueReleaseQuery } from "../../api/queries";
import type { CatalogueRecord } from "../../lib/catalogue-records";
import { useI18n } from "../../state/i18n";
import { Icon } from "../layout/icons";
import { CatalogueCover } from "./catalogue-cover";
import { recordLine } from "./request-dialog";

export function RecordDetailsDialog({
  record,
  onClose,
}: {
  record: CatalogueRecord;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const detail = useQuery(catalogueReleaseQuery(record.releaseMbid));

  useEffect(() => {
    const node = dialog.current;
    if (node && !node.open) node.showModal();
  }, []);

  const edition = detail.data;
  const facts = edition
    ? [edition.artist, edition.date, edition.country, edition.status]
        .filter(Boolean)
        .join(" · ")
    : "";

  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: Escape closes a <dialog> natively
    <dialog
      ref={dialog}
      className="folder-picker record-details-dialog"
      aria-labelledby={titleId}
      onClose={onClose}
      onClick={(event) => {
        // A click on the backdrop lands on the dialog itself, outside its box.
        const node = dialog.current;
        if (!node || event.target !== node) return;
        const box = node.getBoundingClientRect();
        const inside =
          event.clientX >= box.left &&
          event.clientX <= box.right &&
          event.clientY >= box.top &&
          event.clientY <= box.bottom;
        if (!inside) node.close();
      }}
    >
      <header className="record-details-head">
        <CatalogueCover
          releaseGroupMbid={record.releaseGroup}
          title={record.title}
          className="request-dialog-cover"
        />
        <div className="record-details-title">
          <h2 id={titleId}>{record.title}</h2>
          <p className="muted">{recordLine(record)}</p>
          {edition && facts ? (
            <p className="muted record-details-edition">
              {edition.title !== record.title ? `${edition.title} · ` : ""}
              {facts}
            </p>
          ) : null}
        </div>
        <button
          type="button"
          className="properties-close"
          aria-label={t("jobs.edition.close")}
          onClick={() => dialog.current?.close()}
        >
          <Icon name="close" />
        </button>
      </header>

      {edition ? (
        <section className="record-details-tracks" aria-live="polite">
          <h3>
            {t("common.tracks", { count: edition.tracks.length })}
            {" — "}
            {edition.title}
          </h3>
          <ol>
            {edition.tracks.map((track) => (
              <li key={track.track_mbid}>
                <span>{track.title}</span>
                {track.length_ms === null ? null : (
                  <small className="muted">
                    {formatDuration(track.length_ms)}
                  </small>
                )}
              </li>
            ))}
          </ol>
        </section>
      ) : detail.error ? (
        <div className="edition-failed">
          <p className="error" role="alert">
            {t("requests.detailsFailed")}
          </p>
          <button
            type="button"
            disabled={detail.isFetching}
            onClick={() => void detail.refetch()}
          >
            {t("requests.retry")}
          </button>
        </div>
      ) : (
        <p className="muted" role="status">
          {t("common.loading")}…
        </p>
      )}
    </dialog>
  );
}
