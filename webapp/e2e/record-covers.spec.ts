// Record covers on the request screens (RFC-033): fetched through the server
// with the session bearer and shown on the record's card and dialog.

import { expect, type Page, test } from "@playwright/test";

import { resetAndMockApi } from "./fixtures/api";
import { albums } from "./fixtures/catalogue";
import { jobs, release } from "./fixtures/jobs";

test.beforeEach(resetAndMockApi);

const POST_GROUP = "11111111-1111-4111-8111-111111111111";
const OTHER_POST_GROUP = "22222222-2222-4222-8222-222222222222";

/** An edition of a record, as MusicBrainz lists it. */
function edition(
  mbid: string,
  group: string,
  title: string,
  artist: string,
  year: string,
) {
  const listed = release(mbid, group, title, year, 11);
  return {
    ...listed,
    artist,
    release_group: {
      ...listed.release_group,
      title,
      first_release_date: year,
    },
  };
}

/** A library that takes requests and a MusicBrainz that lists the record. */
function offering() {
  jobs.offered = [{ kind: "acquire.release", worker_online: true }];
  jobs.releases = [
    edition(
      "aaaaaaaa-0000-4000-8000-000000000003",
      OTHER_POST_GROUP,
      "Post",
      "Paul Kelly",
      "1985",
    ),
    edition(
      "aaaaaaaa-0000-4000-8000-000000000001",
      POST_GROUP,
      "Post",
      "Björk",
      "1995",
    ),
  ];
}

/** The record section a search ends with, once the library answered. */
async function searched(page: Page, needle: string) {
  await page.goto("/search");
  await page.getByRole("textbox", { name: "Search query" }).fill(needle);
  const section = page.locator(".record-requests");
  await expect(
    section.getByRole("heading", { name: "Not in your library?" }),
  ).toBeVisible();
  return section;
}

test("shows the record's cover on its card and in the request dialog", async ({
  page,
}) => {
  offering();
  jobs.found = { artists: [], albums: [albums[0]], songs: [] };
  jobs.cover = {
    body: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
    contentType: "image/png",
  };
  const section = await searched(page, "post");
  await section.getByRole("button", { name: "Look on MusicBrainz" }).click();
  const card = section.getByRole("listitem").filter({ hasText: "Paul Kelly" });
  await expect(card.locator("img.cover")).toBeVisible();
  await card
    .getByRole("button", { name: "Request: Post — Paul Kelly" })
    .click();
  const dialog = page.getByRole("dialog", { name: "Ask for Post" });
  await expect(dialog.locator("img.cover")).toBeVisible();
});
