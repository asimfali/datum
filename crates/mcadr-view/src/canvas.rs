//! Pan and zoom on a sheet or flat pattern, with Y growing up in model space.

use std::ops::RangeInclusive;

#[derive(Default)]
pub(crate) struct Canvas {
    center: [f64; 2],
    pub(crate) scale: f64,
    pub(crate) fit_scale: f64,
    pub(crate) adjusted: bool,
}

impl Canvas {
    pub(crate) fn fit(&mut self, size: [f64; 2], rect: egui::Rect) {
        self.center = size.map(|side| side * 0.5);
        let k = (f64::from(rect.width()) / size[0].max(1e-9)).min(f64::from(rect.height()) / size[1].max(1e-9));
        self.scale = if k.is_finite() && k > 0.0 { k * 0.9 } else { 1.0 };
        self.fit_scale = self.scale;
        self.adjusted = false;
    }

    pub(crate) fn navigate(&mut self, ui: &egui::Ui, response: &egui::Response, scale_limits: RangeInclusive<f64>) {
        if response.dragged_by(egui::PointerButton::Secondary) || response.dragged_by(egui::PointerButton::Middle) {
            let delta = response.drag_delta();
            self.center[0] -= f64::from(delta.x) / self.scale;
            self.center[1] += f64::from(delta.y) / self.scale;
            self.adjusted = true;
        }
        let scroll = if response.hovered() { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        if scroll != 0.0
            && let Some(cursor) = response.hover_pos()
        {
            let factor = libm::exp(f64::from(scroll) * 0.002);
            self.zoom_at(cursor - response.rect.center(), (self.scale * factor).clamp(*scale_limits.start(), *scale_limits.end()));
        }
    }

    fn zoom_at(&mut self, cursor: egui::Vec2, scale: f64) {
        // The point under the cursor stays there.
        let correction = self.scale.recip() - scale.recip();
        self.center[0] += f64::from(cursor.x) * correction;
        self.center[1] -= f64::from(cursor.y) * correction;
        self.scale = scale;
        self.adjusted = true;
    }

    pub(crate) fn local(&self, rect: egui::Rect, point: egui::Pos2, origin: [f64; 2]) -> [f64; 2] {
        let cursor = point - rect.center();
        [self.center[0] - origin[0] + f64::from(cursor.x) / self.scale, self.center[1] - origin[1] - f64::from(cursor.y) / self.scale]
    }

    pub(crate) fn screen(&self, rect: egui::Rect, point: [f64; 2]) -> egui::Pos2 {
        egui::pos2(
            rect.center().x + ((point[0] - self.center[0]) * self.scale) as f32,
            rect.center().y - ((point[1] - self.center[1]) * self.scale) as f32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_keeps_the_sheet_point_under_the_cursor() {
        let rect = egui::Rect::from_min_size(egui::pos2(20.0, 30.0), egui::vec2(420.0, 260.0));
        let size = [210.0, 297.0];
        let point = [30.0, 80.0];
        let mut canvas = Canvas::default();
        canvas.fit(size, rect);
        let cursor = canvas.screen(rect, point);

        canvas.zoom_at(cursor - rect.center(), canvas.scale * 4.0);
        assert!((canvas.screen(rect, point) - cursor).length() < 0.001);
        assert!(canvas.adjusted);
        canvas.fit(size, rect);
        assert_eq!(canvas.screen(rect, point), cursor);
    }
}
