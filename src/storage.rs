use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use windows_sys::Win32::Storage::FileSystem::*;

pub fn disks() -> Vec<String> {
    let bits = unsafe { GetLogicalDrives() };
    (0..26)
        .filter(|i| bits & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .filter(|s| matches!(unsafe { GetDriveTypeW(wide(s).as_ptr()) }, 2 | 3))
        .collect()
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn space(s: &str) -> Option<(u64, u64)> {
    let (mut total, mut free) = (0, 0);
    (unsafe {
        GetDiskFreeSpaceExW(
            wide(s).as_ptr(),
            std::ptr::null_mut(),
            &mut total,
            &mut free,
        )
    } != 0)
        .then_some((total, free))
}
pub fn size(n: u64) -> String {
    let mut v = n as f64;
    for unit in ["Б", "КиБ", "МиБ", "ГиБ", "ТиБ", "ПиБ"] {
        if v < 1024. {
            return format!("{v:.1} {unit}");
        }
        v /= 1024.;
    }
    format!("{n} Б")
}
pub const GROUPS: [&str; 10] = [
    "Фото и графика",
    "Видео",
    "Музыка",
    "Документы",
    "Программы",
    "Архивы и образы",
    "Данные",
    "Windows",
    "Код и текст",
    "Прочее",
];
fn group(p: &Path) -> usize {
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "heic" | "webp" | "gif" | "psd" | "raw" | "bmp" | "tiff"
        | "avif" | "svg" | "dng" | "cr2" | "nef" => 0,
        "mp4" | "avi" | "mkv" | "mov" | "webm" | "wmv" | "flv" | "m4v" | "mts" | "m2ts" => 1,
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "opus" | "wma" => 2,
        "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" | "pdf" | "epub" | "rtf" | "odt"
        | "csv" => 3,
        "zip" | "7z" | "gz" | "xz" | "rar" | "iso" | "tar" | "vhd" | "vhdx" => 5,
        "db" | "sqlite" | "sqlite3" | "dat" | "bak" | "pst" | "ost" | "log" | "cache" => 6,
        "sys" | "dmp" => 7,
        _ => {
            let dir = p
                .components()
                .nth(1)
                .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if dir == "windows" {
                7
            } else if matches!(
                dir.as_str(),
                "program files" | "program files (x86)" | "games"
            ) || matches!(
                ext.as_str(),
                "exe" | "dll" | "msi" | "msix" | "pak" | "bin" | "com" | "jar"
            ) {
                4
            } else if matches!(
                ext.as_str(),
                "txt"
                    | "md"
                    | "rs"
                    | "ts"
                    | "py"
                    | "js"
                    | "css"
                    | "html"
                    | "cpp"
                    | "h"
                    | "json"
                    | "xml"
                    | "cs"
                    | "toml"
            ) {
                8
            } else if dir == "programdata"
                || p.components()
                    .nth(3)
                    .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case("AppData"))
            {
                6
            } else {
                9
            }
        }
    }
}
#[derive(Default, Clone)]
pub struct Scan {
    pub sizes: [u64; 10],
    pub count: u64,
    pub missed: u64,
    pub large: BinaryHeap<Reverse<(u64, PathBuf)>>,
}
fn plain(m: &fs::Metadata) -> bool {
    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}
