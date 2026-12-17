use crate::core::{Config, Result};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::os::windows::io::AsRawHandle;
use std::{
    collections::{HashMap, HashSet},
    fs,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use url::Url;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FileDispositionInfo, GetFileInformationByHandle,
    SetFileInformationByHandle,
};

fn info(file: &fs::File) -> std::io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut result = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut result) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(result)
}
fn identity(meta: &BY_HANDLE_FILE_INFORMATION) -> [u32; 3] {
    [
        meta.dwVolumeSerialNumber,
        meta.nFileIndexHigh,
        meta.nFileIndexLow,
    ]
}
fn attr(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}
pub fn linked(path: &Path) -> bool {
    attr(path)
        .and_then(|f| info(&f))
        .is_ok_and(|m| m.nNumberOfLinks > 1)
}
#[cfg(test)]
#[path = "browser_tests.rs"]
mod tests;

static WAKE: OnceLock<mpsc::Sender<()>> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(true);
static LAST_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
pub fn report_error(error: String) {
    *LAST_ERROR.lock().unwrap() = Some(error);
    wake();
}
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}
pub fn toggle() -> Result<()> {
    let flag = local().join("paused");
    if enabled() {
        fs::write(&flag, [])?
    } else {
        fs::remove_file(flag)?
    }
    ENABLED.store(!enabled(), Ordering::Release);
    wake();
    Ok(())
}
fn wake() {
    if let Some(tx) = WAKE.get() {
        let _ = tx.send(());
    }
}
fn queue() -> Result<Connection> {
    let db = Connection::open(local().join("queue.sqlite"))?;
    db.busy_timeout(Duration::from_secs(3))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS jobs(id INTEGER PRIMARY KEY AUTOINCREMENT, data TEXT NOT NULL, mask INTEGER NOT NULL DEFAULT 31)")?;
    Ok(db)
}
fn enqueue(changes: &[Change]) -> Result<()> {
    let mut db = queue()?;
    let tx = db.transaction()?;
    for change in changes {
        tx.execute(
            "INSERT INTO jobs(data) VALUES(?)",
            [serde_json::to_string(change)?],
        )?;
    }
    tx.commit()?;
    wake();
    Ok(())
}
pub fn record(src: &Path, dst: &Path) -> Result<()> {
    if WAKE.get().is_some() && enabled() {
        let mut change = Change::new(src, dst)?;
        change.observed = true;
        enqueue(&[change])?;
    }
    Ok(())
}
pub fn scan(config: &Config) -> Result<()> {
    if !enabled() {
        return Err("Сначала включи обновление истории".into());
    }
    enqueue(&existing(config)?)
}

