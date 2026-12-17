use crate::{
    core::{Config, Result, destination},
    system,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND},
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook},
        WindowsAndMessaging::*,
    },
};
static ENABLED: AtomicBool = AtomicBool::new(true);
#[cfg(test)]
#[test]
fn respects_folder_and_collisions() {
    let root = std::env::temp_dir().join(format!("ever-save-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let mut c = Config::initial(root.clone());
    let addr = format!("Адрес: {}", root.display());
    assert!(suggestion(&c, &addr, "image.png").is_none());
    c.enabled = true;
    for bad in [
        "..\\bad.png",
        "C:\\bad.png",
        "foo.part",
        "unknown.xyz",
        "x:stream.png",
    ] {
        assert!(suggestion(&c, &addr, bad).is_none());
    }
    assert!(suggestion(&c, "Address: C:\\Somewhere", "image.png").is_none());
    let dest = root.join("Изображения/image.png");
    assert_eq!(suggestion(&c, &addr, "image.png"), Some(dest.clone()));
    fs::write(&dest, "first").unwrap();
    assert_eq!(
        suggestion(&c, &addr, "image.png"),
        Some(root.join("Изображения/image (1).png"))
    );
    assert_eq!(fs::read(&dest).unwrap(), b"first");
    assert_eq!(
        choose(&c, &addr, "image (1).png", |p| !p
            .ends_with("image (1).png")),
        Some(root.join("Изображения/image (2).png"))
    );
    let windows = 100..105;
    for window in windows.clone() {
        DIALOGS.lock().unwrap().push(Dialog {
            window,
            pid: 1,
            path: None,
        });
    }
    let mut paths = std::thread::scope(|scope| {
        let config = &c;
        let address = &addr;
        let jobs: Vec<_> = windows
            .map(|window| {
                scope.spawn(move || {
                    choose(config, address, "same.png", |p| reserve(window, 1, p)).unwrap()
                })
            })
            .collect();
        jobs.into_iter()
            .map(|j| j.join().unwrap())
            .collect::<Vec<_>>()
    });
    paths.sort();
    paths.dedup();
    assert_eq!(paths.len(), 5);
    DIALOGS.lock().unwrap().clear();
    fs::remove_dir_all(root).unwrap();
}
static EVENTS: OnceLock<mpsc::Sender<(usize, u32)>> = OnceLock::new();
struct Dialog {
    window: usize,
    pid: u32,
    path: Option<String>,
}
static DIALOGS: Mutex<Vec<Dialog>> = Mutex::new(Vec::new());

fn reserve(window: usize, pid: u32, path: &Path) -> bool {
    let key = path.to_string_lossy().to_lowercase();
    let Ok(mut dialogs) = DIALOGS.lock() else {
        return false;
    };
    if dialogs.iter().any(|d| d.path.as_ref() == Some(&key)) {
        return false;
    }
    let Some(slot) = dialogs
        .iter_mut()
        .find(|d| d.window == window && d.pid == pid)
    else {
        return false;
    };
    slot.path = Some(key);
    true
}
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}
pub fn toggle() -> Result<()> {
    let flag = system::data().join("no-suggestions");
    if enabled() {
        fs::write(flag, [])?
    } else {
        fs::remove_file(flag)?
    }
    ENABLED.store(!enabled(), Ordering::Release);
    Ok(())
}
fn class(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(h, buf.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&buf[..len as usize])
}
fn text(h: HWND) -> String {
    let mut buf = [0u16; 1024];
    let mut len = 0;
    if h.is_null()
        || unsafe {
            SendMessageTimeoutW(
                h,
                WM_GETTEXT,
                buf.len(),
                buf.as_mut_ptr() as isize,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                1500,
                &mut len,
            )
        } == 0
        || len >= buf.len() - 1
    {
        return String::new();
    }
    String::from_utf16(&buf[..len]).unwrap_or_default()
}
fn owner(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(h, &mut pid);
    }
    pid
}
fn browser(pid: u32) -> bool {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 {
            return false;
        }
    }
    let exe = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
    matches!(
        Path::new(&exe).file_name().and_then(|n| n.to_str()),
        Some("zen.exe" | "firefox.exe" | "chrome.exe" | "comet.exe" | "browser.exe")
    )
}
#[derive(Default)]
struct Fields {
    edit: usize,
    address: usize,
    save: usize,
}
unsafe extern "system" fn inspect(h: HWND, context: isize) -> i32 {
    if unsafe { IsWindowVisible(h) } == 0 {
        return 1;
    }
    let fields = unsafe { &mut *(context as *mut Fields) };
    let id = unsafe { GetDlgCtrlID(h) };
    match (id, class(h).as_str()) {
        (1001, "Edit") if class(unsafe { GetParent(h) }) == "ComboBox" => fields.edit = h as usize,
        (1001, "ToolbarWindow32") => fields.address = h as usize,
        (1, "Button") => fields.save = h as usize,
        _ => {}
    }
    1
}
#[cfg(test)]
fn suggestion(config: &Config, address: &str, name: &str) -> Option<PathBuf> {
    choose(config, address, name, |_| true)
}
fn choose(
    config: &Config,
    address: &str,
    name: &str,
    accept: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let file = Path::new(name);
    if !config.enabled
        || !config.root.is_absolute()
        || !config.root.is_dir()
        || name.trim() != name
        || name.ends_with('.')
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        || file.file_name()?.to_str()? != name
    {
        return None;
    }
    let folder = config.target(file)?;
    let address = address.split_once(": ").map_or(address, |(_, v)| v).trim();
    let eq = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
            == address.trim_end_matches('\\').to_lowercase()
    };
    if !eq(&config.root)
        && !config
            .rules
            .iter()
            .any(|r| r.active && r.routes().any(|(_, d)| eq(&config.root.join(d))))
    {
        return None;
    }
    let dir = destination(&config.root, folder).ok()?;
    let stem = file.file_stem()?.to_str()?;
    let numbered = stem
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once(" ("))
        .and_then(|(base, digits)| Some((base, digits.parse::<u32>().ok()?)))
        .filter(|(base, n)| !base.is_empty() && *n < 10000);
    let (base, offset) = numbered.unwrap_or((stem, 0));
    for n in 0..10000 {
        let path = if n == 0 {
            dir.join(name)
        } else {
            dir.join(format!(
                "{base} ({}).{}",
                offset + n,
                file.extension()?.to_str()?
            ))
        };
        if !path.try_exists().ok()? && accept(&path) {
            return Some(path);
        }
    }
    None
}
fn handle(h: HWND, pid: u32) {
    if !enabled() {
        return;
    }
    let Ok(config) = system::load() else { return };
    if !config.enabled {
        return;
    }
    let started = std::time::Instant::now();
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(45));
        if started.elapsed() > Duration::from_secs(5) || owner(h) != pid || !enabled() {
            return;
        }
        let mut f = Fields::default();
        unsafe {
            EnumChildWindows(h, Some(inspect), &mut f as *mut _ as isize);
        }
        if f.edit == 0 || f.address == 0 || f.save == 0 {
            continue;
        }
        let caption = text(f.save as HWND).replace('&', "").to_lowercase();
        if caption.is_empty() {
            continue;
        }
        if !matches!(caption.as_str(), "сохранить" | "save") {
            return;
        }
        let addr = text(f.address as HWND);
        let field = f.edit as HWND;
        let name = text(field);
        if addr.is_empty() || name.is_empty() {
            continue;
        }
        std::thread::sleep(Duration::from_millis(140));
        if owner(h) != pid || !enabled() {
            return;
        }
        let Some(path) = choose(&config, &addr, &name, |p| reserve(h as usize, pid, p)) else {
            return;
        };
        let Some(full) = path.to_str() else { return };
        let wide = full.encode_utf16().chain([0]).collect::<Vec<_>>();
        for delay in [0, 120, 240] {
            std::thread::sleep(Duration::from_millis(delay));
            let current = text(field);
            let location = text(f.address as HWND);
            if current.is_empty() || location.is_empty() {
                continue;
            }
            if wide.len() > 260
                || started.elapsed() > Duration::from_secs(6)
                || owner(h) != pid
                || unsafe { IsWindowVisible(h) } == 0
                || owner(field) != pid
                || unsafe { GetAncestor(field, GA_ROOT) } != h
                || name != current
                || addr != location
                || !enabled()
            {
                return;
            }
            let mut ok = 0;
            unsafe {
                SendMessageTimeoutW(
                    field,
                    WM_SETTEXT,
                    0,
                    wide.as_ptr() as isize,
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    1500,
                    &mut ok,
                );
            }
            if ok != 0 {
                return;
            }
        }
        return;
    }
}
unsafe extern "system" fn shown(
    _: HWINEVENTHOOK,
    _: u32,
    h: HWND,
    obj: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if !enabled() || obj != 0 || child != 0 || h.is_null() || class(h) != "#32770" {
        return;
    }
    if let Some(tx) = EVENTS.get() {
        let _ = tx.send((h as usize, owner(h)));
    }
}
pub fn start() -> Result<()> {
    ENABLED.store(
        !system::data().join("no-suggestions").exists(),
        Ordering::Release,
    );
    let (tx, rx) = mpsc::channel();
    EVENTS.set(tx).map_err(|_| "Уже подключено")?;
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            std::ptr::null_mut(),
            Some(shown),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if hook.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    std::thread::spawn(move || {
        while let Ok((h, pid)) = rx.recv() {
            if !enabled() || owner(h as HWND) != pid || !browser(pid) {
                continue;
            }
            {
                let Ok(mut dialogs) = DIALOGS.lock() else {
                    break;
                };
                dialogs.retain(|d| {
                    owner(d.window as HWND) == d.pid
                        && unsafe { IsWindowVisible(d.window as HWND) } != 0
                });
                if dialogs.len() >= 32 || dialogs.iter().any(|d| d.window == h) {
                    continue;
                }
                dialogs.push(Dialog {
                    window: h,
                    pid,
                    path: None,
                });
            }
            let _ = std::thread::Builder::new().spawn(move || handle(h as HWND, pid));
        }
    });
    Ok(())
}
