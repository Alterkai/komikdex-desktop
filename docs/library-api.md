# Library API

What the desktop app needs from the backend for local backups and for making
old pages smaller. All routes take a desktop token (`Authorization: Bearer
kdxd_…`) or a web sign-in, and answer errors as `{ "message": string }` like
the rest of the API. Successful answers are wrapped the same way: the shapes
below are what `data` holds.

Scope: chapters of the groups the caller is a member of. With
`chapter.upload` or `chapter.manage`: every chapter. Outside it, a chapter
answers 404.

## GET /groups/mine

`[{ "id": 1, "slug": "…", "name": "…", "role": "…" | null }]`. `role` is null for a group the
account only sees as staff. A backup of one's own groups takes the chapters whose `groupId`
is one of those with a role, chapter by chapter; a server that sends no `role` lists only
groups the account is in.

## GET /desktop/library

```json
{
  "canOptimize": true,
  "mangas": [{ "id": "judul", "title": "Judul" }],
  "groups": [{ "id": 1, "name": "Alterkai" }],
  "chapters": [{
    "id": "judul-12", "mangaId": "judul", "number": 12, "title": "Ch. 12",
    "groupId": 1, "pages": 38, "heavyPages": 38, "version": "9f86d081…"
  }]
}
```

- `version`: hash of the page list; changes exactly when the pages do.
- `heavyPages`: pages of ours that are stored as JPEG or PNG.
- `canOptimize`: the caller has `chapter.manage`.
- Mangas by title, chapters by manga and number. Only mangas with chapters in scope.

## GET /desktop/library/chapters/:id

```json
{
  "id": "judul-12", "mangaId": "judul", "number": 12, "title": "Ch. 12",
  "groupId": 1, "version": "9f86d081…",
  "pages": [{ "entry": "uploads/judul/ch-12/0.jpg", "url": "https://…" }]
}
```

- `entry` is the stored value, in reading order. It names the page in a replacement.
- `url` is a presigned GET, valid for an hour; null when the file is not in our storage.
- The app's chapter preview reads this too: it shows the files of the backup where they
  match, and downloads the rest only as the reader gets to them.

## POST /desktop/library/chapters/:id/replacements/presign

Needs `chapter.manage`. Body `{ "sizes": [123456] }`, 1 to 200 WebP files.
Answers 201 `[{ "key": "staging/…", "url": "https://…" }]`: presigned PUTs bound to
`Content-Type: image/webp` and the exact length.

## POST /desktop/library/chapters/:id/replacements

Needs `chapter.manage`. Body
`{ "pages": [{ "index": 0, "entry": "uploads/…/0.jpg", "keys": ["staging/…"] }] }`, 1 to 50 pages and 200 files.
All or nothing. Answers `{ "version": "…", "restorableUntil": "2027-01-21T…Z" }`.

- 409 `code: "PAGES_CHANGED"`: a page at `index` is no longer `entry`. Load the chapter again.
- 422 `code: "BAD_PAGE"` with `errors: [{ "index", "message" }]`: not a readable
  WebP, larger than the rules allow, not smaller than the old page, or other
  dimensions. Allowed: the old dimensions, or scaled down in proportion (within
  1 px) to a width between `minWidth` and `maxWidth`.

- `keys` holds one file, or the slices of a long strip from top to bottom. They
  must be cut as uploads are: over `maxAspectRatio`, into pieces of
  `floor(width × sliceHeightRatio)`, the last one taking the rest. Together they
  must be smaller than the old page and fit its dimensions.
- `key` with a single file is what the first versions of the app send.
- Saved reading positions move along with the pages.

The old files stay for 30 days.

## POST /desktop/library/chapters/:id/restore-images

Needs `chapter.manage`. Puts back every page that was replaced, is still in
place and has its old file. Answers `{ "restored": 12, "version": "…" }`.

## GET, POST and DELETE /desktop/backups

The record of which computer holds which chapters. KomikDex only; a server without these
routes answers 404 and the app says nothing about them.

- `GET` → `{ "reported": 120, "reportedAt": "…" | null, "network": [{ "mangaId": "…", "chapters": 40, "copies": 2 }] }`.
  `reported` counts the records of this computer. `network` has the titles the account can
  reach; `copies` is the number of accounts holding the least copied chapter of one.
- `POST { "full", "scope": "GROUPS" | "ALL" | "CHOSEN", "bytes", "saved": [{ "id", "version" }], "removed": ["id"] }`
  → `{ "saved": n }`. At most 1000 in each list. `full: true` clears the records of this
  computer first. Unknown chapters are ignored.
- `DELETE` → `{ "removed": n }`.

The app sends nothing before the person said yes (kept per account). It reports what is
complete in the backup folder: only the differences, and everything after the yes, after
the folder changed, when `reported` is not what it was, or after a report that did not get
through. A missing folder reports nothing.

## Missing images

A chapter that is still listed while files of its pages are gone. KomikDex only. The app
asks about one chapter when the list is loaded; 404 or 403 means the server cannot do this,
and nothing of it is shown.

### GET /desktop/library/chapters/:id/missing

`{ "version": "…", "missing": [{ "index": 0, "type": "image/webp" }] }`. `index` counts from
0 in reading order; `type` is the content type the file has to be uploaded with.

### POST /desktop/library/chapters/:id/repair/presign

`{ "files": [{ "index": 0, "size": 12345 }] }`, 1 to 200 → 201
`[{ "index": 0, "key": "…", "url": "…" }]`. Each file is PUT with that exact size and the
`type` of its page.

### POST /desktop/library/chapters/:id/repair

`{ "version": "…", "pages": [{ "index": 0, "key": "…" }] }`, 1 to 50 → `{ "repaired": 1 }`.

- `409 PAGES_CHANGED`: the chapter is another version; the app leaves it alone.
- `422 BAD_PAGE` with `errors: [{ "index", "message" }]`.

A repair does not change `version`: the app sends further batches, and later checks against
the same backup, with the version it had.

The app uses only a backup whose manifest has the same `version`, takes the file named after
the position of the page (`001.webp` is index 0), and sends it only if its size is the one
of the manifest and its first bytes are of `type`.