fn migrate(db: &Connection) -> Result<Vec<PathBuf>> {
    let mut stmt = db.prepare("SELECT id,data FROM jobs ORDER BY id DESC")?;
    let mut paths = Vec::new();
    let mut updates = vec![];
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let mut c: Change = serde_json::from_str(&row.get::<_, String>(1)?)?;
        if c.link.is_some() {
            c.finish_link()?;
            c.observed = true;
            c.link = None;
            updates.push((row.get::<_, i64>(0)?, serde_json::to_string(&c)?));
        }
        if paths.len() < 100 && c.valid() && !paths.contains(&c.dst) {
            paths.push(c.dst)
        }
    }
    drop(rows);
    for (id, data) in updates {
        db.execute("UPDATE jobs SET data=? WHERE id=?", params![data, id])?;
    }
    Ok(paths)
}
pub fn pending_paths() -> Result<Vec<PathBuf>> {
    migrate(&queue()?)
}
fn process() -> Result<(String, bool)> {
    let db = queue()?;
    let open = running()?;
    let mut report = vec![];
    let mut retry = false;
    for (i, b) in BROWSERS.into_iter().enumerate() {
        if !enabled() {
            return Ok(("На паузе".into(), false));
        }
        let mask = 1i64 << i;
        let paths = profiles(b);
        let mut changes = vec![];
        let mut last = 0i64;
        {
            let mut stmt =
                db.prepare("SELECT id,data FROM jobs WHERE (mask & ?) != 0 ORDER BY id")?;
            let mut rows = stmt.query([mask])?;
            while let Some(row) = rows.next()? {
                last = row.get(0)?;
                changes.push(serde_json::from_str::<Change>(&row.get::<_, String>(1)?)?);
            }
        }
        let mut updated = 0;
        let mut failed = None;
        if !paths.is_empty() && !changes.is_empty() {
            if open.contains(b.exe) {
                report.push(format!("{} · история в очереди", b.name));
                retry = true;
                continue;
            }
            for path in &paths {
                match sync_profile(path, b, &changes, &local().join("Backups"), || {
                    enabled() && running().is_ok_and(|set| !set.contains(b.exe))
                }) {
                    Ok(n) => updated += n,
                    Err(e) => failed = Some(e.to_string()),
                }
            }
        }
        if let Some(err) = failed {
            retry = true;
            report.push(format!("{} · {err}", b.name));
            continue;
        }
        if last != 0 {
            db.execute(
                "UPDATE jobs SET mask=mask & ~?1 WHERE id<=?2 AND mask & ?1 != 0",
                params![mask, last],
            )?;
        }
        let status = if paths.is_empty() {
            "нет профиля".to_string()
        } else if updated > 0 {
            format!("обновлено {updated}")
        } else if last > 0 {
            "нет совпадений".to_string()
        } else {
            "готов".to_string()
        };
        report.push(format!("{} · {status}", b.name));
    }
    let mut stmt = db.prepare("SELECT id,data FROM jobs WHERE mask=0")?;
    let done = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, data) in done {
        let change: Change = serde_json::from_str(&data)?;
        change.finish_link()?;
        db.execute("DELETE FROM jobs WHERE id=?", [id])?;
    }
    Ok((report.join("     "), retry))
}
pub fn start(report: impl Fn(String) + Send + 'static) -> Result<()> {
    fs::create_dir_all(local())?;
    ENABLED.store(!local().join("paused").exists(), Ordering::Release);

    let (tx, rx) = mpsc::channel();
    WAKE.set(tx).map_err(|_| "Уже запущено")?;
    std::thread::spawn(move || {
        loop {
            let (status, retry) = if enabled() {
                process().unwrap_or_else(|e| (e.to_string(), true))
            } else {
                ("Обновление на паузе".into(), false)
            };
            report(LAST_ERROR.lock().unwrap().take().unwrap_or(status));
            if retry {
                let _ = rx.recv_timeout(Duration::from_secs(15));
            } else if rx.recv().is_err() {
                break;
            }
            while rx.recv_timeout(Duration::from_millis(700)).is_ok() {}
        }
    });
    Ok(())
}

#[derive(Clone, Copy)]
struct Browser {
    name: &'static str,
    exe: &'static str,
    base: &'static str,
    gecko: bool,
}
const BROWSERS: [Browser; 5] = [
    Browser {
        name: "Zen",
        exe: "zen.exe",
        base: r"zen\Profiles",
        gecko: true,
    },
    Browser {
        name: "Firefox",
        exe: "firefox.exe",
        base: r"Mozilla\Firefox\Profiles",
        gecko: true,
    },
    Browser {
        name: "Chrome",
        exe: "chrome.exe",
        base: r"Google\Chrome\User Data",
        gecko: false,
    },
    Browser {
        name: "Comet",
        exe: "comet.exe",
        base: r"Perplexity\Comet\User Data",
        gecko: false,
    },
    Browser {
        name: "Яндекс Браузер",
        exe: "browser.exe",
        base: r"Yandex\YandexBrowser\User Data",
        gecko: false,
    },
];

