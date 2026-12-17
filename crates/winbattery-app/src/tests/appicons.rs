use super::*;

#[test]
fn legacy_icon_mask_converts_black_and_white_without_palette_output() {
    use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, GetDC, HBITMAP, ReleaseDC};

    let bits = [0x40u8, 0];

    let (alpha, invalid) = unsafe {
        let mask = CreateBitmap(2, 1, 1, 1, Some(bits.as_ptr().cast()));
        assert!(!mask.is_invalid());
        let hdc = GetDC(None);
        let alpha = read_mask_alpha(hdc, mask, 2, 1);
        let invalid = read_mask_alpha(hdc, HBITMAP::default(), 2, 1);
        let _ = DeleteObject(mask.into());
        ReleaseDC(None, hdc);
        (alpha, invalid)
    };
    assert_eq!(alpha, Some(vec![255, 0]));
    assert_eq!(invalid, None);
}

#[test]
#[ignore = "touches the shell and real executables; run explicitly"]
fn appicon_live_extracts_a_real_icon() {
    let candidates = [
        std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(str::to_string)),
        Some(r"C:\Windows\explorer.exe".to_string()),
        Some(r"C:\Windows\System32\notepad.exe".to_string()),
        Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string()),
    ];
    let mut checked = 0;
    for path in candidates.into_iter().flatten() {
        let Some(bmp) = extract_bmp(&path) else {
            continue;
        };
        checked += 1;
        assert_eq!(&bmp[..2], b"BM", "{path}: BMP signature");
        assert_eq!(
            u32::from_le_bytes(bmp[14..18].try_into().unwrap()),
            108,
            "{path}: BITMAPV4HEADER carries the alpha mask the decoder needs"
        );

        assert_eq!(
            u32::from_le_bytes(bmp[66..70].try_into().unwrap()),
            0xFF00_0000,
            "{path}: an explicit alpha bitfield"
        );
        assert!(bmp.len() > 122, "{path}: header plus pixels");
        assert!(
            bmp[122..].chunks_exact(4).any(|px| px[3] != 0),
            "{path}: real alpha, not an all-transparent buffer"
        );
    }
    assert!(checked > 0, "at least one real executable supplied an icon");
}
