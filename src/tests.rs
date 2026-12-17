use super::*;
use std::{sync::mpsc, thread, time::Duration};
#[test]
fn existing_files_are_previewed_then_checked_again() {
    let root = std::env::temp_dir().join(format!("everhub-preview-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let p = |s: &str| root.join(s);
    let mut c = Config::initial(root.clone());
    c.rules[1].active = false;
    fs::create_dir(p("inside")).unwrap();
    for path in [
        "one.mp3",
        "two.wav",
        "inside/other.wav",
        "off.mp4",
        "u.unknown",
        "busy.png",
        "busy.png.part",
        "temp.crdownload",
    ] {
        fs::write(p(path), "test").unwrap();
    }
    let preview = plan(&c).unwrap();
    assert_eq!(preview.len(), 2);
    assert!(p("one.mp3").exists());
    fs::write(p("two.wav"), "changed").unwrap();
    fs::write(p("new.wav"), "late").unwrap();
    assert_eq!(
        preview
            .into_iter()
            .map(Planned::apply)
            .filter(Result::is_ok)
            .count(),
        1
    );
    assert!(p("Мультимедиа/Музыка/one.mp3").exists());
    for path in [
        "two.wav",
        "inside/other.wav",
        "off.mp4",
        "new.wav",
        "busy.png",
    ] {
        assert!(p(path).exists());
    }
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn config_and_rules() {
    let mut c = Config::initial("D:/Files".into());
    let input = std::path::Path::new("x.Mp3");
    assert_eq!(c.target(input), Some("Мультимедиа/Музыка"));
    c.rules.insert(
        0,
        Rule::new("Песни", ".mp3, wav", "Личное/Все/Песни", true).unwrap(),
    );
    let mut c: Config = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
    assert_eq!(c.target(input), Some("Личное/Все/Песни"));
    c.rules[0].active = false;
    assert_eq!(c.target(input), Some("Мультимедиа/Музыка"));
    for path in [
        "..", "../x", "D:/root", "x/./f", "con.txt", "aux", "folder/", "/path", "x:stream", "foo.",
    ] {
        assert!(Rule::new("Rule", "mp3", path, true).is_err(), "{path}");
    }
    assert!(Rule::new("Rule", "crdownload", "folder", true).is_err());
}
#[test]
fn isolated_run_registry() {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let key = r"Software\EverHubRunUnitTest_43cc8fce";
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    assert!(hk.open_subkey(key).is_err());
    register(true).unwrap();
    assert!(registered(true));
    let value: String = hk.open_subkey(key).unwrap().get_value("EverHub").unwrap();
    assert!(value.ends_with("\" --tray"));
    register(true).unwrap();
    assert!(!registered(true));
    hk.delete_subkey(key).unwrap();
}
#[test]
fn actual_windows_events() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = std::env::temp_dir().join(format!("everhub-test-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let p = |s: &str| root.join(s);
    fs::write(p("old.mp3"), "old").unwrap();
    let mut c = Config::initial(root.clone());
    c.enabled = true;
    let (tx, rx) = mpsc::channel();
    let monitor = watch(c, move |s, _| tx.send(s).unwrap()).unwrap();
    let wait = || println!("{}", rx.recv_timeout(Duration::from_secs(5)).unwrap());
    let start = std::time::Instant::now();
    fs::write(p("song.MP3"), "one").unwrap();
    wait();
    println!("latency {:?}", start.elapsed());
    let dest = p("Мультимедиа/Музыка/song.MP3");
    assert_eq!(fs::read(&dest).unwrap(), b"one");
    assert!(!p("song.MP3").exists());
    fs::write(p("song.MP3"), "two").unwrap();
    wait();
    assert_eq!(fs::read(&dest).unwrap(), b"one");
    assert!(!p("song.MP3").exists());
    assert_eq!(
        fs::read(p("Мультимедиа/Музыка/song (1).MP3")).unwrap(),
        b"two"
    );
    fs::write(p("video.mp4.crdownload"), "video").unwrap();
    thread::sleep(Duration::from_millis(480));
    fs::rename(p("video.mp4.crdownload"), p("video.mp4")).unwrap();
    wait();
    assert!(p("Мультимедиа/Видео/video.mp4").exists());
    let f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(p("lock.wav"))
        .unwrap();
    f.set_len(10).unwrap();
    thread::sleep(Duration::from_millis(600));
    assert!(p("lock.wav").exists());
    drop(f);
    wait();
    assert!(p("old.mp3").exists());
    assert!(p("Мультимедиа/Музыка/lock.wav").exists());
    drop(monitor);
    fs::write(p("paused.mp3"), "after").unwrap();
    thread::sleep(Duration::from_millis(450));
    assert!(p("paused.mp3").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn canvas_routes_survive_reload_and_drive_moves() {
    let root = std::env::temp_dir().join(format!("ever-canvas-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let node = |kind, value: &str, link| PointNode {
        kind,
        x: 40,
        y: 87,
        value: value.into(),
        link,
        attached: true,
    };
    let mut nodes = vec![
        node(0, "", -1),
        node(1, "mp4", 2),
        node(2, "Мультимедиа/Видео", -1),
        node(1, "mp3 wav", 4),
        node(2, "Мультимедиа/Музыка", -1),
    ];
    let build = |v: Vec<PointNode>| Rule::graph("Медиа", true, v);
    let r = build(nodes.clone()).unwrap();
    let json = serde_json::to_string(&r).unwrap();
    let mut c = Config {
        root: root.clone(),
        enabled: true,
        rules: vec![
            serde_json::from_str::<Rule>(&json)
                .unwrap()
                .validated()
                .unwrap(),
        ],
    };
    assert_eq!(c.rules[0].nodes[2].x, 40);
    for (name, folder) in [
        ("clip.MP4", "Мультимедиа/Видео"),
        ("track.mp3", "Мультимедиа/Музыка"),
    ] {
        fs::write(root.join(name), name).unwrap();
        assert_eq!(c.target(&root.join(name)), Some(folder));
    }
    let plan = plan(&c).unwrap();
    assert_eq!(plan.len(), 2);
    for job in plan {
        let _ = job.apply();
    }
    assert!(root.join("Мультимедиа/Видео/clip.MP4").is_file());
    assert!(root.join("Мультимедиа/Музыка/track.mp3").is_file());
    nodes[1].link = 4;
    assert!(build(nodes.clone()).is_err());
    nodes[1].link = 2;
    nodes[3].value = "MP4".into();
    assert!(build(nodes.clone()).is_err());
    nodes[3].value = "mp3".into();
    nodes[3].attached = false;
    assert!(build(nodes).is_err());
    c.rules[0].active = false;
    assert!(c.target(&root.join("clip.mp4")).is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn defaults_replace_custom_rules_and_preserve_root() {
    let root = std::env::temp_dir();
    let mut c = Config::initial(root.clone());
    c.enabled = true;
    c.rules.retain(|r| r.title != "Архивы");
    c.rules
        .insert(0, Rule::new("Mods", "jar", "Моды", true).unwrap());
    c.rules[1].active = false;
    c.reset_rules();
    c.reset_rules();
    assert_eq!(c.rules.len(), 6);
    assert!(c.rules.iter().all(|r| r.title != "Mods"));
    assert!(c.rules[1].active);
    assert_eq!(c.target(&root.join("file.zip")), Some("Архивы"));
    assert_eq!(c.root, root);
    assert!(c.enabled);
}
