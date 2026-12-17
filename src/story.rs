use crate::{Hub, StoryRow, core::Result, system};
use chrono::{DateTime, Local};
use notify::{
    Event, EventKind as K, RecursiveMode, Watcher,
    event::{ModifyKind as M, RenameMode as R},
};
use rusqlite::{Connection, params};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    collections::BinaryHeap,
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime},
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Settings {
    folder: Option<PathBuf>,
    record: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            folder: None,
            record: true,
        }
    }
}
#[derive(Default, Clone)]
struct Filter {
    open: bool,
    journal: bool,
    kind: i32,
    text: String,
}
enum Msg {
    View(Filter, bool),
    Change(Event, SystemTime),
    Scan(Vec<Entry>, usize),
    Stop,
}
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Entry {
    time: SystemTime,
    path: PathBuf,
    dir: bool,
    size: u64,
    identity: Option<(u32, u64)>,
}
const LIMIT: usize = 500;
fn identity(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
    };
    let f = fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let mut info = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let id = (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64;
    (id != 0 && info.nNumberOfLinks == 1).then_some((info.dwVolumeSerialNumber, id))
}
fn pair_moves(list: &[Entry], mut batch: Vec<(Event, SystemTime)>) -> Vec<(Event, SystemTime)> {
    let mut gone = std::collections::HashMap::new();
    for (i, (e, _)) in batch.iter().enumerate() {
        if matches!(e.kind, K::Remove(_)) {
            if let Some(path) = e.paths.first() {
                if let Some(id) = list
                    .iter()
                    .find(|r| r.path == *path)
                    .and_then(|r| r.identity)
                {
                    gone.insert(id, i);
                }
            }
        }
    }
    if gone.is_empty() {
        return batch;
    }
    for i in 0..batch.len() {
        if !matches!(batch[i].0.kind, K::Create(_)) {
            continue;
        }
        let Some(new) = batch[i].0.paths.first() else {
            continue;
        };
        let Some(j) = identity(new).and_then(|id| gone.remove(&id)) else {
            continue;
        };
        if batch[j].0.paths.first() == Some(new) {
            continue;
        }
        let old = batch[j].0.paths.remove(0);
        batch[i].0.paths.insert(0, old);
        batch[i].0.kind = K::Modify(M::Name(R::Both));
    }
    batch.retain(|(e, _)| !e.paths.is_empty());
    batch
}

