use std::fmt;

/// One source page that could not be processed or was rejected by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageFailure {
    pub file: String,
    pub reason: String,
}

/// Why a site cannot be added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteProblem {
    BadAddress,
    Unreachable,
    /// Not WordPress, or without our plugin: from outside both look alike.
    NoPlugin,
    /// The plugin is there, but the theme has no list of titles.
    Theme,
    /// Something on the site turns the app away.
    Refused,
    Broken,
    /// It leads to this other host.
    Elsewhere(String),
    Known,
}

impl SiteProblem {
    fn message(&self, host: &str) -> String {
        match self {
            Self::BadAddress => {
                "Alamatnya tidak bisa dibaca. Ketik alamat situsmu, contohnya situsku.com.".into()
            }
            Self::Unreachable => format!(
                "{host} tidak bisa dihubungi. Cek lagi alamatnya dan internet kamu. Situsnya juga harus bisa dibuka dengan https."
            ),
            Self::NoPlugin => format!(
                "Plugin KomikDex Uploader belum ada di {host}. Pasang dan aktifkan pluginnya di WordPress, lalu coba lagi."
            ),
            Self::Theme => format!(
                "Tema {host} belum didukung. Pluginnya butuh tema manga Themesia, seperti MangaReader atau MangaStream."
            ),
            Self::Refused => format!(
                "{host} menolak aplikasi ini. Biasanya karena plugin keamanan atau Cloudflare. Izinkan wp-admin/admin-ajax.php, lalu coba lagi."
            ),
            Self::Broken => format!("{host} sedang bermasalah. Tunggu sebentar, lalu coba lagi."),
            Self::Elsewhere(other) => {
                format!("{host} mengarah ke {other}. Kalau itu memang situsmu, ketik alamat itu.")
            }
            Self::Known => format!("{host} sudah ada di daftar."),
        }
    }
}

type Source = Box<dyn std::error::Error + Send + Sync>;

