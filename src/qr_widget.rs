use iced::mouse::Cursor;
use iced::widget::canvas::{Cache, Frame, Geometry, Path, Program};
use iced::{Color, Point, Rectangle, Renderer, Size, Theme};
use std::sync::Arc;

/// Pure-vector cached QR code widget (uses `fill_rectangle` only — never `draw_image`).
pub struct QrCanvas<'a> {
    width: usize,
    bits: Arc<Vec<bool>>,
    cache: &'a Cache,
}

impl<'a> QrCanvas<'a> {
    pub fn new(width: usize, bits: Arc<Vec<bool>>, cache: &'a Cache) -> Self {
        Self { width, bits, cache }
    }
}

impl<Message> Program<Message> for QrCanvas<'_> {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let geom = self
            .cache
            .draw(renderer, bounds.size(), |frame: &mut Frame| {
                let bg = Path::rounded_rectangle(Point::ORIGIN, bounds.size(), 10.0.into());
                frame.fill(&bg, Color::WHITE);

                if self.width == 0 || self.bits.len() < self.width * self.width {
                    return;
                }

                let quiet = 3.0_f32;
                let total_cells = self.width as f32 + quiet * 2.0;
                let cell = (bounds.width.min(bounds.height) / total_cells)
                    .floor()
                    .max(1.0);
                let draw_span = cell * total_cells;
                let ox = ((bounds.width - draw_span) * 0.5).floor();
                let oy = ((bounds.height - draw_span) * 0.5).floor();
                let ink = Color::from_rgb8(0x12, 0x12, 0x15);

                for y in 0..self.width {
                    for x in 0..self.width {
                        if self.bits[y * self.width + x] {
                            frame.fill_rectangle(
                                Point::new(
                                    ox + (x as f32 + quiet) * cell,
                                    oy + (y as f32 + quiet) * cell,
                                ),
                                Size::new(cell, cell),
                                ink,
                            );
                        }
                    }
                }
            });
        vec![geom]
    }
}
