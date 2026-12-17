use notify::{
    EventKind as K, Watcher,
    event::{ModifyKind as M, RenameMode as R},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs, io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Clone, Serialize, Deserialize)]
pub struct PointNode {
    pub kind: i32,
    pub x: i32,
    pub y: i32,
    pub value: String,
    pub link: i32,
    pub attached: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Rule {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<PointNode>,
    #[serde(skip)]
    extra: Vec<(String, String)>,
    pub title: String,
    pub ext: String,
    pub dir: String,
    pub active: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub root: PathBuf,
    pub enabled: bool,
    pub rules: Vec<Rule>,
}
const PARTS: &[&str] = &[
    "part",
    "crdownload",
    "partial",
    "tmp",
    "download",
    "opdownload",
];
impl Rule {
    pub fn routes(&self) -> impl Iterator<Item = (&str, &str)> {
        std::iter::once((self.ext.as_str(), self.dir.as_str()))
            .chain(self.extra.iter().map(|(e, d)| (e.as_str(), d.as_str())))
    }
    pub fn validated(&self) -> Result<Self> {
        if self.nodes.is_empty() {
            Self::new(&self.title, &self.ext, &self.dir, self.active)
        } else {
            Self::graph(&self.title, self.active, self.nodes.clone())
        }
    }
    pub fn graph(title: &str, active: bool, nodes: Vec<PointNode>) -> Result<Self> {
        if nodes.first().map(|n| n.kind) != Some(0)
            || nodes.iter().skip(1).any(|n| !matches!(n.kind, 1 | 2))
        {
            return Err("Нужен один узел загрузок".into());
        }
        let mut seen = std::collections::HashSet::new();
        let mut routes = vec![];
        let mut used = std::collections::HashSet::new();
        for n in nodes.iter().filter(|n| n.kind == 1) {
            let folder = nodes
                .get(n.link as usize)
                .filter(|d| d.kind == 2 && n.attached)
                .ok_or("Соедини загрузки, расширение и папку")?;
            let route = Self::new(title, &n.value, &folder.value, active)?;
            for ext in route.ext.split_whitespace() {
                if !seen.insert(ext.to_string()) {
                    return Err(format!("Расширение {ext} уже есть в другой ветке").into());
                }
            }
            used.insert(n.link);
            routes.push(route);
        }
        if nodes
            .iter()
            .enumerate()
            .any(|(i, n)| n.kind == 2 && !used.contains(&(i as i32)))
        {
            return Err("Подключи или удали свободную папку".into());
        }
        let mut routes = routes.into_iter();
        let mut rule = routes.next().ok_or("Добавь ветку с расширением и папкой")?;
        rule.extra = routes.map(|r| (r.ext, r.dir)).collect();
        rule.nodes = nodes;
        Ok(rule)
    }

