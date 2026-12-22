# KomikDex Desktop

Chapter uploader for KomikDex. This first stage is the upload engine (`komikdex_core`)
and `kdx`, a small command line tool to test it. A native window comes later on the
same library.

The engine converts pages on your computer the same way the web app does, uploads them,
and can be stopped at any point: running the same upload again continues it.

## Build

Needs stable Rust and a C compiler (MSVC Build Tools on Windows).

```sh
cargo build --release -p kdx
cargo test --workspace
```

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

## Layout

```
crates/core   engine: rules, pages, process, api, auth, upload
crates/cli    kdx
```

`crates/core/src/rules.rs` mirrors the image rules of the backend and the web app;
change them together.
