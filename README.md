# KomikDex Desktop

## Unduh

Ambil `KomikDex-Setup-x.y.z.exe` dari [rilis terbaru](https://github.com/Alterkai/komikdex-desktop/releases/latest)
(Windows 10 atau 11, 64-bit). Pemasangnya belum ditandatangani, jadi kalau Windows
memperingatkan, klik "Info selengkapnya" lalu "Tetap jalankan".

## About

Chapter uploader for KomikDex: the upload engine (`komikdex_core`), the window
(`komikdex-desktop`, Slint) and `kdx`, a small command line tool to test the engine.
The window keeps its data in the same folder as `kdx` and reads the same `KDX_API` and
`KDX_DATA_DIR`.

The engine converts pages on your computer the same way the web app does, uploads them,
and can be stopped at any point: running the same upload again continues it.

The window can also keep a local backup of the chapters on the website, and replace old,
heavy page images there with smaller ones. A backup is plain folders of images, described
by `manga.json` and `chapter.json`. The routes this needs are in `docs/library-api.md`.

The project page reads a folder with the titles someone works on: which chapters have raws,
a translation, cleaned pages and a finished result. It never moves or changes files there.
Pictures added as promotion or credit pages are put among the pages of a chapter while it
is uploaded; where a promotion goes is random but always the same for the same chapter.

## Build

Needs stable Rust and a C compiler (MSVC Build Tools on Windows).

```sh
cargo build --release -p kdx
cargo test --workspace
```

## Window

On Linux, building it also needs `libfontconfig1-dev`; running it under X11 needs
`libxkbcommon-x11-0`.

```sh
cargo run -p komikdex-desktop --features demo -- --demo both     # imitated engine
cargo run -p komikdex-desktop --features demo -- --shot drafts out.png [--light] [--size 860x560]
```

Scenes: `signin`, `signin-code`, `empty`, `drafts`, `drafts-many`, `queue`, `both`, `many`,
`schedule`, `outdated`, `signin-outdated`, `backup-outdated`, `slim-outdated`, `update`,
`update-downloading`, `update-failed`, `update-busy`, and with a WordPress site too: `sites`,
`sites-queue`, `sites-signedout`, `sites-list`, `sites-add`;
`--shot` also has `search`, `drop`, `menu`, `problems`, `about`, `whats-new`, `whats-new-many`, `signout`, `schedule-menu`,
`schedule-dialog`, `schedule-one`, `sites-menu`, `sites-search`, `sites-remove`, `newer`,
`add-title`, `add-title-form`, `add-title-manual`, `add-title-existing`, `add-title-denied` and
`add-title-lost`, `view-as`; the project page: `project`, `project-empty`, `project-search`,
`project-menu`, `project-promo`, `project-edit`; and the chapter viewer: `viewer`, `viewer-problem`, `viewer-error`.
The library pages:
`backup-empty`, `backup-list`, `backup-running`, `backup-done`,
`backup-done-closed`, `backup-auto`, `backup-auto-failed`, `backup-settings`, `backup-sites`,
`backup-sites-settings`, `backup-chapters`, `backup-mine`, `backup-repair`, `backup-repair-checking`, `backup-repair-found`,
`backup-repairing`, `backup-network`, `backup-network-ask`, `backup-network-off`, `backup-sites-mine`, `backup-settings-mine`, `slim-list`, `slim-running`, `slim-recent`, `slim-analysing`,
`slim-analysis` and `slim-manual`.

It draws in software, so it needs no graphics driver and stays small in memory.

## Usage

```sh
kdx masuk                      # sign in through the browser
kdx status
kdx grup                       # groups you can upload for
kdx cari <judul>               # find a manga ID
kdx upload <folder> --manga <id> --nomor <n> [--grup <id>] [--judul <text>] [--threads n] [--memori MB]
kdx proses <folder> --keluar <dir> [--rules file.json]   # convert only, offline
kdx keluar
```

A folder is one chapter: its jpg, png and webp files in name order (2 before 10).

| Variable | Meaning |
| --- | --- |
| `KDX_API` (or `--api`) | API address for testing; plain http only for localhost |
| `KDX_DATA_DIR` | Where upload progress is kept |
| `KDX_DEBUG` | Also print error details |

The sign-in token is kept in the Windows Credential Manager. On other systems it is a
private file in the data directory, meant for development only.

## WordPress

`wordpress/komikdex-uploader` is a plugin that answers the same requests as the KomikDex
website, for sites with a Themesia manga theme (MangaReader, MangaStream). It goes through
`wp-admin/admin-ajax.php`, so neither the REST API nor a password for the app is needed.
Each release has it as `komikdex-uploader.zip`, to be added under Plugins > Add New > Upload
Plugin; the site list of the window links to the newest one. Then add the site in the
window, from the menu of the account: any address of it will do. A chapter can go to several
sites at once, and each has its own account, titles and queue items. `kdx` takes one site at
a time:

```sh
kdx --api https://situs.example/wp-admin/admin-ajax.php masuk
```

`wordpress/tests/run.sh` tests the plugin on a real WordPress; it says what it needs.

## Releasing

1. Set the version in `[workspace.package]` of `Cargo.toml`, and run `cargo check` so
   `Cargo.lock` follows. If the plugin changed, raise its version too, in both places of
   `komikdex-uploader.php`.
2. Write `docs/releases/X.Y.Z.md`, for the people who use the app.
3. Once that is on `main`, tag the commit `vX.Y.Z` and push the tag.

The `release` workflow builds the installer (`installer/komikdex.iss`), tries installing,
updating and removing it, and publishes the release. Run it by hand to only build and test.

If the app cannot start or stops unexpectedly, the reason is in `log/komikdex.log` in
its data folder (`%LOCALAPPDATA%\KomikDex`).

## Local data

Everything is in `uploads.db`. Its `user_version` counts the steps of `MIGRATIONS` in
`crates/core/src/database.rs`: to change a table, add a step and never edit a released
one. Before the first step a copy is left beside it, such as `uploads.db.versi-0`. A
database from a newer version is not opened.

## Layout

```
crates/core   engine: rules, pages, process, api, auth, upload, library
crates/app    komikdex-desktop: the window
crates/cli    kdx
```

`crates/core/src/rules.rs` mirrors the image rules of the backend and the web app;
change them together.

Aturan gambar, batas jumlah halaman per batch unggah, dan pembacaan nama folder punya berkas
acuan di `shared/` (`rules.json` dan `folder-names.json`), yang diperiksa oleh `cargo test`.
Kalau mengubah salah satu aturan itu, perbarui berkas acuannya lalu salin tanpa diubah ke
repo lain.
