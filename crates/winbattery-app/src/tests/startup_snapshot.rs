use super::*;

#[test]
fn blur_layers_interpolate_without_alpha_dips_or_boundary_jumps() {
    for step in 0..=1000 {
        let progress = step as f32 / 1000.0;
        let (index, lower, upper) = blend_weights(progress);
        let position = progress * 4.0;
        let mix = position - position.floor();
        assert_eq!(index, (position.floor() as usize).min(3));
        let expected_upper = (1.0 - progress) * mix;
        assert!((upper - expected_upper).abs() < 0.00001);
        assert!((lower * (1.0 - upper) + upper - (1.0 - progress)).abs() < 0.00001);
    }
}

#[test]
fn blurred_levels_reduce_pixel_work_without_changing_logical_bounds() {
    let pixels = [
        0, 0, 0, 0, 100, 100, 100, 100, 200, 200, 200, 200, 100, 100, 100, 100,
    ];
    assert_eq!(downsample(&pixels, 2, 2, 1, 1), [100, 100, 100, 100]);
    assert_eq!(downsample(&pixels, 2, 2, 2, 2), pixels);
    assert_eq!(downsample(&[42; 8 * 6 * 4], 8, 6, 4, 3), [42; 4 * 3 * 4]);
}

#[test]
fn sliding_filter_matches_separable_reference_at_edges_and_small_sizes() {
    for (width, height) in [(1usize, 1usize), (2, 3), (7, 5), (24, 19)] {
        let pixels: Vec<u8> = (0..width * height * 4)
            .map(|i| ((i * 73 + i / 7) % 256) as u8)
            .collect();
        for radius in 0..=4 {
            let mut horizontal = pixels.clone();
            let mut expected = pixels.clone();
            for y in 0..height {
                for x in 0..width {
                    let left = x.saturating_sub(radius);
                    let right = (x + radius + 1).min(width);
                    for c in 0..4 {
                        horizontal[(y * width + x) * 4 + c] = ((left..right)
                            .map(|at| u32::from(pixels[(y * width + at) * 4 + c]))
                            .sum::<u32>()
                            / (right - left) as u32)
                            as u8;
                    }
                }
            }
            for y in 0..height {
                let top = y.saturating_sub(radius);
                let bottom = (y + radius + 1).min(height);
                for x in 0..width {
                    for c in 0..4 {
                        expected[(y * width + x) * 4 + c] = ((top..bottom)
                            .map(|at| u32::from(horizontal[(at * width + x) * 4 + c]))
                            .sum::<u32>()
                            / (bottom - top) as u32)
                            as u8;
                    }
                }
            }
            assert_eq!(
                box_blur(&pixels, width, height, radius),
                expected,
                "{width}x{height} radius {radius}"
            );
        }
    }
}

#[test]
fn opaque_filter_preserves_background_and_spreads_real_pixels() {
    let mut pixels = [26, 26, 26, 255].repeat(25);
    pixels[12 * 4..13 * 4].copy_from_slice(&[255, 255, 255, 255]);
    let blurred = box_blur(&pixels, 5, 5, 1);
    assert!(blurred[48] < 255 && blurred[48] > 26);
    assert!(blurred[44] > 26);
    assert!(blurred.chunks_exact(4).all(|pixel| pixel[3] == 255));
    assert_eq!(box_blur(&pixels, 5, 5, 0), pixels);
    for background in [[26, 26, 26, 255], [240, 240, 240, 255]] {
        let pixels = background.repeat(25);
        for radius in 0..=4 {
            assert_eq!(box_blur(&pixels, 5, 5, radius), pixels);
        }
    }
}
