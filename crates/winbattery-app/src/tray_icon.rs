//! The notification-area icon, drawn once into an HICON: the accent square and
//! the battery mark the window uses, at the size the shell asks for.

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};
use windows::core::BOOL;

const SIZE: usize = 32;

/// One 32-bit pixel, 0xAARRGGBB, which is BGRA in a top-down DIB.
fn argb(red: u32, green: u32, blue: u32, alpha: u32) -> u32 {
    (alpha << 24) | (red << 16) | (green << 8) | blue
}

/// True inside a rounded rectangle whose corners have the given radius.
fn inside_round(x: i32, y: i32, left: i32, top: i32, right: i32, bottom: i32, radius: i32) -> bool {
    if x < left || x >= right || y < top || y >= bottom {
        return false;
    }
    let corner_x = if x < left + radius {
        left + radius
    } else if x >= right - radius {
        right - radius - 1
    } else {
        x
    };
    let corner_y = if y < top + radius {
        top + radius
    } else if y >= bottom - radius {
        bottom - radius - 1
    } else {
        y
    };
    let dx = x - corner_x;
    let dy = y - corner_y;
    dx * dx + dy * dy <= radius * radius
}

/// The tray mark: an accent rounded square carrying a white battery.
fn pixels(accent: u32) -> Vec<u32> {
    let red = (accent >> 24) & 0xFF;
    let green = (accent >> 16) & 0xFF;
    let blue = (accent >> 8) & 0xFF;
    let square = argb(red, green, blue, 0xFF);
    let white = argb(0xFF, 0xFF, 0xFF, 0xFF);
    let mut out = vec![0u32; SIZE * SIZE];

    for y in 0..SIZE as i32 {
        for x in 0..SIZE as i32 {
            if inside_round(x, y, 1, 1, 31, 31, 7) {
                out[y as usize * SIZE + x as usize] = square;
            }
        }
    }
    // A solid battery reads at 16 px; the window mark can afford an outline.
    for y in 12..=20 {
        for x in 8..=21 {
            out[y * SIZE + x] = white;
        }
    }
    for y in 14..=18 {
        for x in 22..=24 {
            out[y * SIZE + x] = white;
        }
    }
    out
}

pub fn icon(accent: u32) -> Option<HICON> {
    let rgba = pixels(accent);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE as i32,
            biHeight: -(SIZE as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(rgba.as_ptr(), bits as *mut u32, rgba.len());
        }
        // The alpha channel carries the shape, so the mask stays clear.
        let mask = CreateBitmap(SIZE as i32, SIZE as i32, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        })
        .ok();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

/// Verification seam: write the same pixels as a 32-bit BMP so a test can look
/// at the icon without reading the notification area.
pub fn write_bmp(accent: u32, path: &std::path::Path) -> std::io::Result<()> {
    let rgba = pixels(accent);
    let mut bytes = Vec::with_capacity(54 + rgba.len() * 4);
    let size = (54 + rgba.len() * 4) as u32;
    bytes.extend_from_slice(b"BM");
    bytes.extend_from_slice(&size.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&54u32.to_le_bytes());
    bytes.extend_from_slice(&40u32.to_le_bytes());
    bytes.extend_from_slice(&(SIZE as i32).to_le_bytes());
    bytes.extend_from_slice(&(SIZE as i32).to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&32u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&((rgba.len() * 4) as u32).to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for row in rgba.chunks(SIZE).rev() {
        for pixel in row {
            bytes.extend_from_slice(&pixel.to_le_bytes());
        }
    }
    std::fs::write(path, bytes)
}
