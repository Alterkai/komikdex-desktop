//! What surrounds the window: the data folder, a small log, and telling the person
//! when the app cannot go on. A release build has no console, so without this a
//! failure would vanish without a trace.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// The log is moved aside once, to `komikdex.log.1`, when it would grow past this.
const LOG_LIMIT: u64 = 256 * 1024;
const ENTRY_LIMIT: usize = 4000;

/// The same folder as kdx uses, so both see the same sign-in and uploads.
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("KDX_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|dir| dir.join("KomikDex")))
}

fn log_file() -> Option<PathBuf> {
    Some(data_dir()?.join("log").join("komikdex.log"))
}

/// Writes an error and what caused it to the log.
pub fn record_error(error: &dyn std::error::Error) {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    record("galat", &scrub(&text));
}

/// Logs every panic, on any thread. Only one that ends the app is shown to the
/// person, by `main`.
pub fn record_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record("panic", &describe_panic(info));
        previous(info);
    }));
}

fn describe_panic(info: &PanicHookInfo) -> String {
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("tanpa pesan");
    let thread = std::thread::current();
    // The location comes from the compiler, so it is not scrubbed.
    let location = info
        .location()
        .map_or_else(|| "lokasi tidak diketahui".into(), ToString::to_string);
    format!(
        "utas {} di {location}: {}",
        thread.name().unwrap_or("tanpa nama"),
        scrub(message)
    )
}

/// Losing a log line must never make things worse, so failures are ignored.
fn record(kind: &str, text: &str) {
    static WRITING: Mutex<()> = Mutex::new(());
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(file) = log_file() {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = append(&file, &entry(seconds, kind, text), LOG_LIMIT);
    }
}

fn entry(seconds: u64, kind: &str, text: &str) -> String {
    let text: String = text.chars().take(ENTRY_LIMIT).collect();
    format!(
        "{} KomikDex {} {} {} [{kind}] {text}\n",
        utc(seconds),
        env!("CARGO_PKG_VERSION"),
        os(),
        std::env::consts::ARCH,
    )
}

fn append(file: &Path, line: &str, limit: u64) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    if fs::metadata(file).is_ok_and(|m| m.len() + line.len() as u64 > limit) {
        let mut old = file.as_os_str().to_owned();
        old.push(".1");
        fs::rename(file, old)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(line.as_bytes())
}

/// `2026-12-31T23:59:59Z`, after Howard Hinnant's `civil_from_days`.
fn utc(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

#[cfg(windows)]
fn os() -> String {
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

    // SAFETY: the struct is plain data, and its size is set as the call requires.
    let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
    // SAFETY: `info` is a valid, writable OSVERSIONINFOW.
    if unsafe { RtlGetVersion(&mut info) } < 0 {
        return "Windows".into();
    }
    format!(
        "Windows {}.{}.{}",
        info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
    )
}

#[cfg(not(windows))]
fn os() -> String {
    std::env::consts::OS.into()
}

/// Takes out what must never reach the log: header lines, email addresses, the
/// query of an address, sign-in codes and anything that looks like a token.
fn scrub(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            let header = ["authorization", "bearer", "cookie", "x-api-key"];
            if header.iter().any(|word| lower.contains(word)) {
                let end = if line.ends_with('\n') { "\n" } else { "" };
                return format!("[baris disensor]{end}");
            }
            line.split_inclusive(char::is_whitespace)
                .map(scrub_word)
                .collect()
        })
        .collect()
}

fn scrub_word(word: &str) -> String {
    let body = word.trim_end();
    let space = &word[body.len()..];
    if body
        .split_once('@')
        .is_some_and(|(name, host)| !name.is_empty() && host.contains('.'))
    {
        return format!("[email]{space}");
    }
    let body = match body.find(['?', '#']) {
        Some(at) if body.contains("://") => &body[..at],
        _ => body,
    };
    let part = |c: char| c.is_ascii_alphanumeric() || "-_+=".contains(c);
    let mut clean = String::new();
    let mut rest = body;
    while let Some(start) = rest.find(part) {
        clean.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(|c| !part(c)).unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        clean.push_str(if is_secret(run) { "[disensor]" } else { run });
        rest = after;
    }
    clean.push_str(rest);
    clean + space
}

