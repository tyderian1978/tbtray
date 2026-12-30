//! Composites an unread-count badge onto the base Thunderbird tray icon.
//!
//! StatusNotifierItem has no native "text badge" concept (unlike the Windows tray),
//! so this renders a small filled circle + digits onto a copy of the base icon and
//! hands ksni a raw ARGB32 pixmap.

use ab_glyph::{FontRef, PxScale};
use image::{Rgba, RgbaImage};
use imageproc::drawing::{draw_filled_circle_mut, draw_text_mut, text_size};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

const BASE_ICON_BYTES: &[u8] = include_bytes!("../assets/icon-base.png");
const FONT_BYTES: &[u8] = include_bytes!("../assets/badge-font.ttf");

const BADGE_COLOR: Rgba<u8> = Rgba([214, 39, 40, 255]);
const BADGE_TEXT_COLOR: Rgba<u8> = Rgba([255, 255, 255, 255]);

static BASE_IMAGE: LazyLock<RgbaImage> = LazyLock::new(|| {
    image::load_from_memory(BASE_ICON_BYTES)
        .expect("bundled base icon must decode")
        .into_rgba8()
});

static FONT: LazyLock<FontRef<'static>> =
    LazyLock::new(|| FontRef::try_from_slice(FONT_BYTES).expect("bundled badge font must parse"));

static ICON_CACHE: Mutex<Option<HashMap<u32, ksni::Icon>>> = Mutex::new(None);

/// Renders (or returns a cached render of) the tray icon for a given unread count.
/// `render(0)` is byte-identical to the plain base icon -- no badge is drawn.
pub fn render(unread: u32) -> ksni::Icon {
    let mut cache = ICON_CACHE.lock().unwrap();
    let map = cache.get_or_insert_with(HashMap::new);
    if let Some(icon) = map.get(&unread) {
        return icon.clone();
    }
    let icon = render_uncached(unread);
    map.insert(unread, icon.clone());
    icon
}

fn render_uncached(unread: u32) -> ksni::Icon {
    let mut img = BASE_IMAGE.clone();
    if unread > 0 {
        let (w, h) = img.dimensions();
        let radius = (w.min(h) as f32 * 0.32) as i32;
        let margin = (w.min(h) as f32 * 0.04) as i32;
        let cx = w as i32 - radius - margin;
        let cy = h as i32 - radius - margin;

        draw_filled_circle_mut(&mut img, (cx, cy), radius, BADGE_COLOR);

        let label = if unread > 99 {
            "99+".to_string()
        } else {
            unread.to_string()
        };
        let scale = PxScale::from(radius as f32 * 1.15);
        let (text_w, text_h) = text_size(scale, &*FONT, &label);
        let tx = cx - text_w as i32 / 2;
        let ty = cy - text_h as i32 / 2;
        draw_text_mut(&mut img, BADGE_TEXT_COLOR, tx, ty, scale, &*FONT, &label);
    }
    to_ksni_icon(&img)
}

fn to_ksni_icon(img: &RgbaImage) -> ksni::Icon {
    let (width, height) = img.dimensions();
    let mut data = img.clone().into_vec();
    for pixel in data.chunks_exact_mut(4) {
        pixel.rotate_right(1); // rgba -> argb, per ksni's expected pixel format
    }
    ksni::Icon {
        width: width as i32,
        height: height as i32,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_unread_matches_plain_base_icon() {
        let plain = to_ksni_icon(&BASE_IMAGE);
        let rendered = render(0);
        assert_eq!(plain.width, rendered.width);
        assert_eq!(plain.height, rendered.height);
        assert_eq!(plain.data, rendered.data);
    }

    #[test]
    fn nonzero_unread_differs_from_base_icon_in_badge_region() {
        let plain = render(0);
        let badged = render(5);
        assert_eq!(plain.width, badged.width);
        assert_eq!(plain.height, badged.height);
        assert_ne!(plain.data, badged.data);
    }

    #[test]
    fn dimensions_match_base_icon() {
        let (w, h) = BASE_IMAGE.dimensions();
        let icon = render(42);
        assert_eq!(icon.width, w as i32);
        assert_eq!(icon.height, h as i32);
    }

    #[test]
    fn overflow_count_renders_without_panicking() {
        let icon = render(1234);
        assert!(!icon.data.is_empty());
    }

    #[test]
    fn argb_rotation_moves_alpha_to_front() {
        // A fully-transparent-black source pixel [0, 0, 0, 0] should round-trip
        // trivially regardless of rotation direction, so use a distinguishable
        // pixel instead: RGBA (10, 20, 30, 40) -> rotate_right(1) -> (40, 10, 20, 30).
        let mut px = [10u8, 20, 30, 40];
        px.rotate_right(1);
        assert_eq!(px, [40, 10, 20, 30]);
    }
}
