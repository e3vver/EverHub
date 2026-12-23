use crate::core::*;
use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use winreg::{RegKey, enums::HKEY_CURRENT_USER};
#[cfg(not(test))]
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(test)]
const RUN: &str = r"Software\EverHubRunUnitTest_43cc8fce";
const HOST: &str = r"Software\Google\Chrome\NativeMessagingHosts\app.everhub";
pub const ORIGIN: &str = "chrome-extension://mibmjcjhpgipkmhojjoehnkagghaodha/";
pub fn data() -> PathBuf {
    PathBuf::from(env::var_os("APPDATA").unwrap()).join("EverHub")
}
fn command() -> Result<String> {
    Ok(format!("\"{}\" --tray", env::current_exe()?.display()))
}
pub fn registered(start: bool) -> bool {
    let key = if start { RUN } else { HOST };
    let name = if start { "EverHub" } else { "" };
    let val = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(key)
        .and_then(|k| k.get_value::<String, _>(name))
        .ok();
    val.is_some()
        && val
            == if start {
                command().ok()
            } else {
                Some(data().join("host.json").display().to_string())
            }
}
pub fn register(start: bool) -> Result<()> {
    let key = if start { RUN } else { HOST };
    let name = if start { "EverHub" } else { "" };
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(key)?;
    if registered(start) {
        k.delete_value(name)?;
    } else if start {
        k.set_value(name, &command()?)?;
    } else {
        let file = data().join("host.json");
        fs::write(
            &file,
            serde_json::to_vec(
                &serde_json::json!({"name":"app.everhub","description":"EverHub","path":env::current_exe()?,"type":"stdio","allowed_origins":[ORIGIN]}),
            )?,
        )?;
        k.set_value(name, &file.display().to_string())?;
    }
    Ok(())
}
pub fn load() -> Result<Config> {
    let file = data().join("settings.json");
    if file.try_exists()? {
        let mut c: Config = serde_json::from_slice(&fs::read(file)?)?;
        for r in &mut c.rules {
            *r = r.validated()?;
        }
        return Ok(c);
    }
    Ok(Config::initial(downloads()?))
}
pub fn downloads() -> Result<PathBuf> {
    let path = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders")
        .and_then(|k| k.get_value::<String, _>("{374DE290-123F-4565-9164-39C4925E467B}"))
        .unwrap_or_else(|_| r"%USERPROFILE%\Downloads".into());
    Ok(path
        .replace("%USERPROFILE%", &env::var("USERPROFILE")?)
        .into())
}
pub fn save(c: &Config) -> Result<()> {
    let file = data().join("settings.json");
    let tmp = file.with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(c)?)?;
    fs::rename(tmp, file)?;
    Ok(())
}
pub fn native() -> Result<()> {
    use std::os::windows::io::FromRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n: i32) -> *mut std::ffi::c_void;
    }
    let stream = |n| -> Result<fs::File> {
        let h = unsafe { GetStdHandle(n) };
        if h.is_null() || h as isize == -1 {
            return Err("Нет канала".into());
        }
        Ok(unsafe { fs::File::from_raw_handle(h) })
    };
    let mut input = stream(-10)?;
    let mut output = stream(-11)?;
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let len = u32::from_le_bytes(size) as usize;
    if len > 65536 {
        return Err("Размер".into());
    }
    let mut buf = vec![0; len];
    input.read_exact(&mut buf)?;
    let msg: serde_json::Value = serde_json::from_slice(&buf)?;
    let c = load()?;
    let dir = if c.enabled && registered(false) {
        c.target(Path::new(msg["name"].as_str().unwrap_or("")))
    } else {
        None
    };
    let out = serde_json::to_vec(&serde_json::json!({"dir":dir}))?;
    output.write_all(&(out.len() as u32).to_le_bytes())?;
    output.write_all(&out)?;
    Ok(())
}
