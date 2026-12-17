use super::*;

#[test]
fn dynamic_health_asset_reuses_exact_segments_left_to_right() {
    for count in [0, 1, 4, 19, 37] {
        let path = format!("health/{count}.svg");
        let bytes = Assets.load(&path).unwrap().unwrap();
        let svg = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(svg.matches("<use ").count(), count);
        if count > 0 {
            assert!(svg.contains("href=\"#stroke36_0_103\""));
        }
        assert_eq!(svg.contains("href=\"#stroke0_0_103\""), count == 37);
        assert!(svg.contains("viewBox=\"0 0 342 178.799\""));
    }
    for path in ["health/38.svg", "health/-1.svg", "health/foo.svg"] {
        assert!(Assets.load(path).unwrap().is_none());
    }
}
