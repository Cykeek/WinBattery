use super::startup_client_size;

#[test]
fn startup_client_keeps_the_design_size_in_app_units() {
    assert_eq!(startup_client_size(100, None), (980, 560));
    assert_eq!(startup_client_size(125, None), (1225, 700));
    assert_eq!(startup_client_size(150, None), (1470, 840));

    for percent in [100, 125, 150, 175, 200] {
        let (width, height) = startup_client_size(percent, None);
        let factor = percent as f32 / 100.0;
        assert!((width as f32 / factor - 980.0).abs() < 0.5);
        assert!((height as f32 / factor - 560.0).abs() < 0.5);
    }

    assert_eq!(startup_client_size(200, Some((1904, 976))), (1904, 976));
    assert_eq!(startup_client_size(100, Some((800, 400))), (800, 400));
}
