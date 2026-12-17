use crate::{Hub, ToolRow, storage::*, tuning as t};
use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cmp::Reverse,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};
fn rows(v: Vec<ToolRow>) -> ModelRc<ToolRow> {
    ModelRc::new(VecModel::from(v))
}
#[derive(Default)]
struct State {
    volumes: std::collections::HashMap<String, (Scan, String)>,
    running: std::collections::HashMap<String, Arc<AtomicU64>>,
    batches: Vec<Batch>,
    selected: [bool; 2],
    current: t::State,
    choices: [bool; 6],
}
fn display_scan(u: &Hub, s: Scan) {
    let colors = [
        0xff99cee4, 0xffcbb8ed, 0xff8ad3ba, 0xfff3d09d, 0xffe6e8ed, 0xffcf9393, 0xff87a1cc,
        0xff889399, 0xffc7cf97, 0xff64656c,
    ];
    let total = s.sizes.iter().sum::<u64>();
    let mut groups = (0..GROUPS.len()).collect::<Vec<_>>();
    groups.sort_by_key(|&i| Reverse(s.sizes[i]));
    let mut start = 0.;
    u.set_bars(rows(
        groups
            .into_iter()
            .filter(|&i| s.sizes[i] > 0)
            .map(|i| {
                let portion = s.sizes[i] as f32 / total.max(1) as f32;
                let row = ToolRow {
                    title: GROUPS[i].into(),
                    value: size(s.sizes[i]).into(),
                    tint: Color::from_argb_encoded(colors[i]),
                    start,
                    portion,
                    ..Default::default()
                };
                start += portion;
                row
            })
            .collect(),
    ));
    u.set_largest(rows(
        s.large
            .into_sorted_vec()
            .into_iter()
            .map(|Reverse((bytes, p))| ToolRow {
                title: p
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref()
                    .into(),
                detail: p.to_string_lossy().as_ref().into(),
                value: size(bytes).into(),
                tint: Color::from_argb_encoded(0xffeeeeee),
                ..Default::default()
            })
            .collect(),
    ));
    u.set_scan_note(
        format!(
            "Логический размер {} · файлов {} · пропущено {}",
            size(total),
            s.count,
            s.missed
        )
        .into(),
    );
}
fn capacity(u: &Hub) {
    u.set_capacity(
        match space(u.get_volume().as_str()) {
            Some((n, f)) => format!(
                "Занято {} из {}   ·   Свободно {}",
                size(n.saturating_sub(f)),
                size(n),
                size(f)
            ),
            None => "Диск недоступен".into(),
        }
        .into(),
    );
}
impl State {
    fn cleaning(&self, u: &Hub) {
        let dirs = roots();
        u.set_cleanup(rows(
            (0..4)
                .map(|i| {
                    let b = self.batches.get(i);
                    let enabled = i < 2 && b.is_some_and(|b| !b.files.is_empty());
                    ToolRow {
                        title: TARGETS[i].into(),
                        detail: if i < 2 {
                            dirs[i].display().to_string()
                        } else {
                            if i == 2 {
                                "Ярлыки · только просмотр"
                            } else {
                                "Кэш запуска · только просмотр"
                            }
                            .to_owned()
                        }
                        .into(),
                        value: b
                            .map(|b| {
                                if b.missed > 0 && b.total == 0 && b.files.is_empty() {
                                    "Недоступно".into()
                                } else {
                                    size(if i < 2 { b.total } else { b.bytes })
                                }
                            })
                            .unwrap_or_else(|| "—".into())
                            .into(),
                        selected: enabled && self.selected[i],
                        enabled,
                        ..Default::default()
                    }
                })
                .collect(),
        ));
        let bytes: u64 = self
            .batches
            .iter()
            .take(2)
            .enumerate()
            .filter(|(i, _)| self.selected[*i])
            .map(|(_, b)| b.bytes)
            .sum();
        u.set_clean_note(
            if self.selected.contains(&true) {
                format!(
                    "Выбрано до {} вместе с подпапками. Занятые файлы останутся.",
                    size(bytes)
                )
            } else {
                "Включи нужные папки Temp. Размер справа включает подпапки.".to_string()
            }
            .into(),
        );
    }
    fn options(&self, u: &Hub) {
        let saved = t::saved();
        u.set_saved_tweaks(saved);
        let mut v = (0..6)
            .map(|i| {
                let now = &self.current[i];
                let goal = t::GOAL[i];
                let enabled = !saved && !now.is_empty() && now != goal;
                let mut value = t::label(i, now);
                if now == goal {
                    value.push_str("  ·  Уже задано")
                } else if !now.is_empty() {
                    value.push_str(&format!("   →   {}", t::label(i, goal)))
                }
                ToolRow {
                    title: t::NAMES[i].into(),
                    value: value.into(),
                    detail: t::DETAILS[i].into(),
                    selected: enabled && self.choices[i],
                    enabled,
                    ..Default::default()
                }
            })
            .collect::<Vec<_>>();
        v.extend(t::LINKS.iter().map(|&(name, note, _)| ToolRow {
            title: name.into(),
            detail: note.into(),
            ..Default::default()
        }));
        u.set_tweaks(rows(v))
    }
}
pub fn install(ui: &Hub) {
    let weak = ui.as_weak();
    let shared = Arc::new(Mutex::new(State::default()));

    ui.on_maintain(move |action, index| handle(&weak, &shared, action, index));
}
fn handle(
    weak: &slint::Weak<Hub>,
    shared: &Arc<Mutex<State>>,

    action: slint::SharedString,
    index: i32,
) {
    let Some(u) = weak.upgrade() else { return };
    let i = index as usize;
    let cmd = action.as_str();
    let mut state = shared.lock().unwrap();
    let w = u.as_weak();
    let data = shared.clone();
    if cmd == "hide" {
        for (_, cancel) in state.running.drain() {
            cancel.store(1, Ordering::Relaxed);
        }
        u.set_scanning(false);
        return;
    }
    if cmd == "page" {
        u.set_reviewing(false);
        u.set_candidates(Default::default());
    }
    if cmd == "drive" || cmd == "page" && i == 6 || cmd == "scan" {
        let list = disks();
        let pos = list.iter().position(|v| v == u.get_volume().as_str());
        let n = pos.map_or(0, |p| (p + usize::from(cmd == "drive")) % list.len());
        let Some(disk) = list.get(n).cloned() else {
            u.set_capacity("Нет доступных дисков".into());
            return;
        };
        u.set_volume(disk.as_str().into());
        capacity(&u);
        if cmd == "page" && !u.get_checking() {
            state.cleaning(&u);
            let weak = u.as_weak();
            let _ = weak.upgrade_in_event_loop(|ui| {
                if ui.get_page() == 6 && !ui.get_reviewing() {
                    ui.invoke_maintain("preview".into(), 0)
                }
            });
        }
        let busy = state.running.contains_key(&disk);
        if cmd == "scan" && busy {
            if let Some(flag) = state.running.remove(&disk) {
                flag.store(1, Ordering::Relaxed);
            }
            u.set_scanning(false);
            if let Some((s, note)) = state.volumes.get(&disk) {
                display_scan(&u, s.clone());
                u.set_scan_note(note.as_str().into())
            } else {
                u.set_scan_note("Остановлено · неполные данные".into())
            }
            return;
        }
        u.set_scanning(busy);
        if let Some((s, note)) = state.volumes.get(&disk) {
            display_scan(&u, s.clone());
            u.set_scan_note(note.as_str().into());
            if cmd != "scan" && !busy {
                return;
            }
        } else {
            u.set_bars(Default::default());
            u.set_largest(Default::default());
        }
        u.set_scan_note("Чтение метаданных…".into());
        if busy {
            return;
        }
        let seq = Arc::new(AtomicU64::new(0));
        state.running.insert(disk.clone(), seq.clone());
        u.set_scanning(true);
        thread::spawn(move || {
            let started = std::time::Instant::now();
            let mut last = started;
            let s = scan(disk.as_ref(), |snapshot| {
                if seq.load(Ordering::Relaxed) != 0 {
                    return false;
                }
                if last.elapsed().as_millis() < 800 {
                    return true;
                }
                last = std::time::Instant::now();
                let partial = snapshot.clone();
                let count = partial.count;
                let check = seq.clone();
                let key = disk.clone();
                w.upgrade_in_event_loop(move |u| {
                    if check.load(Ordering::Relaxed) == 0 && u.get_volume().as_str() == key {
                        display_scan(&u, partial);
                        u.set_scan_note(format!("Сканирование · файлов {count}").into())
                    }
                })
                .is_ok()
            });
            let note = format!(
                "{} · {:.1} с · {} файлов · пропущено {}",
                chrono::Local::now().format("%H:%M:%S"),
                started.elapsed().as_secs_f32(),
                s.count,
                s.missed
            );
            let _ = w.upgrade_in_event_loop(move |u| {
                if seq.load(Ordering::Relaxed) != 0 {
                    return;
                }
                let mut state = data.lock().unwrap();
                state.running.remove(&disk);
                if u.get_volume().as_str() == disk {
                    display_scan(&u, s.clone());
                    u.set_scan_note(note.as_str().into());
                    u.set_scanning(false);
                    capacity(&u);
                }
                state.volumes.insert(disk, (s, note));
            });
        });
        return;
    }
    match cmd {
        "reveal" => {
            if let Some(row) = u.get_largest().row_data(i) {
                let _ = Command::new("explorer.exe")
                    .arg("/select,")
                    .arg(row.detail.as_str())
                    .spawn();
            }
        }
        "preview" if !u.get_checking() => {
            if u.get_reviewing() {
                u.set_reviewing(false);
                u.set_candidates(Default::default());
                state.cleaning(&u);
                return;
            }
            u.set_checking(true);
            state.selected = [false; 2];

            state.cleaning(&u);
            u.set_clean_note("Считаю объём Temp и всех подпапок…".into());
            thread::spawn(move || {
                let dirs = roots();
                let batches = (0..4)
                    .map(|i| {
                        if i == 1
                            && dirs[i]
                                .as_os_str()
                                .eq_ignore_ascii_case(dirs[0].as_os_str())
                        {
                            Batch::default()
                        } else {
                            collect(i, &dirs[i], true)
                        }
                    })
                    .collect();
                let _ = w.upgrade_in_event_loop(move |u| {
                    let mut s = data.lock().unwrap();
                    s.batches = batches;
                    s.cleaning(&u);
                    u.set_checking(false)
                });
            });
        }
        "select"
            if i < 2
                && !u.get_reviewing()
                && !u.get_checking()
                && state
                    .batches
                    .get(i)
                    .is_some_and(|b| b.bytes > 0 || !b.files.is_empty()) =>
        {
            state.selected[i] = !state.selected[i];
            state.cleaning(&u)
        }
        "file" | "all" if u.get_reviewing() => {
            let list = u.get_candidates();
            let all = cmd == "all";
            let target = !list.iter().all(|r| r.selected);
            for n in 0..list.row_count() {
                if all || n == i {
                    if let Some(mut item) = list.row_data(n) {
                        item.selected = if all { target } else { !item.selected };
                        list.set_row_data(n, item);
                    }
                }
            }
            let count = list.iter().filter(|r| r.selected).count();
            u.set_clean_note(
                format!(
                    "Выбрано {count} из {}. Удаление необратимо.",
                    list.row_count()
                )
                .into(),
            );
        }
        "clean" | "full" if !u.get_checking() => {
            let selected = state.selected;
            if !selected.contains(&true) {
                u.set_clean_note("Выбери папку переключателем справа от её размера.".into());
                return;
            }
            if !u.get_reviewing() {
                let mut files = vec![];
                let mut total = 0;
                for j in 0..2 {
                    if selected[j] {
                        total += state.batches[j].bytes;
                        for f in &state.batches[j].files {
                            files.push(ToolRow {
                                title: f.path.display().to_string().into(),
                                selected: cmd == "full",
                                ..Default::default()
                            })
                        }
                    }
                }
                u.set_clean_note(
                    format!(
                        "Всего {} · {}. Отмеченные файлы всех типов будут удалены без корзины.",
                        files.len(),
                        size(total)
                    )
                    .into(),
                );
                u.set_candidates(rows(files));
                u.set_reviewing(true);
                return;
            }
            let list = u.get_candidates();
            if !list.iter().any(|r| r.selected) {
                u.set_clean_note("Сначала отметь файлы.".into());
                return;
            }
            let mut batches = std::mem::take(&mut state.batches);
            let mut picks = list.iter();
            for j in 0..2 {
                if selected[j] {
                    batches[j]
                        .files
                        .retain(|_| picks.next().is_some_and(|r| r.selected));
                }
            }
            state.selected = [false; 2];
            u.set_reviewing(false);
            u.set_candidates(Default::default());
            u.set_checking(true);
            state.cleaning(&u);
            u.set_clean_note("Очистка…".into());
            thread::spawn(move || {
                let (mut count, mut bytes, mut skipped) = (0, 0, 0);
                for j in 0..2 {
                    if selected[j] {
                        let (n, b) = erase(j, &batches[j]);
                        count += n;
                        bytes += b;
                        skipped += batches[j].files.len() - n;
                    }
                }
                drop(batches);
                let dirs = roots();
                let refreshed = (0..4)
                    .map(|i| {
                        if i == 1
                            && dirs[i]
                                .as_os_str()
                                .eq_ignore_ascii_case(dirs[0].as_os_str())
                        {
                            Batch::default()
                        } else {
                            collect(i, &dirs[i], true)
                        }
                    })
                    .collect();
                let _ = w.upgrade_in_event_loop(move |u| {
                    let mut state = data.lock().unwrap();
                    state.batches = refreshed;
                    state.cleaning(&u);
                    u.set_checking(false);
                    capacity(&u);
                    u.set_clean_note(
                        format!("Удалено {count} · {} · пропущено {skipped}", size(bytes)).into(),
                    )
                });
            });
        }
        "toggle"
            if !u.get_tuning()
                && i < 6
                && u.get_tweaks().row_data(i).is_some_and(|r| r.enabled) =>
        {
            state.choices[i] = !state.choices[i];
            state.options(&u);
            u.set_tune_note(
                format!(
                    "Выбрано изменений   {}",
                    state.choices.iter().filter(|&&b| b).count()
                )
                .into(),
            );
        }
        "link" if i >= 6 => {
            if let Some((_, _, uri)) = t::LINKS.get(i - 6) {
                let _ = Command::new("explorer.exe")
                    .arg(format!("ms-settings:{uri}"))
                    .spawn();
            }
        }
        "read" | "apply" | "page" if (cmd != "page" || i == 7) && !u.get_tuning() => {
            let apply = cmd == "apply";
            let undo = u.get_saved_tweaks();
            if apply && !undo && !state.choices.contains(&true) {
                u.set_tune_note("Сначала выбери параметры.".into());
                return;
            }
            u.set_tuning(true);
            u.set_tune_note("Проверяю параметры Windows…".into());
            let old = state.current.clone();
            let flags = state.choices;
            thread::spawn(move || {
                let note = if apply {
                    match t::change(&old, flags, undo) {
                        Ok(n) => format!(
                            "Изменено {n}. Для части настроек перезапусти игру или войди в Windows заново."
                        ),
                        Err(e) => format!("Остановлено · {e}"),
                    }
                } else {
                    "Первые 6 настроек меняет EverHub с резервной копией. Остальные открываются в Windows.".to_owned()
                };
                let current = t::current();
                let _ = w.upgrade_in_event_loop(move |u| {
                    let mut s = data.lock().unwrap();
                    s.current = current;
                    s.choices = [false; 6];
                    s.options(&u);
                    u.set_tuning(false);
                    u.set_tune_note(note.into())
                });
            });
        }
        _ => {}
    }
}
