use crate::{core::Result, system::data};
use std::{
    fs,
    io::{Error, ErrorKind, Write},
    os::windows::process::CommandExt,
    process::Command,
    ptr::null_mut,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use winreg::{RegKey, enums::*};
pub const NAMES: [&str; 6] = [
    "Игровой режим",
    "Высокая производительность",
    "Задержка подменю",
    "Сворачивание и разворачивание",
    "Анимация меню",
    "Прозрачность Windows",
];
pub const DETAILS: [&str; 6] = [
    "HKCU\\Software\\Microsoft\\GameBar\\AutoGameModeEnabled   ·   приоритет игры",
    "powercfg /setactive 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c   ·   выше нагрев и расход энергии",
    "HKCU\\Control Panel\\Desktop\\MenuShowDelay   ·   при наведении мыши",
    "HKCU\\Control Panel\\Desktop\\WindowMetrics\\MinAnimate   ·   без перехода окна",
    "HKCU\\Control Panel\\Desktop\\UserPreferencesMask   ·   только эффект меню",
    "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\\EnableTransparency",
];
pub const LINKS: [(&str, &str, &str); 6] = [
    (
        "Выбор видеокарты",
        "Назначь игре производительный GPU, если есть несколько адаптеров.",
        "display-advancedgraphics",
    ),
    (
        "Оптимизация оконных игр",
        "Windows 11 · снижение задержки в совместимых играх DX10 и DX11.",
        "display-advancedgraphics",
    ),
    (
        "Аппаратное планирование GPU",
        "Сравни плавность в одной игре до и после перезагрузки. Зависит от драйвера.",
        "display-advancedgraphics",
    ),
    (
        "Фоновая запись",
        "Отключи запись прошедших моментов, если не нужны повторы.",
        "gaming-gamedvr",
    ),
    (
        "Частота обновления",
        "Проверь доступные Гц монитора. Влияет на вывод кадров.",
        "display-advanced",
    ),
    (
        "Автозагрузка",
        "Отключи ненужные фоновые приложения, которые занимают память и процессор.",
        "startupapps",
    ),
];
const HIGH: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
pub const GOAL: [&str; 6] = ["1", HIGH, "0", "0", "0", "0"];
fn reg(i: usize) -> (&'static str, &'static str) {
    if i == 0 {
        (r"Software\Microsoft\GameBar", "AutoGameModeEnabled")
    } else {
        (
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "EnableTransparency",
        )
    }
}
fn power(args: &[&str]) -> Result<String> {
    let cmd = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot")?)
        .join(r"System32\powercfg.exe");
    let o = Command::new(cmd)
        .args(args)
        .creation_flags(0x08000000)
        .output()?;
    if !o.status.success() {
        return Err("Схема недоступна".into());
    }
    Ok(String::from_utf8_lossy(&o.stdout).to_ascii_lowercase())
}
fn guid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
fn spi(i: usize, set: Option<u32>) -> Result<String> {
    let mut n = set.unwrap_or(0);
    let sz = std::mem::size_of::<ANIMATIONINFO>() as u32;
    let mut a = ANIMATIONINFO {
        cbSize: sz,
        iMinAnimate: n as i32,
    };
    let v = (&mut n as *mut u32).cast();
    let (op, arg, p) = match (i, set.is_some()) {
        (2, false) => (SPI_GETMENUSHOWDELAY, 0, v),
        (2, true) => (SPI_SETMENUSHOWDELAY, n, null_mut()),
        (3, w) => (
            if w {
                SPI_SETANIMATION
            } else {
                SPI_GETANIMATION
            },
            sz,
            (&mut a as *mut ANIMATIONINFO).cast(),
        ),
        (4, false) => (SPI_GETMENUANIMATION, 0, v),
        (4, true) => (SPI_SETMENUANIMATION, 0, n as usize as _),
        _ => return Err("Параметр неизвестен".into()),
    };
    if unsafe {
        SystemParametersInfoW(
            op,
            arg,
            p,
            if set.is_some() {
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE
            } else {
                0
            },
        )
    } == 0
    {
        return Err(Error::last_os_error().into());
    }
    Ok(if i == 3 {
        a.iMinAnimate.to_string()
    } else {
        n.to_string()
    })
}
fn read(i: usize) -> Result<String> {
    match i {
        0 | 5 => {
            let (k, v) = reg(i);
            match RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(k)
                .and_then(|k| k.get_value::<u32, _>(v))
            {
                Ok(n) if n <= 1 => Ok(n.to_string()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok("-".into()),
                _ => Err("Не удалось прочитать DWORD".into()),
            }
        }
        1 => power(&["/getactivescheme"])?
            .split_whitespace()
            .find(|s| guid(s))
            .map(String::from)
            .ok_or("Схема недоступна".into()),
        _ => spi(i, None),
    }
}
fn write(i: usize, value: &str) -> Result<()> {
    match i {
        0 | 5 => {
            let (k, v) = reg(i);
            let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(k)?;
            match value {
                "-" => key.delete_value(v)?,
                "0" | "1" => key.set_value(v, &value.parse::<u32>()?)?,
                _ => return Err("Неверное значение".into()),
            }
        }
        1 if guid(value) => {
            power(&["/setactive", value])?;
        }
        2..=4 if i == 2 || matches!(value, "0" | "1") => {
            spi(i, Some(value.parse()?))?;
        }
        _ => return Err("Недопустимый параметр".into()),
    }
    if read(i)? != value {
        return Err("Windows не приняла значение".into());
    }
    Ok(())
}
pub fn label(i: usize, v: &str) -> String {
    match (i, v) {
        (_, "") => "Недоступно".into(),
        (_, "-") => "По умолчанию".into(),
        (1, HIGH) => "Высокая".into(),
        (1, "381b4222-f694-41f0-9685-ff5bb260df2e") => "Баланс".into(),
        (1, _) => {
            let name = RegKey::predef(HKEY_LOCAL_MACHINE)
                .open_subkey(format!(
                    r"SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes\{v}"
                ))
                .and_then(|k| k.get_value::<String, _>("FriendlyName"))
                .unwrap_or_default();
            if name.is_empty() || name.starts_with('@') {
                format!("{}…", v.chars().take(8).collect::<String>())
            } else if name.chars().count() > 16 {
                format!("{}…", name.chars().take(15).collect::<String>())
            } else {
                name
            }
        }
        (2, _) => format!("{v} мс"),
        (_, "0") => "Выкл. (0)".into(),
        _ => "Вкл. (1)".into(),
    }
}
pub type State = [String; 6];
pub fn current() -> State {
    let mut s = std::array::from_fn(|i| read(i).unwrap_or_default());
    if !power(&["/list"]).is_ok_and(|s| s.contains(HIGH)) {
        s[1].clear()
    }
    s
}
fn backup() -> std::path::PathBuf {
    data().join("performance-v1.json")
}
pub fn saved() -> bool {
    backup().exists()
}
pub fn change(old: &State, selected: [bool; 6], undo: bool) -> Result<usize> {
    let path = backup();
    let entries: Vec<(usize, String)> = if undo {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        let mut changes = Vec::new();
        for i in 0..6 {
            if selected[i] && !old[i].is_empty() && old[i] != GOAL[i] {
                if read(i)? != old[i] {
                    return Err("Настройки изменились. Обнови список".into());
                }
                changes.push((i, old[i].clone()))
            }
        }
        if changes.is_empty() {
            return Ok(0);
        }
        fs::create_dir_all(data())?;
        let json = serde_json::to_vec_pretty(&changes)?;
        let mut file = fs::File::create_new(&path)?;
        file.write_all(&json)?;
        file.sync_all()?;
        changes
    };
    let mut done = 0;
    for (i, previous) in entries {
        let goal = *GOAL.get(i).ok_or("Копия повреждена")?;
        let now = read(i)?;
        let (from, to) = if undo {
            (goal, previous.as_str())
        } else {
            (previous.as_str(), goal)
        };
        if now == to {
            continue;
        }
        if now != from {
            return Err(format!("{} уже изменено извне. Копия сохранена", NAMES[i]).into());
        }
        write(i, to).map_err(|e| format!("{} · {e}", NAMES[i]))?;
        done += 1
    }
    if undo {
        fs::remove_file(path)?
    }
    Ok(done)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only() {
        let s = current();
        assert!(s[2].parse::<u32>().is_ok());
        assert!(guid(&read(1).unwrap()));
        assert!(!guid("--invalid"));
        assert!(!s[3].is_empty() && !s[4].is_empty());
    }
}
