use crate::{Hub, RegistryRow, core::Result};
use chrono::{DateTime, Local, Utc};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    os::windows::process::CommandExt,
    process::Command,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};
use windows_sys::Win32::{Foundation::FILETIME, System::Registry::RegEnumKeyExW};
use winreg::{RegKey, enums::*};

#[derive(Default)]
struct Index {
    items: Vec<(i64, String, String)>,
    samples: std::collections::BTreeMap<i64, String>,
    skipped: usize,
    complete: bool,
}

fn walk(
    key: &RegKey,
    path: &mut String,
    depth: u32,
    out: &mut Index,
    start: i64,
    end: i64,
    epoch: &AtomicUsize,
    id: usize,
) {
    if depth > 256 {
        out.skipped += 1;
        return;
    }
    let mut buf = [0u16; 512];
    for i in 0..u32::MAX {
        if epoch.load(Ordering::Relaxed) != id {
            return;
        }
        let mut len = buf.len() as u32;
        let mut time = FILETIME {
            dwHighDateTime: 0,
            dwLowDateTime: 0,
        };
        let rc = unsafe {
            RegEnumKeyExW(
                key.raw_handle() as _,
                i,
                buf.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut time,
            )
        };
        if rc == 259 {
            break;
        }
        if rc != 0 {
            out.skipped += 1;
            break;
        }
        let ms = (((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64) / 10000;
        let at = ms as i64 - 11644473600000;
        let name = String::from_utf16_lossy(&buf[..len as usize]);
        let n = path.len();
        path.push('\\');
        path.push_str(&name);
        if at >= start && at <= end {
            out.items.push((at, path.clone(), String::new()));
        }
        match key.open_subkey_with_flags(&name, KEY_ENUMERATE_SUB_KEYS) {
            Ok(child) => walk(&child, path, depth + 1, out, start, end, epoch, id),
            Err(_) => out.skipped += 1,
        }
        path.truncate(n);
    }
}
fn creations(out: &mut Index, start: i64, end: i64) {
    let Some(windows) = std::env::var_os("SystemRoot") else {
        return;
    };
    let Ok(result) = Command::new(std::path::PathBuf::from(windows).join(r"System32\wevtutil.exe"))
        .args([
            "qe",
            "Microsoft-Windows-Sysmon/Operational",
            "/q:*[System[(EventID=12) and TimeCreated[timediff(@SystemTime)<=172800000]]]",
            "/f:xml",
            "/e:Events",
            "/uni:true",
        ])
        .creation_flags(0x08000000)
        .output()
    else {
        return;
    };
    if !result.status.success() {
        return;
    }
    let xml = String::from_utf16_lossy(
        &result
            .stdout
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect::<Vec<_>>(),
    );
    let Ok(doc) = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')) else {
        return;
    };
    for ev in doc.descendants().filter(|n| n.has_tag_name("Event")) {
        let field = |k: &str| {
            ev.descendants()
                .find(|n| n.attribute("Name") == Some(k))
                .and_then(|n| n.text())
                .unwrap_or("")
        };
        if field("EventType") != "CreateKey" {
            continue;
        }
        let Some(t) = ev
            .descendants()
            .find_map(|n| n.attribute("SystemTime"))
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        else {
            continue;
        };
        let at = t.timestamp_millis();
        if at < start || at > end {
            continue;
        }
        let target = field("TargetObject");
        let Some((prefix, tail)) = target.split_once('\\') else {
            continue;
        };
        let hive = match prefix {
            "HKLM" => "HKEY_LOCAL_MACHINE",
            "HKU" => "HKEY_USERS",
            "HKCU" => "HKEY_CURRENT_USER",
            _ => continue,
        };
        out.items.push((
            at,
            format!("{hive}\\{tail}"),
            format!("Создано · {}", field("Image")),
        ));
    }
}
fn render(u: &Hub, index: &Index) {
    let q = u.get_key_query().to_lowercase();
    let cutoff = Utc::now().timestamp_millis() - 172800000;
    let candidates = |ms: i64| {
        index
            .samples
            .range(..=ms)
            .next_back()
            .filter(|(at, _)| ms - **at <= 35000)
            .map(|(_, s)| s.as_str())
    };
    let rows: Vec<_> = index
        .items
        .iter()
        .filter(|(t, p, a)| {
            *t >= cutoff
                && (q.is_empty()
                    || p.to_lowercase().contains(&q)
                    || a.to_lowercase().contains(&q)
                    || (a.is_empty()
                        && candidates(*t).is_some_and(|s| s.to_lowercase().contains(&q))))
        })
        .map(|(ms, path, app)| {
            let created = !app.is_empty();
            let t = DateTime::from_timestamp_millis(*ms)
                .unwrap()
                .with_timezone(&Local);
            RegistryRow {
                name: path.rsplit('\\').next().unwrap_or("").into(),
                path: path.as_str().into(),
                stamp: format!(
                    "{}   {}",
                    if created {
                        "Создан"
                    } else {
                        "Изменён"
                    },
                    t.format("%d.%m.%Y  %H:%M:%S")
                )
                .into(),
                source: if created {
                    app.as_str().into()
                } else {
                    match candidates(*ms) {
                        Some("") => "Нет открытых приложений пользователя".into(),
                        Some(names) => format!("Возможный автор · {names}").into(),
                        None => "Нет данных об открытых приложениях за это время".into(),
                    }
                },
            }
        })
        .collect();
    u.set_registry_status(if index.complete{format!("Записей {}   ·   Пропущено веток {}   ·   Открытые приложения — возможные авторы. Совпадение по времени не доказывает авторство.",rows.len(),index.skipped).into()}else{"Читаю разделы реестра…".into()});
    u.set_keys(ModelRc::new(VecModel::from(rows)));
}
fn show(path: &str) -> Result<()> {
    let (hive, tail) = path.split_once('\\').ok_or("Недопустимый путь")?;
    let root = match hive {
        "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
        "HKEY_USERS" => HKEY_USERS,
        "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
        _ => return Err("Неизвестный раздел".into()),
    };
    RegKey::predef(root).open_subkey_with_flags(tail, KEY_READ)?;
    let exe = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("Нет Windows")?)
        .join("regedit.exe");
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Applets\Regedit")?;
    key.set_value("LastKey", &path)?;
    unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            exe.to_string_lossy()
                .encode_utf16()
                .chain([0])
                .collect::<Vec<_>>()
                .as_ptr(),
            windows_sys::w!("/m"),
            std::ptr::null(),
            1,
        ) as isize
    }
    .gt(&32)
    .then_some(())
    .ok_or("Не удалось открыть Regedit".into())
}
pub fn install(ui: &Hub) {
    let weak = ui.as_weak();
    let generation = Arc::new(AtomicUsize::new(0));
    let index = Rc::new(RefCell::new(Index::default()));
    let cache = index.clone();
    let busy = std::cell::Cell::new(false);
    ui.on_registry(move |cmd, i| {
        let Some(u) = weak.upgrade() else { return };
        match cmd.as_str() {
            "show" => {
                if let Some(row) = u.get_keys().row_data(i as usize) {
                    if let Err(err) = show(&row.path) {
                        u.set_registry_status(format!("Не удалось открыть раздел · {err}").into())
                    }
                }
            }
            "filter" => render(&u, &cache.borrow()),
            "page" if i != 5 => {}
            "finish" => {
                let data = RESULT.lock().unwrap().take();
                if let Some((id, data)) = data {
                    if generation.load(Ordering::Relaxed) == id {
                        busy.set(false);
                        *cache.borrow_mut() = data;
                        render(&u, &cache.borrow())
                    }
                }
            }
            _ => {
                if busy.replace(true) {
                    return;
                }
                let epoch = generation.clone();
                let id = epoch.fetch_add(1, Ordering::Relaxed) + 1;
                u.set_registry_status(
                    if cache.borrow().complete {
                        "Обновляю данные в фоне…"
                    } else {
                        "Читаю разделы реестра…"
                    }
                    .into(),
                );
                let weak = u.as_weak();
                thread::spawn(move || {
                    let mut out = Index::default();
                    let end = Utc::now().timestamp_millis();
                    let start = end - 172800000;
                    for (hive, name) in [
                        (HKEY_LOCAL_MACHINE, "HKEY_LOCAL_MACHINE"),
                        (HKEY_USERS, "HKEY_USERS"),
                    ] {
                        walk(
                            &RegKey::predef(hive),
                            &mut name.to_string(),
                            0,
                            &mut out,
                            start,
                            end,
                            &epoch,
                            id,
                        );
                    }
                    if epoch.load(Ordering::Relaxed) != id {
                        return;
                    }
                    creations(&mut out, start, end);
                    out.samples = crate::activity::history().unwrap_or_default();
                    out.items.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                    out.complete = true;
                    let _ = weak.upgrade_in_event_loop(move |u| {
                        if epoch.load(Ordering::Relaxed) == id {
                            *RESULT.lock().unwrap() = Some((id, out));
                            u.invoke_registry("finish".into(), 0);
                        }
                    });
                });
            }
        }
    });
}
static RESULT: std::sync::Mutex<Option<(usize, Index)>> = std::sync::Mutex::new(None);
