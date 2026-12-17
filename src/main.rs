#![windows_subsystem = "windows"]
mod activity;
mod browser;
mod core;
mod maintenance;
mod registry;
mod save_dialog;
mod storage;
mod story;
mod system;
mod tuning;
use crate::{core::*, system::*};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, fs, rc::Rc};
use tray_icon::{
    TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};
slint::slint! {#[edition = "1.19"] export {Hub, ToolRow, Item, Transfer, Node, RegistryRow, StoryRow} from "src/ui.slint";}
fn node(kind: i32, x: i32, y: i32) -> Node {
    Node {
        kind,
        x: x as f32,
        y: y as f32,
        link: -1,
        ..Default::default()
    }
}
fn transfer(label: String, path: Option<std::path::PathBuf>) -> Transfer {
    Transfer {
        destination: label.split_once('→').map_or("", |(_, d)| d.trim()).into(),
        label: label.split('→').next().unwrap_or("").trim().into(),
        path: path
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or_default()
            .into(),
    }
}

fn noise(x: f32, y: f32) -> f32 {
    fn hash(x: i32, y: i32) -> f32 {
        let n = (x as u32).wrapping_mul(0x9e3779b1) ^ (y as u32).wrapping_mul(0x85ebca77);
        let h = (n ^ (n >> 16)).wrapping_mul(0x7feb352d);
        (h ^ (h >> 15)) as f32 / u32::MAX as f32
    }
    let (i, j) = (x.floor() as i32, y.floor() as i32);
    let ease = |v: f32| v * v * (3. - 2. * v);
    let (u, v) = (ease(x - i as f32), ease(y - j as f32));
    let row = |k| hash(i, k) * (1. - u) + hash(i + 1, k) * u;
    row(j) * (1. - v) + row(j + 1) * v
}
fn fbm(mut x: f32, mut y: f32) -> f32 {
    let (mut value, mut amplitude) = (0., 0.54);
    for _ in 0..4 {
        value += amplitude * noise(x, y);
        (x, y) = (1.61 * x - 1.22 * y + 11., 1.22 * x + 1.61 * y + 3.);
        amplitude *= 0.48;
    }
    value
}
fn background(t: f32) -> slint::Image {
    const W: usize = 256;
    const H: usize = 144;
    let mut field = vec![0f32; W * H];
    for (i, p) in field.iter_mut().enumerate() {
        let x = (i % W) as f32 / W as f32;
        let y = (i / W) as f32 / H as f32;
        let warp = fbm(2.6 * x + t * 0.19, 2.1 * y - t * 0.12);
        let f = fbm(3. * x - t * 0.17, 3.8 * y + warp * 2.1 + t * 0.08);
        let d = y + 0.38 * x - 1.32 + 0.84 * warp;
        *p = 9. + (10. + 125. * f * f) * (0.34 + x * 0.86) / (1. + 22. * d * d);
    }
    let mut tmp = vec![0f32; W * H];
    for step in [1, W] {
        let size = if step == 1 { W } else { H };
        for (i, p) in tmp.iter_mut().enumerate() {
            let j = i / step % size;
            let at = |offset: isize| {
                field[i - j * step + j.saturating_add_signed(offset).min(size - 1) * step]
            };
            *p = (at(-2) + 4. * at(-1) + 6. * at(0) + 4. * at(1) + at(2)) / 16.;
        }
        std::mem::swap(&mut tmp, &mut field);
    }
    let mut pixels =
        slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new((W * 4) as u32, (H * 4) as u32);
    for (y, row) in pixels.make_mut_slice().chunks_exact_mut(W * 4).enumerate() {
        let a = y / 4 * W;
        let b = (y / 4 + 1).min(H - 1) * W;
        let f = (y % 4) as f32 * 0.25;
        let sample = |i| field[a + i] * (1. - f) + field[b + i] * f;
        let mut left: f32 = sample(0usize);
        for (x, chunk) in row.chunks_exact_mut(4).enumerate() {
            let right = sample((x + 1).min(W - 1));
            for (j, p) in chunk.iter_mut().enumerate() {
                let v = (left + (right - left) * j as f32 * 0.25).round() as u8;
                *p = slint::Rgb8Pixel::new(v, v, v);
            }
            left = right;
        }
    }
    slint::Image::from_rgb8(pixels)
}
struct State {
    pending: Vec<Planned>,
    c: Config,
    monitor: Option<Monitor>,
    indices: Vec<usize>,
}
fn refresh(ui: &Hub, state: &mut State, q: &str) {
    let c = &state.c;

    ui.set_source(c.root.display().to_string().into());
    ui.set_running(state.monitor.is_some());
    ui.invoke_story("source".into(), 0);
    ui.set_startup(registered(true));
    ui.set_bridge(registered(false));
    ui.set_sync_enabled(browser::enabled());
    ui.set_suggest(save_dialog::enabled());

    state.indices.clear();
    let mut rows = vec![];
    for (i, r) in c.rules.iter().enumerate() {
        let folders = r
            .routes()
            .map(|(_, d)| d)
            .collect::<Vec<_>>()
            .join("   ·   ");
        let extensions = r.routes().map(|(e, _)| e).collect::<Vec<_>>().join(" ");
        if !format!("{} {} {}", r.title, extensions, folders)
            .to_lowercase()
            .contains(&q.to_lowercase())
        {
            continue;
        }
        state.indices.push(i);
        rows.push(Item {
            title: r.title.as_str().into(),
            folder: folders.replace('/', " / ").into(),
            active: r.active,
        })
    }
    ui.set_rules(ModelRc::new(VecModel::from(rows)));
}
fn monitor(ui: &Hub, c: &Config) -> Result<Option<Monitor>> {
    if !c.enabled {
        return Ok(None);
    }
    let weak = ui.as_weak();
    Ok(Some(watch(c.clone(), move |s, path| {
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let mut rows = vec![transfer(s.clone(), path)];
            rows.extend(ui.get_history().iter().take(99));
            ui.set_history(ModelRc::new(VecModel::from(rows)));
            ui.set_status(s.into());
        });
    })?))
}
fn action(ui: &Hub, state: &mut State, cmd: &str, i: i32) -> Result<()> {
    let mut c = state.c.clone();
    let idx = ui.get_editing() as usize;
    let mut update = false;
    match cmd {
        "reveal" => {
            let row = ui
                .get_history()
                .row_data(i as usize)
                .ok_or("Запись недоступна")?;
            let path = std::path::Path::new(row.path.as_str());
            if !path.is_absolute() || !path.is_file() {
                return Err("Файл перемещён или удалён".into());
            }
            std::process::Command::new("explorer.exe")
                .arg("/select,")
                .arg(path)
                .spawn()?;
            return Ok(());
        }
        "exit" => return Ok(slint::quit_event_loop()?),
        "preview" => {
            state.pending = plan(&c)?;
            if state.pending.is_empty() {
                ui.set_status("Нет доступных файлов, подходящих под включённые правила.".into());
            } else {
                let mut groups = std::collections::BTreeMap::new();
                for item in &state.pending {
                    *groups.entry(&item.folder).or_insert(0) += 1;
                }
                let summary = groups
                    .iter()
                    .map(|(dir, n)| format!("{dir} ({n})"))
                    .collect::<Vec<_>>()
                    .join("   ·   ");
                ui.set_preview(
                    format!("К переносу файлов: {}\n{}", state.pending.len(), summary).into(),
                );
            }
            return Ok(());
        }
        "sort" => {
            ui.set_preview("".into());
            ui.set_sorting(true);
            ui.set_status("Перемещение файлов…".into());
            let weak = ui.as_weak();
            let pending = std::mem::take(&mut state.pending);
            std::thread::spawn(move || {
                let total = pending.len();
                let mut moved = 0;
                let mut lines = Vec::new();
                for item in pending {
                    let name = item
                        .file
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    match item.apply() {
                        Ok(p) => {
                            moved += 1;
                            lines.push(transfer(format!("{name} → {}", p.display()), Some(p)));
                        }
                        Err(e) => lines.push(transfer(format!("Пропущен {name} · {e}"), None)),
                    }
                }
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let rows = lines
                        .into_iter()
                        .rev()
                        .chain(ui.get_history().iter())
                        .take(100)
                        .collect::<Vec<_>>();
                    ui.set_history(ModelRc::new(VecModel::from(rows)));
                    ui.set_sorting(false);
                    ui.set_status(
                        format!(
                            "Перемещено: {moved} из {total}. Пропущено: {}.",
                            total - moved
                        )
                        .into(),
                    );
                });
            });
            return Ok(());
        }
        "edit" => {
            let n = if i < 0 {
                999999
            } else {
                state.indices[i as usize]
            };
            ui.set_editing(n as i32);
            let r = c.rules.get(n);
            ui.set_rule_active(r.is_none_or(|r| r.active));
            ui.set_name(r.map_or("", |r| &r.title).into());
            let mut list = vec![node(0, 30, 121), node(1, 247, 121), node(2, 515, 121)];
            list[1].link = 2;
            list[1].attached = true;
            if let Some(r) = r {
                list[1].value = r.ext.as_str().into();
                list[2].value = r.dir.as_str().into();
                if !r.nodes.is_empty() {
                    list = r
                        .nodes
                        .iter()
                        .map(|n| Node {
                            kind: n.kind,
                            x: n.x as f32,
                            y: n.y as f32,
                            value: n.value.as_str().into(),
                            link: n.link,
                            attached: n.attached,
                        })
                        .collect();
                }
            }
            ui.set_nodes(ModelRc::new(VecModel::from(list)));
            ui.invoke_home();
            ui.set_error("".into());
            return Ok(());
        }
        "delete" | "defaults" if ui.get_editing() < 0 => {
            let backup = data().join("previous-rules.json");
            match cmd {
                "delete" => {
                    let index = *state.indices.get(i as usize).ok_or("Правило не найдено")?;
                    if c.rules[index].title != ui.get_selected_title().as_str() {
                        return Err("Список правил изменился".into());
                    }
                    c.rules.remove(index);
                }
                _ => c.reset_rules(),
            }
            let tmp = backup.with_extension("tmp");
            fs::write(&tmp, serde_json::to_vec_pretty(&state.c.rules)?)?;
            fs::rename(tmp, backup)?;

            update = true;
        }
        "copy" => {
            ui.set_editing(999999);
            ui.set_name(format!("{} — копия", ui.get_name()).into());
            ui.set_error("".into());
            return Ok(());
        }
        "first" | "save" | "up" | "down" => {
            let r = Rule::graph(
                &ui.get_name(),
                ui.get_rule_active(),
                ui.get_nodes()
                    .iter()
                    .map(|n| PointNode {
                        kind: n.kind,
                        x: n.x.round() as i32,
                        y: n.y.round() as i32,
                        value: n.value.to_string(),
                        link: n.link,
                        attached: n.attached,
                    })
                    .collect(),
            )?;
            if idx < c.rules.len() {
                c.rules.remove(idx);
            }
            c.rules.insert(
                if cmd == "up" {
                    idx.saturating_sub(1)
                } else if cmd == "down" {
                    (idx + 1).min(c.rules.len())
                } else if cmd == "first" {
                    0
                } else {
                    idx.min(c.rules.len())
                },
                r,
            );
            update = true;
        }
        "toggle" => {
            let r = &mut c.rules[state.indices[i as usize]];
            r.active = !r.active;
            update = true;
        }
        "watch" => {
            c.enabled = !c.enabled;
            update = true;
        }
        "folder" => {
            if let Some(d) = rfd::FileDialog::new().set_directory(&c.root).pick_folder() {
                c.root = d;
                update = true;
            }
        }
        "startup" => register(true)?,
        "bridge" if registered(false) => register(false)?,
        "sync" => browser::toggle()?,
        "suggest" => save_dialog::toggle()?,

        "repair" => {
            browser::scan(&c)?;
            ui.set_sync_status("Проверяем совпадения…".into());
            return Ok(());
        }
        _ => {}
    }
    if update {
        let next = monitor(ui, &c)?;
        save(&c)?;
        state.monitor = next;
        state.c = c;
        ui.set_editing(-1);
        ui.set_query("".into());
    }
    refresh(ui, state, &ui.get_query());
    ui.set_status("".into());
    Ok(())
}
fn app() -> Result<()> {
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject},
    };
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let event = unsafe {
        let handle = CreateEventW(
            std::ptr::null(),
            0,
            0,
            wide("Local\\EverHub.Open.2").as_ptr(),
        );
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !std::env::args().any(|a| a == "--tray") {
                SetEvent(handle);
            }
            return Ok(());
        }
        handle as usize
    };
    fs::create_dir_all(data())?;
    let ui = Hub::new()?;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        while unsafe { WaitForSingleObject(event as _, INFINITE) } == 0 {
            if weak
                .upgrade_in_event_loop(|ui| {
                    ui.set_awake(true);
                    let _ = ui.show();
                    ui.window().set_minimized(false);
                    ui.window().request_redraw();
                })
                .is_err()
            {
                break;
            }
        }
    });
    ui.set_sky(background(0.));
    let graph = ui.as_weak();
    ui.on_modify(move |kind, x, y| {
        let Some(ui) = graph.upgrade() else { return };
        let mut list = ui.get_nodes().iter().collect::<Vec<_>>();
        if kind < 0 {
            let i = (-kind) as usize;
            if i >= list.len() {
                return;
            }
            list.remove(i);
            for n in &mut list {
                if n.link == i as i32 {
                    n.link = -1
                } else if n.link > i as i32 {
                    n.link -= 1
                }
            }
        } else {
            let mut n = node(kind.min(2), x as i32, y as i32);
            if kind == 3 {
                n.kind = 1;
                n.attached = true;
                n.link = list.len() as i32 + 1;
                list.push(n);
                list.push(node(2, x as i32 + 268, y as i32));
            } else {
                list.push(n)
            }
        }
        ui.set_nodes(ModelRc::new(VecModel::from(list)));
        ui.set_error("".into());
    });
    let graph = ui.as_weak();
    ui.on_drop_wire(move |x, y| {
        if let Some(ui) = graph.upgrade() {
            let model = ui.get_nodes();
            let idx = (0..model.row_count()).rev().find(|&i| {
                let n = model.row_data(i).unwrap();
                n.kind != 0 && (x - n.x).abs() < 25. && (y - n.y - 46.).abs() < 26.
            });
            if let Some(i) = idx {
                ui.invoke_join(i as i32)
            } else if let Some(n) = model.row_data(ui.get_wiring() as usize) {
                if (x - n.x - if n.kind == 0 { 146. } else { 206. }).abs() > 12.
                    || (y - n.y - 46.).abs() > 12.
                {
                    ui.set_wiring(-1)
                }
            }
        }
    });
    let graph = ui.as_weak();
    ui.on_new_branch(move || {
        if let Some(ui) = graph.upgrade() {
            let y = ui.get_nodes().iter().map(|n| n.y).fold(0., f32::max) + 128.;
            ui.set_dy(ui.get_dy().min(ui.get_menu_y() - y));
            ui.set_dx(ui.get_menu_x() - 247.);
            ui.invoke_modify(3, 247., y);
            let bottom = ui.get_menu_y() + 112.;
            if y + 92. - ui.get_nodes().row_data(0).unwrap().y < bottom - 90. {
                ui.invoke_home();
            }
            ui.set_menu(false);
            ui.set_wiring(-1);
        }
    });
    let graph = ui.as_weak();
    ui.on_arrange(move || {
        if let Some(ui) = graph.upgrade() {
            let model = ui.get_nodes();
            let mut count = [0; 3];
            for (i, mut n) in model.iter().enumerate() {
                let k = n.kind as usize;
                n.x = [30., 247., 515.][k];
                n.y = if k == 0 {
                    80. + 61.
                        * model
                            .iter()
                            .filter(|v| v.kind == 1)
                            .count()
                            .saturating_sub(1) as f32
                } else {
                    80. + count[k] as f32 * 122.
                };
                count[k] += 1;
                model.set_row_data(i, n);
            }
            ui.invoke_home();
        }
    });
    let graph = ui.as_weak();
    ui.on_center(move |w, h| {
        if let Some(ui) = graph.upgrade() {
            let nodes = ui.get_nodes();
            let bounds = nodes.iter().fold(
                [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
                |[l, t, r, b], n| {
                    [
                        l.min(n.x),
                        t.min(n.y),
                        r.max(n.x + if n.kind == 0 { 146. } else { 206. }),
                        b.max(n.y + 92.),
                    ]
                },
            );
            let [l, t, r, b] = bounds;
            if l <= r {
                ui.set_dx(((w - l - r) / 2.).max(26. - l));
                ui.set_dy(((h - t - b + 40.) / 2.).max(62. - t));
            }
        }
    });
    let clock = std::time::Instant::now();
    let weak = ui.as_weak();
    ui.on_tick(move || {
        if let Some(u) = weak.upgrade() {
            if u.window().is_visible() && !u.window().is_minimized() {
                u.set_sky(background(clock.elapsed().as_secs_f32() * 0.38));
            }
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(u) = weak.upgrade() {
            u.invoke_maintain("hide".into(), 0);
            u.set_awake(false);
        }
        slint::CloseRequestResponse::HideWindow
    });
    let mut c = load()?;
    activity::start();
    maintenance::install(&ui);
    registry::install(&ui);
    story::install(&ui);
    if let Err(e) = save_dialog::start() {
        browser::report_error(e.to_string())
    }
    let weak = ui.as_weak();
    if let Ok(paths) = browser::pending_paths() {
        let rows = paths
            .into_iter()
            .map(|p| transfer(p.display().to_string(), Some(p)))
            .collect::<Vec<_>>();
        ui.set_history(ModelRc::new(VecModel::from(rows)));
    }
    browser::start(move |status| {
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_sync_status(status.into()));
    })?;
    let m = match monitor(&ui, &c) {
        Ok(m) => {
            ui.set_status("".into());
            m
        }
        Err(e) => {
            ui.set_status(e.to_string().into());
            c.enabled = false;
            None
        }
    };
    let state = Rc::new(RefCell::new(State {
        pending: vec![],
        c,
        monitor: m,
        indices: vec![],
    }));
    refresh(&ui, &mut state.borrow_mut(), "");
    let weak = ui.as_weak();
    let s = state.clone();
    ui.on_action(move |cmd, i| {
        if let Some(ui) = weak.upgrade() {
            if let Err(e) = action(&ui, &mut s.borrow_mut(), &cmd, i) {
                ui.set_error(e.to_string().into());
                ui.set_status(e.to_string().into());
            }
        }
    });
    let weak = ui.as_weak();
    let s = state.clone();
    ui.on_search(move |q| {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui, &mut s.borrow_mut(), &q)
        }
    });
    let menu = Menu::new();
    let open = MenuItem::new("Открыть EverHub", true, None);
    let exit = MenuItem::new("Выход", true, None);
    menu.append_items(&[&open, &exit])?;
    let pixels = include_bytes!("icons/ever.rgba").to_vec();
    let _tray = TrayIconBuilder::new()
        .with_tooltip("EverHub")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_icon(tray_icon::Icon::from_rgba(pixels, 32, 32)?)
        .build()?;
    let weak = ui.as_weak();
    let quit = exit.id().clone();
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let close = e.id == quit;
        let _ = weak.upgrade_in_event_loop(move |u| {
            if close {
                let _ = slint::quit_event_loop();
            } else {
                u.set_awake(true);
                let _ = u.show();
                u.window().set_minimized(false);
            }
        });
    }));
    let weak = ui.as_weak();
    TrayIconEvent::set_event_handler(Some(move |e| {
        if matches!(
            e,
            TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            }
        ) {
            let _ = weak.upgrade_in_event_loop(|u| {
                u.set_awake(true);
                let _ = u.show();
                u.window().set_minimized(false);
            });
        }
    }));
    if !std::env::args().any(|a| a == "--tray") {
        ui.set_awake(true);
        ui.show()?;
    }
    slint::run_event_loop_until_quit()?;
    Ok(())
}
fn main() {
    if std::env::args().nth(1).as_deref() == Some(ORIGIN) {
        let _ = native();
        return;
    }
    if let Err(e) = app() {
        rfd::MessageDialog::new()
            .set_title("EverHub")
            .set_description(e.to_string())
            .show();
    }
}

#[cfg(test)]
mod tests;
