//! What to tell someone who is not looking at the window.

use komikdex_core::engine::{LibraryJobKind, LibraryJobState, Snapshot};
use slint::winit_030::winit;

use crate::{library, view};

#[derive(Debug, Clone, PartialEq)]
pub struct News {
    pub title: String,
    pub text: String,
}

/// What ended between two states, if that is worth an interruption. What goes on
/// by itself, such as after a lost connection, is not.
pub fn between(before: &Snapshot, after: &Snapshot, now: i64) -> Option<News> {
    job(before, after).or_else(|| uploads(before, after, now))
}

fn uploads(before: &Snapshot, after: &Snapshot, now: i64) -> Option<News> {
    let worked = !before.paused && view::moving(before).next().is_some();
    if !worked || after.queue.is_empty() || view::moving(after).next().is_some() {
        return None;
    }
    let title = if view::needs_person(after) {
        "Unggahan berhenti"
    } else if view::any_unfinished(after) {
        return None;
    } else if view::failed(after) > 0 {
        "Ada unggahan yang gagal"
    } else {
        "Unggahan selesai"
    };
    Some(News {
        title: title.into(),
        text: view::overall(after, None, now),
    })
}

fn job(before: &Snapshot, after: &Snapshot) -> Option<News> {
    let ran = before.library.job.as_ref().is_some_and(library::running);
    let job = after.library.job.as_ref().filter(|_| ran)?;
    if job.state != LibraryJobState::Finished {
        return None;
    }
    let view = library::job_view(job, false, false, None);
    let of = match job.kind {
        LibraryJobKind::Backup => "Cadangan",
        LibraryJobKind::Check => "Pemeriksaan",
        LibraryJobKind::Repair => "Pemulihan",
        LibraryJobKind::Optimize => "Optimasi",
    };
    let (title, text) = if view.failed.is_empty() {
        (format!("{of} selesai"), view.title.to_string())
    } else {
        (
            format!("{of} selesai, tapi ada yang gagal"),
            format!("{} {}.", view.title, view.failed),
        )
    };
    Some(News { title, text })
}

/// Shows it beside the clock; a click brings `window` back. Elsewhere than on
/// Windows only the window asks for attention.
pub fn tell(news: News, window: &winit::window::Window) {
    #[cfg(windows)]
    {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = window.window_handle().map(|handle| handle.as_raw());
        if let Ok(RawWindowHandle::Win32(handle)) = handle {
            let main = handle.hwnd.get();
            std::thread::spawn(move || balloon::show(&news, main));
        }
    }
    #[cfg(not(windows))]
    let _ = (news, window);
}

/// Windows shows the balloon of an icon in the notification area as one of its
/// notifications, without the app having to be registered for them. The icon is
/// there only as long as the balloon.
#[cfg(windows)]
mod balloon {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_LARGE_ICON, NIIF_USER, NIM_ADD, NIM_DELETE,
        NIM_MODIFY, NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        HWND_MESSAGE, IsIconic, LoadIconW, MSG, PostQuitMessage, RegisterClassW, SW_RESTORE,
        SetForegroundWindow, SetTimer, ShowWindow, WM_APP, WM_TIMER, WNDCLASSW,
    };

    use super::News;

    const FROM_ICON: u32 = WM_APP + 1;
    /// Should Windows never say that the balloon is gone.
    const LONGEST: u32 = 30_000;
    const CLICKED: i32 = 1;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// Cut to what fits, with the zero at the end that is there already.
    fn fill(field: &mut [u16], text: &str) {
        let room = field.len() - 1;
        for (to, from) in field[..room].iter_mut().zip(text.encode_utf16()) {
            *to = from;
        }
    }

    unsafe extern "system" fn answer(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match (message, lparam as u32) {
            // SAFETY: only ends the loop of the thread that owns this window.
            (FROM_ICON, NIN_BALLOONUSERCLICK) => unsafe { PostQuitMessage(CLICKED) },
            (FROM_ICON, NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT) | (WM_TIMER, _) => {
                // SAFETY: as above.
                unsafe { PostQuitMessage(0) }
            }
            // SAFETY: the arguments are passed on as they came.
            _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
        0
    }

    pub fn show(news: &News, main: isize) {
        let class = wide("KomikDexDesktop.News");
        // SAFETY: every pointer is to memory that outlives its call, the structs are
        // plain data for which zero is valid, and the window is made, used and
        // destroyed on this thread. `main` is only passed to calls that check it.
        unsafe {
            let module = GetModuleHandleW(null());
            let mut kind: WNDCLASSW = std::mem::zeroed();
            kind.lpfnWndProc = Some(answer);
            kind.hInstance = module;
            kind.lpszClassName = class.as_ptr();
            // Fails from the second time on, when the class is there.
            RegisterClassW(&kind);
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                module,
                null(),
            );
            if window.is_null() {
                return;
            }
            let mut icon: NOTIFYICONDATAW = std::mem::zeroed();
            icon.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            icon.hWnd = window;
            icon.uID = 1;
            icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            icon.uCallbackMessage = FROM_ICON;
            // The first icon of the exe, by its number.
            icon.hIcon = LoadIconW(module, std::ptr::without_provenance(1));
            fill(&mut icon.szTip, "KomikDex");
            if Shell_NotifyIconW(NIM_ADD, &icon) != 0 {
                icon.uFlags = NIF_INFO;
                icon.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON;
                icon.hBalloonIcon = icon.hIcon;
                fill(&mut icon.szInfoTitle, &news.title);
                fill(&mut icon.szInfo, &news.text);
                Shell_NotifyIconW(NIM_MODIFY, &icon);
                SetTimer(window, 1, LONGEST, None);
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&message);
                }
                Shell_NotifyIconW(NIM_DELETE, &icon);
                if message.wParam as i32 == CLICKED {
                    let main = main as HWND;
                    if IsIconic(main) != 0 {
                        ShowWindow(main, SW_RESTORE);
                    }
                    SetForegroundWindow(main);
                }
            }
            DestroyWindow(window);
        }
    }
}

