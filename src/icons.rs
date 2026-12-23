use iced::window::Icon;
use resvg::tiny_skia::Pixmap;
use resvg::usvg::{Options, Resolvers, Transform, Tree};

const APP_ICON_SVG: &[u8] = include_bytes!("../assets/dropline.svg");
const TRAY_ICON_SVG: &[u8] = include_bytes!("../assets/dropline-tray.svg");

fn rasterize(svg: &[u8], size: u32) -> Option<Vec<u8>> {
    let tree = Tree::from_data(svg, &Options::default(), &Resolvers::default()).ok()?;
    let mut pixmap = Pixmap::new(size, size)?;
    let sx = size as f32 / tree.size().width();
    let sy = size as f32 / tree.size().height();
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
    Some(pixmap.take_demultiplied())
}

pub fn tray_rgba(size: u32) -> Option<Vec<u8>> {
    rasterize(TRAY_ICON_SVG, size)
}

pub fn load_window_icon() -> Option<Icon> {
    iced::window::icon::from_rgba(rasterize(APP_ICON_SVG, 64)?, 64, 64).ok()
}