fn local() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("EverHub")
}
fn profiles(b: Browser) -> Vec<PathBuf> {
    let root =
        PathBuf::from(std::env::var_os(if b.gecko { "APPDATA" } else { "LOCALAPPDATA" }).unwrap())
            .join(b.base);
    let mut paths = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for p in entries.flatten() {
            if !p
                .metadata()
                .is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0)
            {
                continue;
            }
            let db = p
                .path()
                .join(if b.gecko { "places.sqlite" } else { "History" });
            if db
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.file_attributes() & 0x400 == 0)
            {
                paths.push(db)
            }
        }
    }
    paths
}
fn running() -> Result<HashSet<String>> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::*,
    };
    let mut names = HashSet::new();
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut ok = Process32FirstW(handle, &mut entry);
        while ok != 0 {
            let len = entry
                .szExeFile
                .iter()
                .position(|&x| x == 0)
                .unwrap_or(entry.szExeFile.len());
            names.insert(String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase());
            ok = Process32NextW(handle, &mut entry);
        }
        let err = std::io::Error::last_os_error();
        CloseHandle(handle);
        if names.is_empty() || err.raw_os_error() != Some(18) {
            return Err(err.into());
        }
    }
    Ok(names)
}
#[derive(Clone, Serialize, Deserialize)]
struct Change {
    #[serde(default)]
    observed: bool,
    #[serde(default)]
    link: Option<[u32; 3]>,
    src: PathBuf,
    dst: PathBuf,
    size: u64,
    stamp: u64,
}
impl Change {
    fn new(src: &Path, dst: &Path) -> Result<Self> {
        let meta = dst.symlink_metadata()?;
        if !meta.is_file()
            || meta.file_attributes() & 0x400 != 0
            || !dst.starts_with(src.parent().ok_or("Нет папки")?)
        {
            return Err("Путь недоступен".into());
        }
        Ok(Self {
            observed: false,
            link: None,
            src: src.into(),
            dst: dst.into(),
            size: meta.len(),
            stamp: meta.last_write_time(),
        })
    }
    fn same_link(&self) -> bool {
        let Some(id) = self.link else { return false };
        self.src != self.dst
            && [&self.src, &self.dst].iter().all(|p| {
                attr(p).and_then(|f| info(&f)).is_ok_and(|m| {
                    m.nNumberOfLinks >= 2 && m.dwFileAttributes & 0x400 == 0 && identity(&m) == id
                })
            })
    }
    fn finish_link(&self) -> Result<()> {
        if self.link.is_none() || !self.same_link() {
            return Ok(());
        }
        let dest = attr(&self.dst)?;
        let source = fs::OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(3)
            .open(&self.src)?;
        let m = info(&source)?;
        if m.nNumberOfLinks < 2
            || Some(identity(&m)) != self.link
            || identity(&info(&dest)?) != identity(&m)
            || !self.same_link()
        {
            return Ok(());
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        if unsafe {
            SetFileInformationByHandle(
                source.as_raw_handle(),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of_val(&disposition) as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
    fn valid(&self) -> bool {
        (!self.src.try_exists().unwrap_or(true) || self.same_link())
            && Self::new(&self.src, &self.dst)
                .is_ok_and(|c| c.stamp == self.stamp && c.size == self.size && c.size > 0)
    }
}
fn existing(config: &Config) -> Result<Vec<Change>> {
    let mut files = vec![];
    let mut seen = HashSet::new();
    for (_, folder) in config
        .rules
        .iter()
        .filter(|r| r.active)
        .flat_map(|r| r.routes())
    {
        if !seen.insert(folder.to_lowercase()) {
            continue;
        }
        let dir = config.root.join(folder);
        if !dir.is_dir() || !dir.canonicalize()?.starts_with(config.root.canonicalize()?) {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let file = entry?;
            let src = config.root.join(file.file_name());
            if config.target(&src) != Some(folder) || src.try_exists()? {
                continue;
            }
            if let Ok(change) = Change::new(&src, &file.path()) {
                files.push(change)
            }
        }
    }
    Ok(files)
}
struct Edit {
    id: i64,
    old: String,
    new: String,
}
fn matches(db: &Connection, b: Browser, changes: &[Change]) -> Result<Vec<Edit>> {
    let by_path: HashMap<_, _> = changes
        .iter()
        .filter(|c| c.valid())
        .map(|c| (&c.src, c))
        .collect();
    let mut edits = Vec::new();
    let sql = if b.gecko {
        "SELECT a.id,a.content,json_extract(m.content,'$.fileSize'),NULL
 FROM moz_annos a JOIN moz_anno_attributes t ON a.anno_attribute_id=t.id
 JOIN moz_annos m ON a.place_id=m.place_id JOIN moz_anno_attributes mt ON m.anno_attribute_id=mt.id
 WHERE t.name='downloads/destinationFileURI' AND mt.name='downloads/metaData'
 AND json_valid(m.content) AND json_extract(m.content,'$.state')=1
 UNION ALL
 SELECT a.id,a.content,NULL,a.dateAdded
 FROM moz_annos a JOIN moz_anno_attributes t ON a.anno_attribute_id=t.id
 WHERE t.name='downloads/destinationFileURI'
 AND NOT EXISTS (SELECT 1 FROM moz_annos m JOIN moz_anno_attributes mt ON m.anno_attribute_id=mt.id
 WHERE m.place_id=a.place_id AND mt.name='downloads/metaData')
 AND EXISTS (SELECT 1 FROM moz_historyvisits v WHERE v.place_id=a.place_id AND v.visit_type=7
 AND abs(v.visit_date-a.dateAdded)<=10000000)"
    } else {
        "SELECT id,target_path,received_bytes FROM downloads WHERE state=1 AND current_path=target_path"
    };
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut duplicate = HashSet::new();
    let mut seen = HashSet::new();
    while let Some(row) = rows.next()? {
        let Ok(old) = row.get::<_, String>(1) else {
            continue;
        };
        let path = if b.gecko {
            let Some(p) = Url::parse(&old)
                .ok()
                .filter(|u| {
                    u.scheme() == "file"
                        && u.host().is_none()
                        && u.query().is_none()
                        && u.fragment().is_none()
                })
                .and_then(|u| u.to_file_path().ok())
            else {
                continue;
            };
            p
        } else {
            PathBuf::from(&old)
        };
        let Some(c) = by_path.get(&path) else {
            continue;
        };
        match row.get::<_, Option<i64>>(2) {
            Ok(Some(size)) if size > 0 && size as u64 == c.size => {}
            Ok(None) if b.gecko && c.observed => {
                let Ok(added) = row.get::<_, i64>(3) else {
                    continue;
                };
                let micros = (c.stamp / 10) as i64 - 11_644_473_600_000_000;
                if added.abs_diff(micros) > 5_000_000 {
                    continue;
                }
            }
            _ => continue,
        }
        if !seen.insert(old.clone()) {
            duplicate.insert(old);
            continue;
        }
        let new = if b.gecko {
            Url::from_file_path(&c.dst)
                .map_err(|_| "Некорректный URI")?
                .to_string()
        } else {
            c.dst.to_str().ok_or("Путь не в UTF-8")?.replace('/', "\\")
        };
        edits.push(Edit {
            id: row.get(0)?,
            old,
            new,
        });
    }
    edits.retain(|e| !duplicate.contains(&e.old));
    Ok(edits)
}
fn verify(db: &Connection) -> Result<()> {
    let check: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if check != "ok" {
        return Err("База не прошла проверку SQLite".into());
    }
    Ok(())
}
fn sync_profile(
    path: &Path,
    b: Browser,
    changes: &[Change],
    backups: &Path,
    closed: impl Fn() -> bool,
) -> Result<usize> {
    if !closed() {
        return Err("Браузер открыт".into());
    }
    drop(fs::OpenOptions::new().read(true).share_mode(0).open(path)?);
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
    let table = if b.gecko { "moz_annos" } else { "downloads" };
    let safe:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?1 AND type='table' AND upper(sql) NOT LIKE '%VIRTUAL TABLE%') AND NOT EXISTS(SELECT 1 FROM sqlite_master WHERE tbl_name=?1 AND type='trigger')",[table],|r|r.get(0))?;
    if !safe {
        return Err("Неизвестная схема истории".into());
    }
    if matches(&db, b, changes)?.is_empty() {
        return Ok(0);
    }
    verify(&db)?;
    let profile = path
        .parent()
        .and_then(Path::file_name)
        .ok_or("Нет профиля")?;
    let dir = backups.join(b.name).join(profile);
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!("snapshot-{}.tmp", std::process::id()));
    if tmp.exists() {
        return Err("Незавершённое резервирование".into());
    }
    db.backup("main", &tmp, rusqlite::backup::NO_PROGRESS)?;
    verify(&Connection::open_with_flags(
        &tmp,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)?;
    fs::rename(tmp, dir.join("before.sqlite"))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !closed() {
        return Err("Браузер открылся".into());
    }
    let edits = matches(&tx, b, changes)?;
    for e in &edits {
        let sql = if b.gecko {
            "UPDATE moz_annos SET content=?1 WHERE id=?2 AND content=?3"
        } else {
            "UPDATE downloads SET current_path=?1,target_path=?1 WHERE id=?2 AND current_path=?3 AND target_path=?3 AND state=1"
        };
        if tx.execute(sql, params![e.new, e.id, e.old])? != 1 {
            return Err("Запись изменилась".into());
        }
    }
    verify(&tx)?;
    if !closed() {
        return Err("Браузер открылся".into());
    }
    tx.commit()?;
    Ok(edits.len())
}