#[cfg(test)]
mod tests {
    use komikdex_core::engine::{
        Account, KOMIKDEX, LibraryFailure, LibraryJob, MangaRef, Queued, QueuedState, Site,
    };
    use komikdex_core::schedule::Publish;

    use super::*;

    fn chapter(id: u64, state: QueuedState) -> Queued {
        Queued {
            id,
            chapter: id,
            site: KOMIKDEX,
            folder: "/a".into(),
            manga: MangaRef {
                id: "a".into(),
                title: "A".into(),
            },
            number: id.to_string(),
            title: String::new(),
            group: String::new(),
            pages: 3,
            state,
            publish: Publish::Now,
            late: false,
            exists: false,
        }
    }

    fn failed() -> QueuedState {
        QueuedState::Failed {
            message: "x".into(),
            pages: Vec::new(),
            can_retry: true,
        }
    }

    fn with(states: Vec<QueuedState>) -> Snapshot {
        let account = Account::SignedIn { name: "a".into() };
        Snapshot {
            sites: vec![Site {
                account,
                ..Site::komikdex()
            }],
            queue: (1..).zip(states).map(|(id, s)| chapter(id, s)).collect(),
            ..Default::default()
        }
    }

    fn told(before: &Snapshot, after: &Snapshot) -> Option<(String, String)> {
        between(before, after, 0).map(|news| (news.title, news.text))
    }

    #[test]
    fn the_end_of_the_queue_is_told_once() {
        let working = with(vec![QueuedState::Done, QueuedState::Finishing]);
        let done = with(vec![QueuedState::Done, QueuedState::Done]);
        let news = told(&working, &done).unwrap();
        assert_eq!(news.0, "Unggahan selesai");
        assert_eq!(news.1, "Semua sudah tayang");
        assert_eq!(told(&done, &done), None);
        assert_eq!(told(&working, &working), None);
        let news = told(&working, &with(vec![QueuedState::Done, failed()])).unwrap();
        assert_eq!(news.0, "Ada unggahan yang gagal");
        assert_eq!(news.1, "1 chapter gagal");
        // One failure does not stop the others.
        let goes_on = with(vec![failed(), QueuedState::Waiting]);
        assert_eq!(told(&working, &goes_on), None);
        // Everything was removed from the list.
        assert_eq!(told(&working, &with(Vec::new())), None);
    }

    #[test]
    fn only_a_stop_that_needs_someone_is_told() {
        let working = with(vec![QueuedState::Waiting]);
        let mut stopped = working.clone();
        stopped.sites[0].account = Account::SignedOut { reason: None };
        let news = told(&working, &stopped).unwrap();
        assert_eq!(news.0, "Unggahan berhenti");
        assert!(news.1.contains("Masuk dulu"), "{}", news.1);
        let mut offline = working.clone();
        offline.sites[0].offline = true;
        offline.sites.push(Site {
            id: 1,
            ..offline.sites[0].clone()
        });
        assert_eq!(told(&working, &offline), None);
    }

    #[test]
    fn a_finished_job_is_told_but_a_stopped_one_not() {
        let job = |state, failures| {
            let mut snapshot = with(Vec::new());
            snapshot.library.job = Some(LibraryJob {
                kind: LibraryJobKind::Backup,
                sites: vec![KOMIKDEX],
                state,
                chapters_done: 3,
                chapters_total: 3,
                current: String::new(),
                pages_done: 0,
                pages_total: 0,
                bytes: 0,
                steps: Default::default(),
                failures,
            });
            snapshot
        };
        let running = job(LibraryJobState::Running, Vec::new());
        let news = told(&running, &job(LibraryJobState::Finished, Vec::new())).unwrap();
        assert_eq!(news.0, "Cadangan selesai");
        assert_eq!(news.1, "Selesai. 3 chapter tersimpan.");
        let failure = LibraryFailure {
            site: false,
            chapter: "A chapter 1".into(),
            message: "x".into(),
        };
        let news = told(&running, &job(LibraryJobState::Finished, vec![failure])).unwrap();
        assert_eq!(news.0, "Cadangan selesai, tapi ada yang gagal");
        assert!(news.1.ends_with("1 chapter gagal."), "{}", news.1);
        assert_eq!(
            told(&running, &job(LibraryJobState::Stopped, Vec::new())),
            None
        );
    }
}