fn safe_tree(p: &Path) -> bool {
    p.is_absolute()
        && p.ancestors()
            .all(|d| fs::symlink_metadata(d).is_ok_and(|m| m.is_dir() && plain(&m)))
}
use std::sync::{
    Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
impl Scan {
    fn largest(&mut self, len: u64, p: PathBuf) {
        if self.large.len() < 20 || self.large.peek().is_some_and(|Reverse((n, _))| len > *n) {
            self.large.push(Reverse((len, p)));
            if self.large.len() > 20 {
                self.large.pop();
            }
        }
    }
    fn merge(&mut self, other: Scan) {
        self.count += other.count;
        self.missed += other.missed;
        for (a, b) in self.sizes.iter_mut().zip(other.sizes) {
            *a += b
        }
        for Reverse((len, p)) in other.large {
            self.largest(len, p)
        }
    }
}
struct Work {
    dirs: Vec<PathBuf>,
    active: usize,
    total: Scan,
}
fn directory(dir: &Path, stop: &AtomicBool) -> (Scan, Vec<PathBuf>) {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE};
    let mut s = Scan::default();
    let mut dirs = Vec::new();
    let search = dir.join("*");
    let q: Vec<_> = r"\\?\"
        .encode_utf16()
        .chain(search.as_os_str().encode_wide())
        .chain([0])
        .collect();
    let mut item: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            q.as_ptr(),
            FindExInfoBasic,
            (&mut item as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        s.missed = 1;
        return (s, dirs);
    }
    loop {
        let name = &item.cFileName[..item
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(item.cFileName.len())];
        if item.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            s.missed += 1
        } else if name != [46] && name != [46, 46] {
            let path = dir.join(std::ffi::OsString::from_wide(name));
            if item.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                dirs.push(path)
            } else {
                let len = ((item.nFileSizeHigh as u64) << 32) | item.nFileSizeLow as u64;
                s.count += 1;
                s.sizes[group(&path)] += len;
                s.largest(len, path);
            }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if unsafe { FindNextFileW(handle, &mut item) } == 0 {
            if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
                s.missed += 1
            }
            break;
        }
    }
    unsafe { FindClose(handle) };
    (s, dirs)
}
pub fn scan(root: &Path, mut progress: impl FnMut(&Scan) -> bool) -> Scan {
    use std::{thread, time::Duration};
    if !safe_tree(root) {
        return Scan {
            missed: 1,
            ..Default::default()
        };
    }
    let lock = Mutex::new(Work {
        dirs: vec![root.to_owned()],
        active: 0,
        total: Scan::default(),
    });
    let available = Condvar::new();
    let finished = Condvar::new();
    let stop = AtomicBool::new(false);
    let workers = thread::available_parallelism()
        .map_or(4, usize::from)
        .saturating_mul(2)
        .clamp(6, 24);
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let dir = {
                        let mut q = lock.lock().unwrap();
                        while q.dirs.is_empty() && q.active > 0 && !stop.load(Ordering::Relaxed) {
                            q = available.wait(q).unwrap()
                        }
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let Some(dir) = q.dirs.pop() else { return };
                        q.active += 1;
                        dir
                    };
                    let (s, children) = directory(&dir, &stop);
                    let mut q = lock.lock().unwrap();
                    q.active -= 1;
                    q.total.merge(s);
                    let count = children.len();
                    q.dirs.extend(children);
                    if q.dirs.is_empty() && q.active == 0 {
                        available.notify_all();
                        finished.notify_one();
                        return;
                    }
                    if count > 1 && q.active + 1 < workers {
                        available.notify_all()
                    }
                }
            });
        }
        loop {
            let q = lock.lock().unwrap();
            let (q, _) = finished
                .wait_timeout_while(q, Duration::from_millis(120), |q| {
                    q.active > 0 || !q.dirs.is_empty()
                })
                .unwrap();
            if q.active == 0 && q.dirs.is_empty() {
                break;
            }
            let snapshot = q.total.clone();
            drop(q);
            if !progress(&snapshot) {
                let _q = lock.lock().unwrap();
                stop.store(true, Ordering::Relaxed);
                available.notify_all();
                break;
            }
        }
    });
    lock.into_inner().unwrap().total
}
pub const TARGETS: [&str; 4] = ["Temp Windows", "%TEMP%", "Recent", "Prefetch"];
pub fn roots() -> [PathBuf; 4] {
    let win = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_default();
    let app = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_default();
    [
        win.join("Temp"),
        std::env::temp_dir(),
        app.join(r"Microsoft\Windows\Recent"),
        win.join("Prefetch"),
    ]
}
#[derive(Debug)]
pub struct Candidate {
    pub path: PathBuf,
    size: u64,
    time: u64,
    created: u64,
}
#[derive(Default)]
pub struct Batch {
    pub files: Vec<Candidate>,
    pub bytes: u64,
    pub total: u64,
    pub missed: u64,
}
fn eligible(id: usize, path: &Path, m: &fs::Metadata) -> bool {
    if !plain(m) || !m.is_file() || m.permissions().readonly() {
        return false;
    }
    let ext = path.extension().unwrap_or_default();
    match id {
        0 | 1 => {
            ["tmp", "temp"].iter().any(|e| ext.eq_ignore_ascii_case(e))
                && [m.modified()].into_iter().all(|v| {
                    v.is_ok_and(|t| {
                        SystemTime::now()
                            .duration_since(t)
                            .is_ok_and(|age| age >= Duration::from_secs(604800))
                    })
                })
        }
        2 => ext.eq_ignore_ascii_case("lnk"),
        3 => ext.eq_ignore_ascii_case("pf"),
        _ => false,
    }
}
#[cfg(test)]
pub fn preview(id: usize, dir: &Path) -> Batch {
    collect(id, dir, false)
}
pub fn collect(id: usize, dir: &Path, full: bool) -> Batch {
    let mut b = Batch::default();
    if !safe_tree(dir)
        || dir.parent().is_none()
        || (id == 1
            && !dir.components().rev().take(2).any(|c| {
                ["Temp", "Tmp"]
                    .iter()
                    .any(|n| c.as_os_str().eq_ignore_ascii_case(n))
            }))
    {
        b.missed = 1;
        return b;
    }
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        if !fs::symlink_metadata(&d).is_ok_and(|m| plain(&m) && m.is_dir()) {
            b.missed += 1;
            continue;
        }
        let Ok(entries) = fs::read_dir(d) else {
            b.missed += 1;
            continue;
        };
        for e in entries {
            let Ok((p, m)) = e.and_then(|e| Ok((e.path(), e.metadata()?))) else {
                b.missed += 1;
                continue;
            };
            if !plain(&m) {
                continue;
            }
            if m.is_dir() {
                if id < 2 && full {
                    stack.push(p)
                }
                continue;
            }
            if id < 2 {
                b.total += m.len()
            }
            if eligible(id, &p, &m)
                || (full && id < 2 && m.is_file() && !m.permissions().readonly())
            {
                b.bytes += m.len();
                b.files.push(Candidate {
                    path: p,
                    size: m.len(),
                    time: m.last_write_time(),
                    created: m.creation_time(),
                });
            }
        }
    }
    b
}
fn delete_candidate(id: usize, root: &Path, f: &Candidate, full: bool) -> std::io::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    let fail = || std::io::Error::other("Файл пропущен");
    if id >= 2
        || !f.path.starts_with(root)
        || (!full && f.path.parent() != Some(root))
        || !f.path.parent().is_some_and(safe_tree)
    {
        return Err(fail());
    }
    let file = fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&f.path)?;
    let m = file.metadata()?;
    if !plain(&m)
        || !m.is_file()
        || m.permissions().readonly()
        || (!full && !eligible(id, &f.path, &m))
        || m.len() != f.size
        || m.last_write_time() != f.time
        || m.creation_time() != f.created
    {
        return Err(fail());
    }
    let h = file.as_raw_handle();
    let mut path = vec![0u16; 32768];
    let n =
        unsafe { GetFinalPathNameByHandleW(h, path.as_mut_ptr(), path.len() as u32, 0) } as usize;
    if n == 0
        || n >= path.len()
        || String::from_utf16(&path[..n]).map_err(|_| fail())?
            != format!(r"\\?\{}", f.path.display())
    {
        return Err(fail());
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 || info.nNumberOfLinks != 1 {
        return Err(fail());
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    if unsafe {
        SetFileInformationByHandle(
            h,
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
pub fn erase(id: usize, b: &Batch) -> (usize, u64) {
    let mut count = 0;
    let mut bytes = 0;
    if id < 2 {
        let root = &roots()[id];
        for f in &b.files {
            if delete_candidate(id, root, f, true).is_ok() {
                count += 1;
                bytes += f.size
            }
        }
    }
    (count, bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parallel_totals() {
        let root = std::env::temp_dir().join(format!("everhub-scan-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for i in 1..=64 {
            let d = root.join(format!("Каталог {i}"));
            fs::create_dir(&d).unwrap();
            fs::write(d.join("test.JPG"), vec![1; i]).unwrap();
        }
        let s = scan(&root, |_| true);
        assert_eq!(s.count, 64);
        assert_eq!(s.missed, 0);
        assert_eq!(s.sizes[0], 2080);
        assert_eq!(s.large.len(), 20);
        assert_eq!(s.large.peek().unwrap().0.0, 45);
        for i in 1..=64 {
            let d = root.join(format!("Каталог {i}"));
            fs::remove_file(d.join("test.JPG")).unwrap();
            fs::remove_dir(d).unwrap();
        }
        fs::remove_dir(root).unwrap()
    }
    #[test]
    fn storage_and_cleanup() {
        let d = std::env::temp_dir().join(format!("everhub-check-{}", std::process::id()));
        fs::create_dir(&d).unwrap();
        let p = d.join("test.tmp");
        let q = d.join("test.MP4");
        let l = d.join("test.lnk");
        fs::write(&p, "a").unwrap();
        fs::write(&q, "abc").unwrap();
        fs::write(&l, "link").unwrap();
        let s = scan(&d, |_| true);
        assert_eq!(s.sizes[1], 3);
        assert_eq!(s.count, 3);
        assert_eq!(preview(0, &d).bytes, 0);
        let full = collect(0, &d, true);
        assert_eq!(full.total, 8);
        assert_eq!(full.files.len(), 3);
        let old = || {
            for file in [&p, &q, &l] {
                fs::File::options()
                    .write(true)
                    .open(file)
                    .unwrap()
                    .set_modified(SystemTime::now() - Duration::from_secs(700000))
                    .unwrap()
            }
        };
        old();
        let sub = d.join("nested");
        fs::create_dir(&sub).unwrap();
        let other = sub.join("other.tmp");
        fs::hard_link(&p, &other).unwrap();
        let b = preview(0, &d);
        assert_eq!(b.bytes, 1);
        assert!(delete_candidate(0, &d, &b.files[0], false).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"a");
        fs::remove_file(other).unwrap();
        fs::remove_dir(sub).unwrap();
        fs::write(&p, "changed").unwrap();
        assert!(delete_candidate(0, &d, &b.files[0], false).is_err());
        old();
        let b = preview(0, &d);
        let f = &b.files[0];
        assert!(delete_candidate(2, &d, f, false).is_err());
        assert!(delete_candidate(0, d.parent().unwrap(), f, false).is_err());
        let locked = fs::File::open(&p).unwrap();
        assert!(delete_candidate(0, &d, f, false).is_err());
        drop(locked);
        delete_candidate(0, &d, f, false).unwrap();
        assert!(!p.exists());
        assert!(q.exists() && l.exists());
        fs::remove_file(q).unwrap();
        fs::remove_file(l).unwrap();
        fs::remove_dir(d).unwrap()
    }
}
