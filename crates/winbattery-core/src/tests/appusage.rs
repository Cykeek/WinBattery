use super::*;

fn row<'a>(usage: &'a AppUsage, name: &str) -> &'a AppUsageRow {
    usage
        .rows
        .iter()
        .find(|row| row.name == name)
        .expect("row present")
}

#[test]
fn ranks_by_cpu_and_splits_measured_drain() {
    let paths = HashMap::from([("a.exe".to_string(), r"C:\Apps\a\a.exe".to_string())]);
    let usage = attribute(
        vec![
            ("b.exe".into(), 300),
            ("a.exe".into(), 600),
            ("c.exe".into(), 100),
        ],
        &paths,
        1000.0,
        3_600_000,
    );
    assert_eq!(usage.rows[0].name, "a.exe");
    assert_eq!(usage.rows[1].name, "b.exe");

    assert_eq!(row(&usage, "a.exe").exe_path, r"C:\Apps\a\a.exe");
    assert!(row(&usage, "b.exe").exe_path.is_empty());

    assert!((row(&usage, "a.exe").energy_mwh - 600.0).abs() < 1e-6);
    assert!((row(&usage, "b.exe").energy_mwh - 300.0).abs() < 1e-6);
    assert!((row(&usage, "c.exe").energy_mwh - 100.0).abs() < 1e-6);
    assert!((row(&usage, "c.exe").share - 0.1).abs() < 1e-6);
    assert!(usage.estimated && usage.has_energy());
}

#[test]
fn caps_at_top_five() {
    let cpu = (0..9)
        .map(|i| (format!("{i}.exe"), (9 - i) as u64))
        .collect();
    let usage = attribute(cpu, &HashMap::new(), 0.0, 60_000);
    assert_eq!(usage.rows.len(), TOP_APPS);
    assert_eq!(usage.rows[0].name, "0.exe");
}

#[test]
fn no_cpu_time_yields_no_rows_and_no_energy_claim() {
    let usage = attribute(vec![], &HashMap::new(), 0.0, 60_000);
    assert!(usage.rows.is_empty());
    assert!(!usage.has_energy());
    assert!(usage.estimated, "still an attribution, even when empty");
}

#[test]
fn cpu_time_without_drain_is_shown_as_share_only() {
    let usage = attribute(
        vec![("a.exe".into(), 50), ("b.exe".into(), 50)],
        &HashMap::new(),
        0.0,
        60_000,
    );
    assert!(!usage.has_energy());
    assert_eq!(usage.rows[0].energy_mwh, 0.0);
    assert!((usage.rows[0].share - 0.5).abs() < 1e-6);
}
