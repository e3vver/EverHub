use chrono::Utc;
use rusqlite::{Connection, params};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{OnceLock, mpsc},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND},
    Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook},
        WindowsAndMessaging::*,
    },
};

static WAKE: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
unsafe extern "system" fn changed(
    _: HWINEVENTHOOK,
    _: u32,
    h: HWND,
    obj: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if obj == 0 && child == 0 && !h.is_null() && unsafe { GetAncestor(h, GA_ROOT) } == h {
        if let Some(tx) = WAKE.get() {
            let _ = tx.try_send(());
        }
    }
}
fn user(process: HANDLE) -> Option<Box<[usize; 128]>> {
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut data = Box::new([0usize; 128]);
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            data.as_mut_ptr().cast(),
            std::mem::size_of_val(&*data) as u32,
            &mut len,
        );
        CloseHandle(token);
        (ok != 0).then_some(data)
    }
}
unsafe extern "system" fn visible(h: HWND, ptr: isize) -> i32 {
    unsafe {
        if IsWindowVisible(h) != 0
            && GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
            && GetWindowTextLengthW(h) > 0
        {
            let mut pid = 0;
            GetWindowThreadProcessId(h, &mut pid);
            if pid != std::process::id() {
                (*(ptr as *mut BTreeSet<u32>)).insert(pid);
            }
        }
    }
    1
}
fn snapshot() -> Option<String> {
    let mine = user(unsafe { GetCurrentProcess() })?;
    let windows = std::env::var("SystemRoot").ok()?.to_lowercase();
    let mut ids = BTreeSet::<u32>::new();
    if unsafe { EnumWindows(Some(visible), &mut ids as *mut _ as isize) } == 0 {
        return None;
    }
    let mut names = BTreeSet::new();
    for pid in ids {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                continue;
            }
            let owner = user(h);
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(h);
            let Some(other) = owner else { continue };
            let sid = |p: *const usize| (*p.cast::<TOKEN_USER>()).User.Sid;
            if ok == 0 || EqualSid(sid(mine.as_ptr()), sid(other.as_ptr())) == 0 {
                continue;
            }
            let exe = String::from_utf16_lossy(&buf[..len as usize]);
            if Path::new(&exe.to_lowercase()).starts_with(&windows) {
                continue;
            }
            if let Some(name) = Path::new(&exe).file_stem().and_then(|s| s.to_str()) {
                let lower = name.to_lowercase();
                if matches!(
                    lower.as_str(),
                    "explorer"
                        | "applicationframehost"
                        | "shellexperiencehost"
                        | "searchhost"
                        | "startmenuexperiencehost"
                        | "textinputhost"
                        | "systemsettings"
                        | "runtimebroker"
                        | "widgets"
                        | "msedgewebview2"
                        | "dwm"
                        | "taskhostw"
                        | "lockapp"
                        | "svchost"
                ) {
                    continue;
                }
                names.insert(
                    match lower.as_str() {
                        "steam" => "Steam",
                        "discord" => "Discord",
                        "chrome" => "Chrome",
                        "firefox" => "Firefox",
                        "zen" => "Zen",
                        "comet" => "Comet",
                        _ => name,
                    }
                    .to_owned(),
                );
            }
        }
    }
    Some(names.into_iter().collect::<Vec<_>>().join(", "))
}
fn path() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
        .join("EverHub")
        .join("activity.sqlite")
}
fn collect(rx: mpsc::Receiver<()>) -> crate::core::Result<()> {
    let file = path();
    std::fs::create_dir_all(file.parent().unwrap())?;
    let db = Connection::open(file)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS apps(at INTEGER PRIMARY KEY,names TEXT NOT NULL)",
    )?;
    let mut last = 0;
    loop {
        let now = Utc::now().timestamp_millis();
        if now - last >= 60000 {
            db.execute("DELETE FROM apps WHERE at < ?", [now - 172800000])?;
            last = now;
        }
        if let Some(names) = snapshot() {
            db.execute(
                "INSERT OR REPLACE INTO apps VALUES(?,?)",
                params![now, names],
            )?;
        }
        match rx.recv_timeout(Duration::from_secs(30)) {
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(()) => {
                std::thread::sleep(Duration::from_millis(150));
                let _ = rx.try_recv();
            }
            _ => {}
        }
    }
    Ok(())
}
pub fn start() {
    let (tx, rx) = mpsc::sync_channel(1);
    let _ = WAKE.set(tx);
    unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_HIDE,
            std::ptr::null_mut(),
            Some(changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
    }
    std::thread::spawn(move || {
        let _ = collect(rx);
    });
}
pub fn history() -> rusqlite::Result<std::collections::BTreeMap<i64, String>> {
    let db = Connection::open_with_flags(path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = db.prepare("SELECT at,names FROM apps WHERE at>=?")?;
    stmt.query_map([Utc::now().timestamp_millis() - 172800000], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?
    .collect()
}