    pub fn new(title: &str, ext: &str, dir: &str, active: bool) -> Result<Self> {
        let dir = dir.trim().replace('\\', "/");
        for s in dir.split('/') {
            let stem = s.split('.').next().unwrap().trim().to_uppercase();
            if s.is_empty()
                || s.trim() != s
                || s.ends_with('.')
                || s.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c))
                || matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "NUL" | "AUX" | "CONIN$" | "CONOUT$"
                )
                || (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.chars().count() == 4
                    && stem.chars().last().unwrap().is_numeric()
            {
                return Err("Укажи подпапку, например Мультимедиа/Видео".into());
            }
        }
        let mut types = vec![];
        for x in ext
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .filter(|x| !x.is_empty())
        {
            let x = x.trim_start_matches('.').to_lowercase();
            if x.is_empty()
                || PARTS.contains(&x.as_str())
                || !x.chars().all(|c| c.is_alphanumeric() || "_+-".contains(c))
            {
                return Err("Проверь расширения файлов".into());
            }
            if !types.contains(&x) {
                types.push(x)
            }
        }
        if title.trim().is_empty() || types.is_empty() {
            return Err("Заполни название и расширения".into());
        }
        Ok(Self {
            nodes: vec![],
            extra: vec![],
            title: title.trim().into(),
            ext: types.join(" "),
            dir,
            active,
        })
    }
}
impl Config {
    pub fn initial(root: PathBuf) -> Self {
        let rules = [
            ("Музыка", "mp3 wav flac ogg m4a", "Мультимедиа/Музыка"),
            ("Видео", "mp4 mkv mov avi webm", "Мультимедиа/Видео"),
            ("Изображения", "png jpg jpeg webp gif", "Изображения"),
            ("Документы", "pdf docx xlsx txt pptx", "Документы"),
            ("Архивы", "zip rar 7z tar gz", "Архивы"),
            ("Программы", "exe msi", "Программы"),
        ]
        .into_iter()
        .map(|(n, e, d)| Rule::new(n, e, d, true).unwrap())
        .collect();
        Self {
            root,
            enabled: false,
            rules,
        }
    }
    pub fn reset_rules(&mut self) {
        self.rules = Self::initial(self.root.clone()).rules;
    }
    pub fn target(&self, p: &Path) -> Option<&str> {
        let name = p.file_name()?.to_str()?;
        if name.starts_with(['.', '~']) {
            return None;
        }
        let ext = p.extension()?.to_str()?.to_lowercase();
        self.rules
            .iter()
            .filter(|r| r.active)
            .flat_map(Rule::routes)
            .find(|(e, _)| e.split_whitespace().any(|s| s == ext))
            .map(|(_, d)| d)
    }
}
fn relocate(p: &Path, rel: &str) -> Result<PathBuf> {
    if crate::browser::linked(p) {
        return Err("У файла уже есть жёсткие ссылки".into());
    }

    let root = p.parent().ok_or("Нет папки")?;
    let dir = destination(root, rel)?;
    move_unique(p, &dir)
}
pub fn destination(root: &Path, rel: &str) -> Result<PathBuf> {
    let mut dir = root.to_owned();
    let rel = Rule::new("x", "x", rel, true)?.dir;
    for part in rel.split('/') {
        dir.push(part);
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let m = dir.symlink_metadata()?;
        if !m.is_dir() || m.file_attributes() & 0x400 != 0 {
            return Err("Путь содержит ссылку или файл".into());
        }
    }
    Ok(dir)
}
fn move_unique(p: &Path, dir: &Path) -> Result<PathBuf> {
    for i in 0..10000 {
        let dst = if i == 0 {
            dir.join(p.file_name().unwrap())
        } else {
            dir.join(format!(
                "{} ({i}).{}",
                p.file_stem().unwrap().to_string_lossy(),
                p.extension().unwrap().to_string_lossy()
            ))
        };
        use std::os::windows::ffi::OsStrExt;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileW(a: *const u16, b: *const u16) -> i32;
        }
        if unsafe { MoveFileW(wide(p).as_ptr(), wide(&dst).as_ptr()) } != 0 {
            if let Err(e) = crate::browser::record(p, &dst) {
                crate::browser::report_error(e.to_string());
            }
            return Ok(dst);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(e.into());
        }
    }
    Err("Слишком много совпадений".into())
}
fn busy(p: &Path, meta: &fs::Metadata) -> bool {
    meta.len() == 0
        || [".part", ".crdownload"].iter().any(|suffix| {
            let mut path = p.as_os_str().to_os_string();
            path.push(suffix);
            PathBuf::from(path).exists()
        })
        || fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(p)
            .is_err()
}

