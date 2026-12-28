//! `kdx`: command line front end of the upload engine, used for testing it.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use clap::{Args, Parser, Subcommand};
use komikdex_core::api::{Api, DEFAULT_API};
use komikdex_core::auth::{self, TokenStore};
use komikdex_core::pages::list_pages;
use komikdex_core::process::{ProcessOptions, process_pages};
use komikdex_core::rules::ImageRules;
use komikdex_core::schedule::{self, Publish};
use komikdex_core::upload::{UploadRequest, Uploader};
use komikdex_core::{CancellationToken, Error, Event, Events};

#[derive(Parser)]
#[command(name = "kdx", version, about = "Upload chapter ke KomikDex")]
struct Cli {
    /// Alamat API (untuk pengujian)
    #[arg(long, env = "KDX_API", default_value = DEFAULT_API, global = true)]
    api: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Masuk lewat browser
    Masuk,
    /// Keluar dan hapus data masuk di komputer ini
    Keluar,
    /// Lihat akun yang sedang masuk
    Status,
    /// Lihat grup kamu
    Grup,
    /// Cari judul untuk mendapatkan ID-nya
    Cari { judul: Vec<String> },
    /// Upload satu chapter dari sebuah folder
    Upload {
        folder: PathBuf,
        #[arg(long)]
        manga: String,
        #[arg(long)]
        nomor: f64,
        #[arg(long)]
        grup: Option<i64>,
        #[arg(long)]
        judul: Option<String>,
        #[command(flatten)]
        tuning: Tuning,
    },
    /// Ubah gambar saja, tanpa upload
    Proses {
        folder: PathBuf,
        #[arg(long)]
        keluar: PathBuf,
        /// Aturan upload dalam file JSON
        #[arg(long)]
        rules: Option<PathBuf>,
        #[command(flatten)]
        tuning: Tuning,
    },
}

#[derive(Args)]
struct Tuning {
    /// Jumlah gambar yang diproses bersamaan
    #[arg(long)]
    threads: Option<usize>,
    /// Batas memori untuk gambar, dalam MB
    #[arg(long)]
    memori: Option<u64>,
}

impl Tuning {
    fn options(&self) -> ProcessOptions {
        let mut options = ProcessOptions::default();
        if let Some(threads) = self.threads {
            options.threads = threads.max(1);
        }
        if let Some(mb) = self.memori {
            options.memory_budget = mb.saturating_mul(1024 * 1024);
        }
        options
    }
}

/// A problem explained to the user in the CLI's own words, or one from the engine.
enum Failure {
    Text(String),
    Engine(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Engine(error)
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("Membatalkan...");
            trigger.cancel();
        }
    });

    match run(cli, cancel).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Text(text)) => {
            eprintln!("{text}");
            ExitCode::FAILURE
        }
        Err(Failure::Engine(error)) => {
            match error {
                Error::NotSignedIn | Error::SignedOut => {
                    eprintln!("{}\nJalankan: kdx masuk", error.message());
                }
                _ => eprintln!("{}", error.message()),
            }
            if std::env::var_os("KDX_DEBUG").is_some() {
                eprintln!("{error:?}");
            }
            match error {
                Error::Cancelled => ExitCode::from(130),
                _ => ExitCode::FAILURE,
            }
        }
    }
}

