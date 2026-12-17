use super::*;
use std::cell::Cell;

#[test]
fn zen_without_size_needs_observed_move_and_recent_download() -> Result<()> {
    let root = std::env::temp_dir().join(format!("ever-zen-{}", std::process::id()));
    fs::create_dir(&root)?;
    let src = root.join("Installer.exe");
    let dst = root.join("Программы").join("Installer.exe");
    fs::create_dir(dst.parent().unwrap())?;
    fs::write(&dst, "sample")?;
    let mut c = Change::new(&src, &dst)?;
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE moz_annos(id INTEGER PRIMARY KEY,place_id,anno_attribute_id,content,dateAdded);
    CREATE TABLE moz_anno_attributes(id INTEGER PRIMARY KEY,name);
    CREATE TABLE moz_historyvisits(place_id,visit_type,visit_date);
    INSERT INTO moz_anno_attributes VALUES(1,'downloads/destinationFileURI'),(2,'downloads/metaData');")?;
    let date = (c.stamp / 10) as i64 - 11_644_473_600_000_000;
    db.execute(
        "INSERT INTO moz_annos VALUES(1,1,1,?,?)",
        params![Url::from_file_path(src).unwrap().to_string(), date],
    )?;
    db.execute(
        "INSERT INTO moz_historyvisits VALUES(1,7,?)",
        [date - 700_000],
    )?;
    let count = |change: &Change| {
        matches(&db, BROWSERS[0], std::slice::from_ref(change))
            .unwrap()
            .len()
    };
    assert_eq!(count(&c), 0);
    c.observed = true;
    assert_eq!(count(&c), 1);
    db.execute("UPDATE moz_annos SET dateAdded=dateAdded-6000000", [])?;
    assert_eq!(count(&c), 0);
    db.execute("UPDATE moz_annos SET dateAdded=?", [date])?;
    db.execute("UPDATE moz_historyvisits SET visit_type=1", [])?;
    assert_eq!(count(&c), 0);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn temporary_names_are_safe() -> Result<()> {
    let root = std::env::temp_dir().join(format!("ever-link-{}", std::process::id()));
    fs::create_dir(&root)?;
    let src = root.join("sample.txt");
    let dst = root.join("sorted.txt");
    fs::write(&src, "data")?;
    fs::hard_link(&src, &dst)?;
    let mut c = Change::new(&src, &dst)?;
    c.link = Some(identity(&info(&attr(&dst)?)?));
    assert!(linked(&src));
    assert!(c.valid());
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE jobs(id INTEGER PRIMARY KEY, data TEXT)")?;
    db.execute("INSERT INTO jobs VALUES(1,?)", [serde_json::to_string(&c)?])?;
    assert_eq!(migrate(&db)?, vec![dst.clone()]);
    assert_eq!(migrate(&db)?, vec![dst.clone()]);
    assert!(!src.exists());
    assert_eq!(fs::read(&dst)?, b"data");
    fs::write(&src, "different")?;
    assert!(!c.valid());
    c.finish_link()?;
    assert_eq!(fs::read(&src)?, b"different");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn offline_databases() -> Result<()> {
    assert!(!running()?.is_empty());
    let base = std::env::temp_dir().join(format!("ever-db-{}", std::process::id()));
    fs::create_dir(&base)?;
    let src = base.join("Тест с #.mp3");
    let dst = base.join("Музыка").join("Тест с #.mp3");
    fs::create_dir(dst.parent().unwrap())?;
    fs::write(&dst, "demo")?;
    let changes = vec![Change::new(&src, &dst)?];
    let backup = base.join("backups");
    for b in BROWSERS {
        let dir = base.join(b.name).join("Default");
        fs::create_dir_all(&dir)?;
        let path = dir.join(if b.gecko { "places.sqlite" } else { "History" });
        let db = Connection::open(&path)?;
        let fmt = |p: &Path| {
            if b.gecko {
                Url::from_file_path(p).unwrap().to_string()
            } else {
                p.display().to_string()
            }
        };
        let old = fmt(&src);
        let sql = if b.gecko {
            db.execute_batch("PRAGMA journal_mode=WAL;
 CREATE TABLE moz_annos(id INTEGER PRIMARY KEY,place_id,anno_attribute_id,content,dateAdded);
 CREATE TABLE moz_historyvisits(place_id,visit_type,visit_date);
 CREATE TABLE moz_anno_attributes(id INTEGER PRIMARY KEY,name);
 INSERT INTO moz_anno_attributes VALUES(1,'downloads/destinationFileURI'),(2,'downloads/metaData');
 INSERT INTO moz_annos(id,place_id,anno_attribute_id,content) VALUES(2,1,2,'{\"state\":1,\"fileSize\":4}'),(4,3,2,'{\"state\":2,\"fileSize\":4}'),(6,5,2,'{\"state\":1,\"fileSize\":5}');")?;
            db.execute(
                "INSERT INTO moz_annos(id,place_id,anno_attribute_id,content) VALUES(1,1,1,?1),(3,3,1,?1),(5,5,1,?1)",
                [&old],
            )?;
            "SELECT content FROM moz_annos WHERE id=?"
        } else {
            db.execute_batch("CREATE TABLE downloads(id INTEGER PRIMARY KEY,current_path TEXT,target_path TEXT,state INTEGER,received_bytes INTEGER);")?;
            db.execute(
                "INSERT INTO downloads VALUES(1,?1,?1,1,4),(3,?1,?1,0,4),(5,?1,?1,1,5)",
                [&old],
            )?;
            "SELECT current_path FROM downloads WHERE id=? AND current_path=target_path"
        };
        let read =
            |db: &Connection, id: i32| db.query_row(sql, [id], |r| r.get::<_, String>(0)).unwrap();
        assert!(sync_profile(&path, b, &changes, &backup, || true).is_err());
        drop(db);
        assert!(sync_profile(&path, b, &changes, &backup, || false).is_err());
        let count = Cell::new(0);
        assert!(
            sync_profile(&path, b, &changes, &backup, || {
                count.set(count.get() + 1);
                count.get() < 3
            })
            .is_err()
        );
        assert_eq!(read(&Connection::open(&path)?, 1), old);
        assert_eq!(sync_profile(&path, b, &changes, &backup, || true)?, 1);
        let db = Connection::open(&path)?;
        assert_eq!(read(&db, 1), fmt(&dst));
        assert_eq!(read(&db, 3), old);
        assert_eq!(read(&db, 5), old);
        let copy = Connection::open(backup.join(b.name).join("Default/before.sqlite"))?;
        assert_eq!(read(&copy, 1), old);
        println!("{} OK", b.name);
    }
    fs::remove_dir_all(base)?;
    Ok(())
}
