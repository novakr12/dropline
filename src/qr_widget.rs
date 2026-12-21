use iced::widget::image;

/// Pre-rasterize a QR module matrix into a crisp RGBA `image::Handle`
/// with exact integer module scaling and a quiet zone.
pub fn render_qr_handle(width: usize, bits: &[bool], target_px: u32) -> Option<image::Handle> {
    if width == 0 || target_px == 0 || bits.len() < width * width {
        return None;
    }

    let quiet = 2usize;
    let total = width + quiet * 2;
    let cell = (target_px as usize / total).max(1);
    let img_px = total * cell;
    let stride = img_px * 4;
    let mut rgba = vec![0xFFu8; stride * img_px];
    let ink = [0x12u8, 0x12, 0x15, 0xFF];

    for y in 0..width {
        for x in 0..width {
            if !bits[y * width + x] {
                continue;
            }
            let py_start = (y + quiet) * cell;
            let px_start = (x + quiet) * cell;
            for dy in 0..cell {
                let row_off = (py_start + dy) * stride;
                for dx in 0..cell {
                    let off = row_off + (px_start + dx) * 4;
                    rgba[off..off + 4].copy_from_slice(&ink);
                }
            }
        }
    }

    Some(image::Handle::from_rgba(img_px as u32, img_px as u32, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_or_short_qr_matrices() {
        assert!(render_qr_handle(0, &[], 256).is_none());
        assert!(render_qr_handle(4, &[true; 8], 256).is_none());
        assert!(render_qr_handle(4, &[true; 16], 0).is_none());
    }

    #[test]
    fn renders_valid_qr_matrix() {
        let bits = vec![true, false, false, true];
        assert!(render_qr_handle(2, &bits, 256).is_some());
    }
}