fn data_dir() -> Result<PathBuf, Failure> {
    let dir = std::env::var_os("KDX_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|d| d.join("KomikDex")))
        .ok_or_else(|| {
            Failure::Text("Folder data aplikasi tidak ditemukan. Isi KDX_DATA_DIR.".into())
        })?;
    std::fs::create_dir_all(&dir).map_err(Error::Io)?;
    Ok(dir)
}

/// An API client carrying the stored token, if there is one.
fn connect(api: &str) -> Result<(Api, Box<dyn TokenStore>), Failure> {
    let api = Api::new(api, None)?;
    let store = auth::default_token_store(&data_dir()?, api.base());
    api.set_token(store.load()?);
    Ok((api, store))
}

fn signed_in(api: &str) -> Result<Api, Failure> {
    let (api, _) = connect(api)?;
    if !api.has_token() {
        return Err(Error::NotSignedIn.into());
    }
    Ok(api)
}

/// Runs a request unless Ctrl+C comes first.
async fn guard<T>(
    cancel: &CancellationToken,
    step: impl Future<Output = komikdex_core::Result<T>>,
) -> Result<T, Failure> {
    let result = cancel.run_until_cancelled(step).await;
    Ok(result.unwrap_or(Err(Error::Cancelled))?)
}

fn progress() -> Events {
    Arc::new(|event| match event {
        Event::Warning(text) => eprintln!("{text}"),
        Event::PageProcessed { done, total, file } => println!("Memproses {done}/{total}: {file}"),
        Event::PageUploaded { done, total } => println!("Mengirim {done}/{total}"),
        Event::RulesChanged => println!("Aturan upload berubah, gambar diproses ulang."),
        Event::Finalizing => println!("Membuat chapter..."),
        Event::Waiting => println!("Menunggu server..."),
    })
}

async fn run(cli: Cli, cancel: CancellationToken) -> Result<(), Failure> {
    match cli.command {
        Command::Masuk => {
            let (api, store) = connect(&cli.api)?;
            let device = gethostname::gethostname().to_string_lossy().into_owned();
            let user = auth::login(
                &api,
                &device,
                store.as_ref(),
                &auth::open_browser,
                &|prompt| {
                    println!(
                        "Setujui di browser. Kalau tidak terbuka sendiri, buka:\n  {}\nPastikan kodenya sama: {}",
                        prompt.verify_url, prompt.user_code
                    );
                },
                &cancel,
            )
            .await?;
            println!("Berhasil masuk sebagai {}.", user.label());
        }
        Command::Keluar => {
            let (api, store) = connect(&cli.api)?;
            let remote = match api.has_token() {
                true => guard(&cancel, api.logout()).await,
                false => Ok(()),
            };
            store.delete()?;
            println!("Kamu sudah keluar.");
            if matches!(remote, Err(Failure::Engine(ref e)) if !matches!(e, Error::SignedOut)) {
                println!(
                    "Server belum bisa dihubungi. Hapus perangkat ini lewat situs KomikDex kalau perlu."
                );
            }
        }
        Command::Status => {
            let api = signed_in(&cli.api)?;
            let me = guard(&cancel, api.me()).await?;
            println!("Masuk sebagai {} ({}).", me.user.label(), me.device.name);
        }
        Command::Grup => {
            let api = signed_in(&cli.api)?;
            let groups = guard(&cancel, api.groups()).await?;
            if groups.is_empty() {
                println!("Kamu belum punya grup. Minta admin grup menambahkan kamu.");
            }
            for group in groups {
                println!("{}\t{}", group.id, group.name);
            }
        }
        Command::Cari { judul } => {
            let api = Api::new(&cli.api, None)?;
            let found = guard(&cancel, api.search_manga(&judul.join(" "), 10)).await?;
            if found.is_empty() {
                println!("Tidak ketemu. Coba kata lain.");
            }
            for manga in found {
                println!("{}\t{}", manga.id, manga.title);
            }
        }
        Command::Upload {
            folder,
            manga,
            nomor,
            grup,
            judul,
            tuning,
        } => {
            let api = signed_in(&cli.api)?;
            let group_id = match grup {
                Some(id) => id,
                None => only_group(&api, &cancel).await?,
            };
            let uploader = Uploader {
                api: &api,
                data_dir: data_dir()?,
                options: tuning.options(),
                events: progress(),
                cancel,
            };
            let done = uploader
                .upload_chapter(&UploadRequest {
                    folder,
                    manga_id: manga,
                    group_id,
                    number: nomor,
                    title: judul,
                    publish: Publish::Now,
                    shared: false,
                    inserts: None,
                })
                .await?;
            // An upload the app had begun may have been asked for differently.
            match done.publish {
                Publish::Now => println!("Selesai. Chapter {nomor} sudah tayang."),
                Publish::Draft => println!("Selesai. Chapter {nomor} tersimpan sebagai draf."),
                Publish::At(at) => {
                    println!("Selesai. Chapter {nomor} terjadwal, {}.", schedule::iso(at));
                }
            }
        }
        Command::Proses {
            folder,
            keluar,
            rules,
            tuning,
        } => convert(&folder, &keluar, rules.as_deref(), &tuning, &cancel)?,
    }
    Ok(())
}

async fn only_group(api: &Api, cancel: &CancellationToken) -> Result<i64, Failure> {
    let groups = guard(cancel, api.groups()).await?;
    match groups.as_slice() {
        [group] => Ok(group.id),
        [] => Err(Failure::Text(
            "Kamu belum punya grup. Minta admin grup menambahkan kamu.".into(),
        )),
        _ => {
            let list: Vec<String> = groups
                .iter()
                .map(|g| format!("  --grup {}  {}", g.id, g.name))
                .collect();
            Err(Failure::Text(format!(
                "Kamu punya beberapa grup. Pilih salah satu:\n{}",
                list.join("\n")
            )))
        }
    }
}

fn convert(
    folder: &Path,
    out: &Path,
    rules: Option<&Path>,
    tuning: &Tuning,
    cancel: &CancellationToken,
) -> Result<(), Failure> {
    let rules = match rules {
        Some(path) => std::fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice::<ImageRules>(&data).ok())
            .ok_or_else(|| {
                Failure::Text("File aturan tidak bisa dibaca. Cek lokasi dan isinya.".into())
            })?,
        None => ImageRules::default(),
    };
    let listed = list_pages(folder)?;
    std::fs::create_dir_all(out).map_err(Error::Io)?;
    if same_dir(folder, out) {
        return Err(Failure::Text(
            "Folder hasil harus berbeda dari folder gambar asli.".into(),
        ));
    }
    let events = progress();
    for warning in listed.warnings {
        events(Event::Warning(warning));
    }

    let started = Instant::now();
    let pages = process_pages(
        &listed.pages,
        &rules,
        out,
        &tuning.options(),
        cancel,
        &events,
    )?;
    let elapsed = started.elapsed();
    let mut total = 0;
    for (number, page) in pages.iter().enumerate() {
        let name = format!("{:03}.webp", number + 1);
        std::fs::rename(&page.path, out.join(&name)).map_err(Error::Io)?;
        total += page.size;
        println!(
            "{name}  {}×{}  {} KB  dari {}",
            page.width,
            page.height,
            page.size / 1000,
            page.source
        );
    }
    println!(
        "{} halaman, {:.1} MB, {:.1} detik.",
        pages.len(),
        total as f64 / 1_000_000.0,
        elapsed.as_secs_f64()
    );
    Ok(())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}