fn is_secret(run: &str) -> bool {
    let letters = run.chars().any(|c| c.is_ascii_alphabetic());
    let digits = run.chars().any(|c| c.is_ascii_digit());
    let long = run.len() >= 16 && letters && digits;
    // A sign-in code, such as ABCD-1234.
    let code = letters
        && run.split_once('-').is_some_and(|(a, b)| {
            [a, b].iter().all(|half| {
                (3..=5).contains(&half.len())
                    && half
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            })
        });
    let named = run.split_once('=').is_some_and(|(key, value)| {
        let key = key.to_ascii_lowercase();
        !value.is_empty()
            && ["token", "code", "secret", "password", "signature"]
                .iter()
                .any(|word| key.ends_with(word))
    });
    long || code || named
}

/// Keeps a named mutex until the process ends, so the installer can tell that the
/// app is open and wait for it. Its name is `AppMutex` in `installer/komikdex.iss`.
pub fn hold_app_mutex() {
    #[cfg(windows)]
    hold_mutex("KomikDexDesktop.Running");
}

/// Until the process ends.
#[cfg(windows)]
pub fn hold_mutex(name: &str) {
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: `name` ends in a zero and outlives the call. The handle is never
    // closed on purpose: Windows releases it when the process ends.
    unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
}

/// Whether another process holds a mutex of this name.
#[cfg(windows)]
pub fn mutex_exists(name: &str) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};

    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: `name` ends in a zero and outlives the call; a handle that was
    // opened is closed at once.
    unsafe {
        let mutex = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr());
        !mutex.is_null() && CloseHandle(mutex) != 0
    }
}

/// Says in a native dialog that the app cannot go on.
pub fn tell_failure() {
    let mut text = String::from("Maaf, KomikDex berhenti karena ada masalah. Coba buka lagi, ya.");
    if let Some(file) = log_file().filter(|file| file.exists()) {
        text += &format!(
            "\n\nKalau masih begitu, kirim file catatan ini ke admin:\n{}",
            file.display()
        );
    }
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("KomikDex")
        .set_description(text)
        .show();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_written_in_utc() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_827_696), "2000-02-29T12:34:56Z");
        assert_eq!(utc(1_798_761_599), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn an_entry_says_the_version_and_is_cut_short() {
        let line = entry(0, "galat", &"é".repeat(ENTRY_LIMIT * 2));
        assert!(line.starts_with(&format!(
            "1970-01-01T00:00:00Z KomikDex {} ",
            env!("CARGO_PKG_VERSION")
        )));
        assert!(line.contains(" [galat] é"));
        assert!(line.chars().count() < ENTRY_LIMIT + 100);
        assert!(line.ends_with('\n'));
    }

    #[test]
    fn the_log_is_moved_aside_once() {
        let folder = std::env::temp_dir().join(format!("kdx-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let file = folder.join("log").join("komikdex.log");
        let old = folder.join("log").join("komikdex.log.1");

        append(&file, "satu\n", 12).unwrap();
        append(&file, "dua\n", 12).unwrap();
        assert!(!old.exists());
        append(&file, "tiga\n", 12).unwrap();
        assert_eq!(fs::read_to_string(&old).unwrap(), "satu\ndua\n");
        assert_eq!(fs::read_to_string(&file).unwrap(), "tiga\n");
        append(&file, "empat lima\n", 12).unwrap();
        assert_eq!(fs::read_to_string(&old).unwrap(), "tiga\n");
        assert_eq!(fs::read_dir(folder.join("log")).unwrap().count(), 2);

        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn secrets_do_not_reach_the_log() {
        let clean = scrub(concat!(
            "gagal untuk budi.s@contoh.co.id\n",
            "Authorization: Token abc\n",
            "GET https://s3.contoh.net/a/b.webp?X-Amz-Signature=deadbeef#x\n",
            "kunci eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0 kode ABCD-1234\n",
            "access_token=pendek user_code=zz",
        ));
        for secret in [
            "budi",
            "abc",
            "deadbeef",
            "eyJ",
            "ABCD-1234",
            "pendek",
            "zz",
        ] {
            assert!(!clean.contains(secret), "{secret} in {clean}");
        }
        assert!(clean.contains("https://s3.contoh.net/a/b.webp\n"));
    }

    #[test]
    fn ordinary_errors_stay_readable() {
        for text in [
            "local database error: unable to open database file",
            "token rejected by the server",
            r"C:\Users\Budi\AppData\Local\KomikDex\uploads.db: Access is denied. (os error 5)",
        ] {
            assert_eq!(scrub(text), text);
        }
    }
}
