//! The task of the Windows Task Scheduler that starts the app without a window.
//! It belongs to the person: no administrator and no stored password. It only
//! wakes the app; whether a backup is due is decided there.

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use komikdex_core::engine::{BackupPlan, Every};

#[cfg(windows)]
use windows::{follow_now, remove_now};

/// Hour and minute at which the task runs; `None` is no task.
pub type Wanted = Option<(u8, u8)>;

pub fn wanted(plan: &BackupPlan) -> Wanted {
    (plan.every != Every::Never).then_some((plan.hour, plan.minute))
}

/// Whether backups also start while the app is closed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Registered {
    /// Not known yet, or there is no schedule.
    #[default]
    Unknown,
    Yes,
    /// Not on this system, or not for this copy of the app.
    OnlyWhileOpen,
    Failed,
}

/// Makes the task what is wanted.
pub fn follow(wanted: Wanted) -> Registered {
    #[cfg(windows)]
    if belongs_to_this_app() {
        return match follow_now(wanted) {
            Ok(()) if wanted.is_some() => Registered::Yes,
            Ok(()) => Registered::Unknown,
            Err(error) => {
                crate::startup::record_error(&error);
                match wanted {
                    Some(_) => Registered::Failed,
                    // It finds nothing to do and removes itself.
                    None => Registered::Unknown,
                }
            }
        };
    }
    match wanted {
        Some(_) => Registered::OnlyWhileOpen,
        None => Registered::Unknown,
    }
}

pub fn remove() -> io::Result<()> {
    #[cfg(windows)]
    if belongs_to_this_app() {
        return remove_now();
    }
    Ok(())
}

/// Only an installed copy stays where it is and is removed with its task, and
/// the task knows of no other data folder.
#[cfg(windows)]
fn belongs_to_this_app() -> bool {
    komikdex_core::update::installed_by_setup() && std::env::var_os("KDX_DATA_DIR").is_none()
}

/// Follows the plan on a thread of its own, as Windows may take a moment.
pub struct Follower {
    orders: Option<Sender<Wanted>>,
    thread: Option<JoinHandle<()>>,
    last: Option<Wanted>,
}

impl Follower {
    pub fn new(
        follow: impl Fn(Wanted) -> Registered + Send + 'static,
        done: impl Fn(Registered) + Send + 'static,
    ) -> Self {
        let (orders, inbox): (Sender<Wanted>, Receiver<Wanted>) = channel();
        let thread = std::thread::spawn(move || {
            while let Ok(first) = inbox.recv() {
                // Only the newest matters.
                done(follow(inbox.try_iter().last().unwrap_or(first)));
            }
        });
        Self {
            orders: Some(orders),
            thread: Some(thread),
            last: None,
        }
    }

    pub fn want(&mut self, wanted: Wanted) {
        if self.last != Some(wanted)
            && let Some(orders) = &self.orders
        {
            let _ = orders.send(wanted);
            self.last = Some(wanted);
        }
    }
}

/// Finishes the last change, which nobody would make otherwise.
impl Drop for Follower {
    fn drop(&mut self) {
        self.orders = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The task as XML, which takes any path as it is: nothing here goes through a
/// command line. Each hour of the day it asks again, for a computer that was off
/// and for backups that failed.
#[cfg(any(windows, test))]
fn definition(exe: &str, sid: &str, (hour, minute): (u8, u8)) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Menyimpan cadangan chapter KomikDex sesuai jadwal. Diatur di halaman Cadangan.</Description>
  </RegistrationInfo>
  <Triggers>
    <CalendarTrigger>
      <Repetition>
        <Interval>PT1H</Interval>
        <Duration>P1D</Duration>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2026-01-01T{hour:02}:{minute:02}:00</StartBoundary>
      <Enabled>true</Enabled>
      <ScheduleByDay>
        <DaysInterval>1</DaysInterval>
      </ScheduleByDay>
    </CalendarTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT72H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{}</Command>
      <Arguments>{}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        escape(exe),
        crate::background::RUN,
    )
}

