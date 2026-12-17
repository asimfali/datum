//! Common numeric input for text fields, in-canvas entry and egui controls.

pub fn parse(text: &str) -> Option<f64> {
    mcadr_math::expr::parse_number(text).ok().filter(|v| v.is_finite())
}

pub fn starts(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '−')
}

pub fn drag<T: egui::emath::Numeric>(value: &mut T) -> egui::DragValue<'_> {
    egui::DragValue::new(value).custom_parser(|text| {
        // Keep egui's support for pasted numbers with spaced thousands.
        if text.trim().contains(char::is_whitespace) { parse(&text.replace(char::is_whitespace, "")) } else { parse(text) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_input() {
        for text in ["0.8", "0,8", ",8", ".8", " 8,0e-1 "] {
            assert!(text.trim().starts_with(starts));
            assert_eq!(parse(text), Some(0.8));
        }
        assert_eq!(parse("−2,5"), Some(-2.5));
        for text in ["1.2,3", "1,2,3", "NaN", "inf", "1 2"] {
            assert_eq!(parse(text), None);
        }
    }
    #[test]
    fn line_width_accepts_typing_and_paste() {
        use egui::{Event, Key, Modifiers, PointerButton, Pos2};
        for event in [Event::Text("0,8".into()), Event::Text("0.8".into()), Event::Paste("0,8".into())] {
            let mut h = egui_kittest::Harness::builder().with_size([160.0, 80.0]).build_ui_state(
                |ui, (width, center): &mut (f64, Pos2)| {
                    *center = ui.add(drag(width).speed(0.01).min_decimals(2)).rect.center();
                },
                (0.35, Pos2::ZERO),
            );
            h.run();
            let pos = h.state().1;
            h.hover_at(pos);
            h.run();
            for pressed in [true, false] {
                h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                h.step();
            }
            h.run();
            h.event(event);
            h.step();
            h.key_press(Key::Enter);
            h.run();
            assert_eq!(h.state().0, 0.8);
        }
    }
}