fn push(heap: &mut BinaryHeap<std::cmp::Reverse<Entry>>, e: Entry) {
    heap.push(std::cmp::Reverse(e));
    if heap.len() > LIMIT {
        heap.pop();
    }
}
fn scan(root: PathBuf, stop: Arc<AtomicBool>, tx: mpsc::SyncSender<Msg>) {
    let mut dirs = vec![root];
    let mut files = BinaryHeap::new();
    let mut folders = BinaryHeap::new();
    let mut missed = 0;
    while let Some(d) = dirs.pop() {
        let Ok(entries) = fs::read_dir(d) else {
            missed += 1;
            continue;
        };
        for entry in entries {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let Ok(e) = entry else {
                missed += 1;
                continue;
            };
            let Ok(m) = e.metadata() else {
                missed += 1;
                continue;
            };
            if m.file_attributes() & 0x400 != 0 || internal(&e.path()) {
                continue;
            }
            if m.is_dir() {
                dirs.push(e.path())
            }
            if let Ok(time) = m.modified() {
                push(
                    if m.is_dir() { &mut folders } else { &mut files },
                    Entry {
                        time,
                        path: e.path(),
                        dir: m.is_dir(),
                        size: m.len(),
                        identity: None,
                    },
                );
            }
        }
    }
    let mut entries: Vec<_> = files.into_iter().chain(folders).map(|v| v.0).collect();
    entries.sort_unstable_by(|a, b| b.cmp(a));
    for e in &mut entries {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        e.identity = identity(&e.path);
    }
    let _ = tx.send(Msg::Scan(entries, missed));
}
fn storage() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("EverHub")
}
fn internal(path: &Path) -> bool {
    static IGNORE: std::sync::OnceLock<[PathBuf; 2]> = std::sync::OnceLock::new();
    IGNORE
        .get_or_init(|| [storage(), system::data()])
        .iter()
        .any(|d| path.starts_with(d))
}
fn database(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS events(id INTEGER PRIMARY KEY,root TEXT,at_ms INTEGER,path TEXT,dir INTEGER,action TEXT,old TEXT);")?;
    Ok(db)
}
fn row(path: &Path, dir: bool, at: DateTime<Local>, action: &str, old: &str) -> StoryRow {
    let full = path.to_string_lossy();
    StoryRow {
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .as_ref()
            .into(),
        path: full.as_ref().into(),
        folder: dir,
        stamp: at.format("%d.%m.%Y  %H:%M:%S").to_string().into(),
        event: if action == "Похоже на копию" {
            "Копирование?".into()
        } else {
            action.into()
        },
        detail: if old.is_empty() {
            path.parent().unwrap_or(path).display().to_string()
        } else {
            if action == "Похоже на копию" {
                format!("Возможный источник  {old}")
            } else {
                format!("Было  {old}    /    Сейчас  {full}")
            }
        }
        .into(),
    }
}
fn display(db: &Connection, root: &Path, list: &[Entry], f: &Filter) -> Result<Vec<StoryRow>> {
    let mut rows = vec![];
    let matches = |p: &Path, d: bool| {
        (f.kind == 0 || f.kind == if d { 2 } else { 1 })
            && (f.text.is_empty() || p.to_string_lossy().to_lowercase().contains(&f.text))
    };
    if f.journal {
        let mut stmt = db.prepare(
            "SELECT at_ms,path,dir,action,old FROM events WHERE root=? ORDER BY id DESC",
        )?;
        let mut data = stmt.query([root.to_string_lossy().as_ref()])?;
        while let Some(r) = data.next()? {
            let path = PathBuf::from(r.get::<_, String>(1)?);
            let dir = r.get(2)?;
            let old: String = r.get(4)?;
            if !matches(&path, dir) && (old.is_empty() || !matches(Path::new(&old), dir)) {
                continue;
            }
            let Some(at) = DateTime::from_timestamp_millis(r.get(0)?) else {
                continue;
            };
            rows.push(row(
                &path,
                dir,
                at.with_timezone(&Local),
                &r.get::<_, String>(3)?,
                &old,
            ));
            if rows.len() == LIMIT {
                break;
            }
        }
    } else {
        let mut actions = std::collections::HashMap::new();
        let mut stmt =
            db.prepare("SELECT path,action,at_ms FROM events WHERE root=? ORDER BY id DESC")?;
        let mut data = stmt.query([root.to_string_lossy().as_ref()])?;
        while let Some(r) = data.next()? {
            let path: String = r.get(0)?;
            actions
                .entry(path)
                .or_insert((r.get::<_, String>(1)?, r.get::<_, i64>(2)?));
        }
        for e in list.iter().filter(|e| matches(&e.path, e.dir)).take(LIMIT) {
            rows.push(row(
                &e.path,
                e.dir,
                e.time.into(),
                actions
                    .get(e.path.to_string_lossy().as_ref())
                    .filter(|(action, ms)| {
                        action != "Удаление"
                            && *ms + 1000 >= DateTime::<Local>::from(e.time).timestamp_millis()
                    })
                    .map(|(action, _)| action.as_str())
                    .unwrap_or("Нет истории"),
                "",
            ));
        }
    }
    Ok(rows)
}
fn update(
    db: &mut Connection,
    root: &Path,
    list: &mut Vec<Entry>,
    batch: Vec<(Event, SystemTime)>,
    record: bool,
) -> Result<()> {
    let tx = db.transaction()?;
    let mut previous = None;
    let mut batch = pair_moves(list, batch).into_iter().peekable();
    while let Some((mut event, at)) = batch.next() {
        if matches!(event.kind, K::Modify(M::Name(R::From)))
            && batch
                .peek()
                .is_some_and(|(next, _)| matches!(next.kind, K::Modify(M::Name(R::To))))
        {
            let (next, _) = batch.next().unwrap();
            event.paths.extend(next.paths);
            event.kind = K::Modify(M::Name(R::Both));
        }
        let Some(path) = event.paths.last() else {
            continue;
        };
        if internal(path) {
            continue;
        }
        let rename = matches!(event.kind, K::Modify(M::Name(R::Both))) && event.paths.len() == 2;
        let removed = matches!(event.kind, K::Remove(_) | K::Modify(M::Name(R::From)));
        let created = matches!(event.kind, K::Create(_) | K::Modify(M::Name(R::To)));
        let old = if rename { &event.paths[0] } else { path };
        let dir = list.iter().any(|e| e.path == *old && e.dir);
        let meta = path.symlink_metadata().ok();
        let dir = if removed {
            dir
        } else {
            meta.as_ref().map_or(dir, |m| m.is_dir())
        };
        let prior = list
            .iter()
            .find(|e| e.path == *path)
            .map(|e| (e.size, e.time));
        let id = if removed { None } else { identity(path) };
        let copy = if created && !dir {
            meta.as_ref().and_then(|m| {
                list.iter()
                    .find(|e| {
                        !e.dir
                            && e.path != *path
                            && e.size > 0
                            && e.size == m.len()
                            && Some(e.time) == m.modified().ok()
                            && e.identity != id
                            && e.path.is_file()
                    })
                    .map(|e| e.path.clone())
            })
        } else {
            None
        };
        let changed_size = prior
            .zip(meta.as_ref())
            .is_some_and(|((size, _), m)| size != m.len());
        let unchanged = prior
            .zip(meta.as_ref())
            .is_some_and(|((size, time), m)| size == m.len() && Some(time) == m.modified().ok());
        if removed || rename {
            list.retain_mut(|e| {
                if !e.path.starts_with(old) {
                    return true;
                }
                if removed || e.path == *old {
                    return false;
                }
                e.path = path.join(e.path.strip_prefix(old).unwrap());
                true
            });
        }
        if !removed {
            if let Some(m) = meta.as_ref() {
                if m.file_attributes() & 0x400 != 0 {
                    continue;
                }
                list.retain(|e| e.path != *path);
                if let Ok(time) = m.modified() {
                    list.push(Entry {
                        path: path.clone(),
                        size: m.len(),
                        identity: id,
                        dir,
                        time,
                    })
                }
            }
        }
        if created || removed || rename {
            for parent in [old.parent(), path.parent()]
                .into_iter()
                .flatten()
                .filter(|p| *p != root)
            {
                if let Ok(time) = parent.symlink_metadata().and_then(|m| m.modified()) {
                    list.retain(|e| e.path != parent);
                    list.push(Entry {
                        time,
                        path: parent.into(),
                        size: 0,
                        identity: identity(parent),
                        dir: true,
                    });
                }
            }
        }
        let action = if rename && old.parent() != path.parent() {
            "Перемещение"
        } else if rename {
            "Переименование"
        } else if removed {
            "Удаление"
        } else if copy.is_some() {
            "Похоже на копию"
        } else if created {
            "Создание"
        } else if dir {
            "Папка обновлена"
        } else if changed_size {
            "Изменён размер"
        } else if unchanged {
            continue;
        } else {
            "Обновлена запись"
        };
        if record {
            if dir && action == "Папка обновлена" {
                continue;
            }
            let key = (path.clone(), action);
            if previous.as_ref() == Some(&key) {
                continue;
            }
            previous = Some(key);
            tx.execute(
                "INSERT INTO events(root,at_ms,path,dir,action,old) VALUES(?,?,?,?,?,?)",
                params![
                    root.to_string_lossy(),
                    DateTime::<Local>::from(at).timestamp_millis(),
                    path.to_string_lossy(),
                    dir,
                    action,
                    if let Some(from) = copy {
                        from.display().to_string()
                    } else if rename {
                        old.display().to_string()
                    } else {
                        String::new()
                    }
                ],
            )?;
        }
    }
    if record {
        tx.execute(
            "DELETE FROM events WHERE id <= (SELECT max(id)-5000 FROM events)",
            [],
        )?;
    }
    tx.commit()?;
    list.sort_unstable_by(|a, b| b.cmp(a));
    let mut counts = [0; 2];
    list.retain(|e| {
        counts[e.dir as usize] += 1;
        counts[e.dir as usize] <= LIMIT
    });
    Ok(())
}
struct Session {
    tx: mpsc::SyncSender<Msg>,
    stop: Arc<AtomicBool>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.tx.try_send(Msg::Stop);
    }
}
fn run(
    ui: slint::Weak<Hub>,
    root: PathBuf,
    record: bool,
    tx: mpsc::SyncSender<Msg>,
    rx: mpsc::Receiver<Msg>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    fs::create_dir_all(storage())?;
    let mut db = database(&storage().join("story.sqlite"))?;
    let overflow = Arc::new(AtomicBool::new(false));
    let flag = overflow.clone();
    let events = tx.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
        Ok(e) if !e.need_rescan() => {
            if !e.paths.iter().all(|p| internal(p))
                && !matches!(e.kind, K::Access(_))
                && events.try_send(Msg::Change(e, SystemTime::now())).is_err()
            {
                flag.store(true, Ordering::Relaxed)
            }
        }
        _ => flag.store(true, Ordering::Relaxed),
    })?;
    watcher.watch(&root, RecursiveMode::Recursive)?;
    let mut list = vec![];
    let mut filter = Filter::default();
    let mut scanning = false;
    let mut loaded = false;
    let mut missed = 0;
    let mut pending = Vec::new();
    while let Ok(msg) = rx.recv() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let mut msgs = vec![msg];
        if matches!(msgs[0], Msg::Change(..)) {
            thread::sleep(Duration::from_millis(220));
        }
        msgs.extend(rx.try_iter().take(2048));
        let mut batch = vec![];
        for m in msgs {
            match m {
                Msg::Stop => return Ok(()),
                Msg::Scan(entries, n) => {
                    list = entries;
                    if !pending.is_empty() {
                        update(
                            &mut db,
                            &root,
                            &mut list,
                            std::mem::take(&mut pending),
                            false,
                        )?;
                    }
                    missed = n;
                    scanning = false;
                    loaded = true;
                }
                Msg::View(f, refresh) => {
                    filter = f;
                    if (filter.open || record && root.parent().is_some())
                        && !scanning
                        && (refresh || !loaded)
                    {
                        scanning = true;
                        let args = (root.clone(), stop.clone(), tx.clone());
                        thread::spawn(move || scan(args.0, args.1, args.2));
                    }
                }
                Msg::Change(e, t) => batch.push((e, t)),
            }
        }
        if !batch.is_empty() {
            if scanning {
                if pending.len() + batch.len() <= 4096 {
                    pending.extend(batch.iter().cloned())
                } else {
                    overflow.store(true, Ordering::Relaxed)
                }
            }
            update(&mut db, &root, &mut list, batch, record)?;
        }
        if !filter.open {
            continue;
        }
        let rows = display(&db, &root, &list, &filter)?;
        let mut status = if scanning {
            "Читаю даты изменений…".into()
        } else {
            String::new()
        };
        if missed > 0 {
            status.push_str(&format!(" · Пропущено {missed}"))
        }
        if overflow.load(Ordering::Relaxed) {
            status = "Часть событий пропущена. Обнови список файлов.".into();
        }
        let alive = stop.clone();
        let _ = ui.upgrade_in_event_loop(move |u| {
            if !alive.load(Ordering::Relaxed) {
                u.set_stories(ModelRc::new(VecModel::from(rows)));
                u.set_story_status(status.into());
            }
        });
    }
    Ok(())
}
pub fn install(ui: &Hub) {
    let file = system::data().join("story.json");
    let mut prefs: Settings = fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let weak = ui.as_weak();
    let mut session: Option<Session> = None;
    let mut active = PathBuf::new();
    ui.on_story(move |cmd, i| {
        let Some(u) = weak.upgrade() else { return };
        let result = (|| -> Result<()> {
            let open = if cmd == "hidden" {
                false
            } else if cmd == "page" {
                i == 4
            } else {
                u.get_page() == 4
            };
            match cmd.as_str() {
                "show" => {
                    if let Some(row) = u.get_stories().row_data(i as usize) {
                        let mut p = PathBuf::from(row.path.as_str());
                        while !p.exists() {
                            if !p.pop() {
                                return Err("Путь недоступен".into());
                            }
                        }
                        if !p.is_absolute() {
                            return Ok(());
                        }
                        let mut explorer = std::process::Command::new("explorer.exe");
                        if p == Path::new(row.path.as_str()) {
                            explorer.arg("/select,");
                        }
                        explorer.arg(p).spawn()?;
                    }
                    return Ok(());
                }
                "toggle" | "folder" | "downloads" => {
                    if cmd == "toggle" {
                        prefs.record = !prefs.record
                    } else if cmd == "folder" {
                        let Some(path) =
                            rfd::FileDialog::new().set_directory(&active).pick_folder()
                        else {
                            return Ok(());
                        };
                        prefs.folder = Some(path);
                    } else {
                        prefs.folder = None
                    }
                    fs::write(&file, serde_json::to_vec(&prefs)?)?;
                    session = None;
                    u.set_stories(ModelRc::default());
                }
                _ => {}
            }
            let was_recording = u.get_recording();
            u.set_recording(prefs.record);
            if !open && !prefs.record {
                u.set_stories(ModelRc::default());
                session = None;
                return Ok(());
            }
            let root = prefs
                .folder
                .clone()
                .unwrap_or_else(|| PathBuf::from(u.get_source().as_str()));
            if root != active {
                u.set_stories(ModelRc::default());
            }
            if root != active || (cmd == "refresh" && (!prefs.record || !was_recording)) {
                session = None;
            }
            u.set_story_root(root.display().to_string().into());
            if session.is_none() {
                active = root.clone();
                let (tx, rx) = mpsc::sync_channel(4096);
                let stop = Arc::new(AtomicBool::new(false));
                session = Some(Session {
                    tx: tx.clone(),
                    stop: stop.clone(),
                });
                let weak = u.as_weak();
                let record = prefs.record;
                thread::spawn(move || {
                    if let Err(e) = run(weak.clone(), root, record, tx, rx, stop.clone()) {
                        let msg = format!("File Story · {e}");
                        let _ = weak.upgrade_in_event_loop(move |u| {
                            if !stop.load(Ordering::Relaxed) {
                                u.set_story_status(msg.into());
                                u.set_recording(false);
                            }
                        });
                    }
                });
            }
            let filter = Filter {
                open,
                journal: u.get_journal(),
                kind: u.get_kind(),
                text: u.get_story_query().to_lowercase(),
            };
            session
                .as_ref()
                .unwrap()
                .tx
                .try_send(Msg::View(filter, cmd == "refresh"))
                .map_err(|_| "Нажми «Обновить», чтобы повторить подключение")?;
            Ok(())
        })();
        if let Err(e) = result {
            u.set_story_status(e.to_string().into());
        }
    });
}