#[cfg(any(windows, test))]
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// As `schtasks` reads it: UTF-16 with its mark.
#[cfg(any(windows, test))]
fn encode(text: &str) -> Vec<u8> {
    let units = std::iter::once(0xfeff).chain(text.encode_utf16());
    units.flat_map(u16::to_le_bytes).collect()
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken,
    };

    use super::{Wanted, definition, encode};

    pub fn follow_now(wanted: Wanted) -> io::Result<()> {
        let Some(time) = wanted else {
            return remove_now();
        };
        let exe = std::env::current_exe()?;
        let exe = exe
            .to_str()
            .ok_or_else(|| io::Error::other("the path of the app is not Unicode"))?;
        let sid = sid()?;
        let folder = crate::startup::data_dir()
            .ok_or_else(|| io::Error::other("there is no data folder"))?;
        std::fs::create_dir_all(&folder)?;
        let file = folder.join(format!("tugas-{}.xml", std::process::id()));
        std::fs::write(&file, encode(&definition(exe, &sid, time)))?;
        let made = schtasks(&["/Create", "/F", "/TN", &name(&sid), "/XML"], Some(&file));
        let _ = std::fs::remove_file(&file);
        made
    }

    pub fn remove_now() -> io::Result<()> {
        let name = name(&sid()?);
        if schtasks(&["/Query", "/TN", &name], None).is_err() {
            // There is none.
            return Ok(());
        }
        schtasks(&["/Delete", "/F", "/TN", &name], None)
    }

    /// Names are shared by everyone on the computer.
    fn name(sid: &str) -> String {
        format!("KomikDex Cadangan Otomatis {sid}")
    }

    fn schtasks(args: &[&str], file: Option<&Path>) -> io::Result<()> {
        // By its full path, so that no other program of that name is run.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let program = PathBuf::from(root).join(r"System32\schtasks.exe");
        let output = Command::new(program)
            .args(args)
            .args(file)
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        Err(io::Error::other(format!(
            "schtasks {} failed ({}): {}",
            args[0],
            output.status,
            said.trim()
        )))
    }

    /// Who runs the app, such as `S-1-5-21-…-1001`.
    fn sid() -> io::Result<String> {
        struct Token(HANDLE);
        impl Drop for Token {
            fn drop(&mut self) {
                // SAFETY: opened below and closed only here.
                unsafe { CloseHandle(self.0) };
            }
        }

        let mut token = Token(std::ptr::null_mut());
        // SAFETY: the handle of this process is always valid, and `token` is writable.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Aligned for the struct that comes first; a SID has at most 68 bytes.
        let mut buffer = [0u64; 32];
        let mut length = 0;
        // SAFETY: `buffer` is writable for the size given.
        let read = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &mut length,
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut text = std::ptr::null_mut();
        // SAFETY: the call above put a TOKEN_USER there, whose SID lies in `buffer`.
        let converted = unsafe {
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            ConvertSidToStringSidW(user.User.Sid, &mut text)
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success `text` ends in a zero, and is ours to free.
        unsafe {
            let length = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            Ok(sid)
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_sid_is_that_of_a_person() {
            assert!(super::sid().unwrap().starts_with("S-1-5-"));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn any_path_becomes_the_command_as_it_is() {
        let exe = r"C:\Users\Siti & O'Neil <é 漫画>\100% komik\komikdex-desktop.exe";
        let xml = definition(exe, "S-1-5-21-1", (7, 5));
        assert!(xml.contains(
            r"<Command>C:\Users\Siti &amp; O&apos;Neil &lt;é 漫画&gt;\100% komik\komikdex-desktop.exe</Command>"
        ));
        assert!(xml.contains("<Arguments>--cadangkan-otomatis</Arguments>"));
        assert!(xml.contains("T07:05:00</StartBoundary>"));
        assert_eq!(escape("\"a\""), "&quot;a&quot;");
    }

    #[test]
    fn it_needs_no_password_and_no_administrator() {
        let xml = definition("a", "S-1-5-21-1", (20, 0));
        for part in [
            "<UserId>S-1-5-21-1</UserId>",
            "<LogonType>InteractiveToken</LogonType>",
            "<RunLevel>LeastPrivilege</RunLevel>",
            "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "<StartWhenAvailable>true</StartWhenAvailable>",
        ] {
            assert!(xml.contains(part), "{part}");
        }
    }

    #[test]
    fn the_file_is_utf_16_with_its_mark() {
        assert_eq!(encode("aé"), [0xff, 0xfe, b'a', 0, 0xe9, 0]);
    }

    #[test]
    fn a_time_only_while_there_is_a_schedule() {
        let mut plan = BackupPlan::default();
        assert_eq!(wanted(&plan), None);
        plan.every = Every::Week(3);
        assert_eq!(wanted(&plan), Some((20, 0)));
    }

    #[test]
    fn the_last_change_is_always_made() {
        let made: Arc<Mutex<Vec<Wanted>>> = Arc::default();
        let seen = made.clone();
        let mut follower = Follower::new(
            move |wanted| {
                std::thread::sleep(std::time::Duration::from_millis(20));
                seen.lock().unwrap().push(wanted);
                Registered::Yes
            },
            |_| {},
        );
        follower.want(Some((1, 0)));
        follower.want(Some((1, 0)));
        follower.want(None);
        follower.want(Some((2, 0)));
        drop(follower);
        let made = made.lock().unwrap();
        assert_eq!(made.last(), Some(&Some((2, 0))));
        assert!(made.len() <= 3, "{made:?}");
    }
}