pub struct Planned {
    pub file: PathBuf,
    pub folder: String,
    size: u64,
    stamp: u64,
}
pub fn plan(c: &Config) -> Result<Vec<Planned>> {
    let exe = std::env::current_exe()?;
    let mut list = Vec::new();
    for entry in fs::read_dir(&c.root)? {
        let entry = entry?;
        let file = entry.path();
        let Some(folder) = c.target(&file) else {
            continue;
        };
        let m = entry.metadata()?;
        if file == exe
            || !m.is_file()
            || m.file_attributes() & 0x406 != 0
            || busy(&file, &m)
            || crate::browser::linked(&file)
        {
            continue;
        }
        list.push(Planned {
            file,
            folder: folder.into(),
            size: m.len(),
            stamp: m.last_write_time(),
        });
    }
    Ok(list)
}
impl Planned {
    pub fn apply(self) -> Result<PathBuf> {
        let m = self.file.symlink_metadata()?;
        if !m.is_file()
            || m.file_attributes() & 0x406 != 0
            || m.len() != self.size
            || m.last_write_time() != self.stamp
            || busy(&self.file, &m)
        {
            return Err("Файл изменился или занят".into());
        }
        relocate(&self.file, &self.folder)
    }
}
pub struct Monitor {
    _watch: notify::RecommendedWatcher,
    stop: mpsc::Sender<Option<notify::Result<notify::Event>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.stop.send(None);
        let _ = self.thread.take().unwrap().join();
    }
}
pub fn watch(
    c: Config,
    report: impl Fn(String, Option<PathBuf>) + Send + 'static,
) -> Result<Monitor> {
    if !c.root.is_dir() {
        return Err("Выбери доступную папку".into());
    }
    let (tx, rx) = mpsc::channel();
    let stop = tx.clone();
    let mut w = notify::recommended_watcher(move |ev| {
        let _ = tx.send(Some(ev));
    })?;
    w.watch(&c.root, notify::RecursiveMode::NonRecursive)?;
    let thread = std::thread::spawn(move || {
        let mut jobs: HashMap<PathBuf, (Instant, u32)> = HashMap::new();
        loop {
            let next = jobs
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(p, &v)| (p.clone(), v));
            let msg = if let Some((p, (due, tries))) = next {
                if due <= Instant::now() {
                    jobs.remove(&p);
                    let Some(rel) = c.target(&p) else { continue };
                    let Ok(meta) = p.symlink_metadata() else {
                        continue;
                    };
                    if !meta.is_file() || meta.file_attributes() & 0x406 != 0 {
                        continue;
                    }
                    if busy(&p, &meta) {
                        if tries < 3600 {
                            jobs.insert(
                                p,
                                (
                                    Instant::now()
                                        + Duration::from_millis(if tries < 5 { 350 } else { 2000 }),
                                    tries + 1,
                                ),
                            );
                        } else {
                            report(format!("Занят или пуст · {}", p.display()), None)
                        }
                    } else {
                        match relocate(&p, rel) {
                            Ok(d) => report(
                                format!(
                                    "{}  →  {}",
                                    p.file_name().unwrap().to_string_lossy(),
                                    d.strip_prefix(&c.root).unwrap_or(&d).display()
                                ),
                                Some(d),
                            ),
                            Err(e) => report(format!("{} · {e}", p.display()), None),
                        }
                    }
                    continue;
                }
                match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(x) => x,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => break,
                }
            } else {
                let Ok(x) = rx.recv() else { break };
                x
            };
            let Some(event) = msg else { break };
            let ev = match event {
                Ok(e) => e,
                Err(e) => {
                    report(e.to_string(), None);
                    continue;
                }
            };
            for p in ev.paths {
                if p.parent() != Some(c.root.as_path()) {
                    continue;
                }
                match ev.kind {
                    K::Remove(_) | K::Modify(M::Name(R::From)) => {
                        jobs.remove(&p);
                    }
                    K::Create(_) | K::Modify(M::Name(R::To)) | K::Modify(_)
                        if (matches!(ev.kind, K::Create(_) | K::Modify(M::Name(R::To)))
                            || jobs.contains_key(&p))
                            && c.target(&p).is_some() =>
                    {
                        jobs.insert(p, (Instant::now() + Duration::from_millis(320), 0));
                    }
                    _ => {}
                }
            }
        }
    });
    Ok(Monitor {
        _watch: w,
        stop,
        thread: Some(thread),
    })
}
