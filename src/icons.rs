use iced::window::Icon;
use resvg::tiny_skia::Pixmap;
use resvg::usvg::{Options, Transform, Tree};

const APP_ICON_SVG: &[u8] = include_bytes!("../assets/dropline.svg");

pub fn load_window_icon() -> Option<Icon> {
    let size = 64u32;
    let tree = Tree::from_data(APP_ICON_SVG, &Options::default()).ok()?;
    let mut pixmap = Pixmap::new(size, size)?;
    let sx = size as f32 / tree.size().width();
    let sy = size as f32 / tree.size().height();
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
    iced::window::icon::from_rgba(pixmap.take(), size, size).ok()
}