/// `Display`/`source` are for logs; [`Error::message`] is what the user reads.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not signed in")]
    NotSignedIn,
    #[error("token rejected by the server")]
    SignedOut,
    #[error("network error")]
    Network(#[source] Source),
    #[error("server answered {status}: {message}")]
    Server {
        status: u16,
        message: String,
        code: Option<String>,
        retry_after: Option<u64>,
    },
    /// The server no longer accepts this version of the app.
    #[error("this version is too old for the server")]
    Outdated { min_version: Option<String> },
    #[error("unreadable server response")]
    BadResponse(#[source] Source),
    #[error("storage refused a page with status {0}")]
    Storage(u16),
    #[error("cancelled")]
    Cancelled,
    #[error("folder cannot be read")]
    Folder(#[source] std::io::Error),
    #[error("folder has no supported images")]
    NoPages,
    #[error("{} page(s) could not be processed", .0.len())]
    Pages(Vec<PageFailure>),
    #[error("chapter {0} already exists for the group")]
    DuplicateChapter(String),
    #[error("chapter number is not valid")]
    BadNumber,
    #[error("upload rules changed twice in a row")]
    RulesChanged,
    #[error("finalize job failed: {message}")]
    JobFailed {
        message: String,
        pages: Vec<PageFailure>,
    },
    #[error("finalize outcome unknown")]
    FinalizeUnknown(#[source] Source),
    #[error("finalize job still running")]
    StillProcessing,
    #[error("upload locked by another process")]
    Busy,
    #[error("another instance is running")]
    AlreadyRunning,
    #[error("API address not allowed")]
    BadApiUrl,
    #[error("{host} cannot be added: {problem:?}")]
    Site { host: String, problem: SiteProblem },
    #[error("login denied")]
    LoginDenied,
    #[error("login expired")]
    LoginExpired,
    #[error("refused to open the verification address")]
    UnsafeVerifyUrl,
    #[error("token store failed")]
    TokenStore(#[source] Source),
    #[error("file error")]
    Io(#[from] std::io::Error),
    /// The database was changed by a newer version of the app.
    #[error("local data belongs to a newer version")]
    NewerData,
    #[error("local database error")]
    Database(#[from] rusqlite::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

struct PageList<'a>(&'a [PageFailure]);

impl fmt::Display for PageList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for page in self.0 {
            write!(f, "\n  - {}: {}", page.file, page.reason)?;
        }
        Ok(())
    }
}

impl Error {
    /// Indonesian text for the person using the app.
    pub fn message(&self) -> String {
        let text = match self {
            Self::NotSignedIn => "Kamu belum masuk. Masuk dulu, lalu coba lagi.",
            Self::SignedOut => {
                "Sesi kamu sudah berakhir. Masuk lagi. Unggahan yang belum selesai tetap tersimpan."
            }
            Self::Network(_) => "Tidak bisa terhubung ke situs. Cek internet kamu, lalu coba lagi.",
            Self::Server {
                status,
                message,
                retry_after,
                ..
            } => {
                return match (*status, retry_after) {
                    (429, Some(wait)) => format!("{message} Coba lagi dalam {wait} detik."),
                    (500.., _) => {
                        "Situs sedang bermasalah. Tunggu sebentar, lalu coba lagi.".into()
                    }
                    _ => message.clone(),
                };
            }
            Self::Outdated { .. } => {
                "Versi aplikasi ini sudah tidak didukung. Pasang versi terbaru dulu, ya. Unggahanmu tetap tersimpan."
            }
            Self::BadResponse(_) => {
                "Jawaban situs tidak bisa dibaca. Coba lagi nanti atau perbarui aplikasinya."
            }
            Self::Storage(_) => {
                "Gagal mengirim halaman ke penyimpanan. Coba lagi. Halaman yang sudah terkirim tidak diulang."
            }
            Self::Cancelled => "Dibatalkan. Jalankan lagi untuk melanjutkan.",
            Self::Folder(_) => "Folder tidak bisa dibuka. Cek lagi lokasi foldernya.",
            Self::NoPages => {
                "Tidak ada gambar di folder ini. Pilih folder berisi file jpg, png, atau webp."
            }
            Self::Pages(pages) => {
                return format!(
                    "Ada halaman yang bermasalah. Perbaiki file ini, lalu coba lagi:{}",
                    PageList(pages)
                );
            }
            Self::DuplicateChapter(number) => {
                return format!(
                    "Chapter {number} dari grup ini sudah ada, mungkin masih berupa draf atau terjadwal. Cek lagi nomor chapternya."
                );
            }
            Self::BadNumber => "Nomor chapter tidak valid. Isi angka, contohnya 12 atau 12.5.",
            Self::RulesChanged => "Aturan unggahan terus berubah. Tunggu sebentar, lalu coba lagi.",
            Self::JobFailed { message, pages } => {
                return format!(
                    "Situs gagal membuat chapternya: {message}{}\nPerbaiki kalau perlu, lalu coba lagi.",
                    PageList(pages)
                );
            }
            Self::FinalizeUnknown(_) => {
                "Belum jelas apakah chapternya sudah dibuat. Tunggu beberapa menit, lalu jalankan lagi. Chapternya tidak akan dobel."
            }
            Self::StillProcessing => {
                "Situs masih memproses chapternya. Tunggu beberapa menit, lalu jalankan lagi."
            }
            Self::Busy => "Unggahan ini sedang dijalankan di jendela lain. Tunggu sampai selesai.",
            Self::AlreadyRunning => {
                "KomikDex sudah terbuka. Pakai jendela yang sudah ada, atau tutup dulu."
            }
            Self::BadApiUrl => "Alamat situs tidak diizinkan. Pakai alamat https.",
            Self::Site { host, problem } => return problem.message(host),
            Self::LoginDenied => {
                "Permintaan masuk ditolak di browser. Ulangi kalau itu tidak sengaja."
            }
            Self::LoginExpired => "Waktu untuk masuk sudah habis. Ulangi dari awal.",
            Self::UnsafeVerifyUrl => {
                "Situs memberi alamat yang tidak aman, jadi tidak dibuka. Laporkan ke admin."
            }
            Self::TokenStore(_) => {
                "Tidak bisa menyimpan data masuk di komputer ini. Coba masuk lagi."
            }
            Self::Io(_) => {
                "Gagal membaca atau menulis file. Cek ruang disk dan izin foldernya, lalu coba lagi."
            }
            Self::NewerData => {
                "Data di komputer ini dibuat oleh KomikDex versi yang lebih baru, jadi tidak dibuka supaya tidak rusak. Pasang versi terbaru, lalu buka lagi. Datamu tetap aman."
            }
            Self::Database(error)
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) =>
            {
                "Disk penuh. Kosongkan ruang di drive itu, lalu coba lagi."
            }
            Self::Database(_) => {
                "Data unggahan di komputer ini bermasalah. Tutup aplikasi lain, lalu coba lagi."
            }
        };
        text.to_string()
    }
}
