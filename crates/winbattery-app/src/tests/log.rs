use super::*;

fn scratch(name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "winbattery-devlog-{name}-{}-{stamp}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn rotating_writer_bounds_files_and_keeps_newest_lines() {
    let base = scratch("rotation");
    let path = base.join("nested").join("app-dev.log");
    let mut writer = RotatingWriter::new(path.clone(), 200, 3);
    for index in 0..120 {
        writer
            .write_line(&format!("line-{index:03} {}\n", "x".repeat(20)))
            .expect("write");
    }
    writer.flush();
    let newest = std::fs::read_to_string(&path).expect("newest log");
    assert!(
        newest.contains("line-119"),
        "newest lines retained: {newest}"
    );
    assert!(!newest.contains("line-000"), "oldest lines rotated away");
    for generation in 1..=3 {
        let rotated = rotated_path(&path, generation);
        assert!(rotated.exists(), "generation {generation} retained");
        assert!(std::fs::metadata(&rotated).expect("meta").len() <= 200 + 64);
    }
    assert!(!rotated_path(&path, 4).exists(), "generations bounded");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn rotating_writer_creates_missing_parent_and_recovers_after_rotation() {
    let base = scratch("parent");
    let path = base.join("deep").join("deeper").join("app-dev.log");
    let mut writer = RotatingWriter::new(path.clone(), 40, 2);
    writer
        .write_line("first line that is long\n")
        .expect("write");
    writer
        .write_line("second line that is long\n")
        .expect("write");
    writer.flush();
    assert!(rotated_path(&path, 1).exists());
    let _ = std::fs::remove_dir_all(&base);
}
