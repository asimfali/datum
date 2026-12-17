use super::*;

fn grid() -> Table {
    let mut t = Table::new(vec![20.0, 30.0, 15.0], 3);
    t.set(0, 0, "name");
    t.set(1, 1, "w / 2");
    t.set(2, 2, "a\tb");
    t
}

#[test]
fn cells_are_set_and_read_inside_only() {
    let mut t = grid();
    assert_eq!((t.cell(0, 0), t.cell(1, 1), t.cell(0, 1)), ("name", "w / 2", ""));
    t.set(3, 0, "out");
    t.set(0, 3, "out");
    assert_eq!((t.cell(3, 0), t.cell(0, 3)), ("", ""));
    assert_eq!(t.rows(), [ROW; 3]);
}

#[test]
fn the_layout_places_cells_and_lines() {
    let mut t = grid();
    t.set_width(1, 40.0);
    let l = layout(&t);
    assert_eq!(l.xs, [0.0, 20.0, 60.0, 75.0]);
    assert_eq!(l.ys, [0.0, 8.0, 16.0, 24.0]);
    assert_eq!(l.size(), [75.0, 24.0]);
    assert_eq!(l.cell(1, 1), Some(Rect { x: 20.0, y: 8.0, w: 40.0, h: 8.0 }));
    assert_eq!(l.cell(3, 0), None);
    assert_eq!(l.lines.len(), 4 + 4);
    assert!(l.lines.contains(&[[0.0, 24.0], [75.0, 24.0]]) && l.lines.contains(&[[60.0, 0.0], [60.0, 24.0]]));
}

#[test]
fn a_point_finds_its_cell() {
    let l = layout(&grid());
    assert_eq!(l.at([25.0, 9.0]), Some((1, 1)));
    assert_eq!(l.at([0.0, 0.0]), Some((0, 0)));
    assert_eq!(l.at([20.0, 8.0]), Some((1, 1)), "an edge belongs to the cell after it");
    assert_eq!(l.at([75.0, 1.0]), None);
    assert_eq!(l.at([-1.0, 1.0]), None);
    assert_eq!(l.at([1.0, 30.0]), None);
}

#[test]
fn a_range_goes_to_excel_and_back() {
    let t = grid();
    let text = t.copy((2, 2), (1, 1));
    assert_eq!(text, "w / 2\t\n\t\"a\tb\"");
    assert_eq!(parse_tsv(&text), [vec!["w / 2", ""], vec!["", "a\tb"]]);
}

#[test]
fn excel_s_clipboard_is_read() {
    // Excel ends every row, the last too, with \r\n; a cell with a line end is quoted.
    assert_eq!(parse_tsv("a\tb\r\nc\td\r\n"), [vec!["a", "b"], vec!["c", "d"]]);
    assert_eq!(parse_tsv("\"two\nlines\"\t\"say \"\"hi\"\"\"\n"), [vec!["two\nlines", "say \"hi\""]]);
    assert_eq!(parse_tsv("a\t\t"), [vec!["a", "", ""]]);
    assert_eq!(parse_tsv("12,5"), [vec!["12,5"]]);
    assert_eq!(parse_tsv("a\n\nb"), [vec!["a"], vec![""], vec!["b"]]);
    assert!(parse_tsv("").is_empty());
    assert_eq!(to_tsv(&[vec!["x\"y"]]), "\"x\"\"y\"");
}

fn text(t: &str) -> Piece {
    Piece::Text(t.into())
}

fn fraction(over: &str, under: &str) -> Piece {
    Piece::Fraction { over: over.into(), under: under.into() }
}

#[test]
fn a_material_is_a_word_and_a_fraction() {
    let cell = "Лист [Б-ПН-{t} ГОСТ 19903-2015 | 08пс ГОСТ 16523-97]";
    let p = pieces(cell);
    assert_eq!(p, [text("Лист "), fraction("Б-ПН-{t} ГОСТ 19903-2015", "08пс ГОСТ 16523-97")]);
    assert_eq!(text_of(&p), cell);
    assert_eq!(pieces("[a|b]x[ | ]"), [fraction("a", "b"), text("x"), fraction("", "")]);
    assert_eq!(text_of(&[fraction("a | b", "[c]")]), "[a  b | c]", "what would end a fraction is left out");
}

#[test]
fn brackets_without_a_fraction_are_text() {
    for t in ["[a]", "a [b", "a ] b", "[a | b | c]", "[[a | b]", "[a | b"] {
        let p = pieces(t);
        assert_eq!(text_of(&p), t, "{t}");
    }
    assert_eq!(pieces("[[a | b]"), [text("["), fraction("a", "b")]);
    assert_eq!(pieces("[a | b | c]"), [text("[a | b | c]")]);
    assert!(pieces("").is_empty());
}

#[test]
fn a_fraction_is_stacked_on_the_middle_line() {
    // 1 mm a character at any height: widths are easy to follow.
    let width = |t: &str, _: f64| t.chars().count() as f64;
    let cell = Rect { x: 10.0, y: 8.0, w: 60.0, h: 8.0 };
    let line = place(&[text("ab"), fraction("xyz", ""), text("c")], cell, 4.0, &width);
    let rect = |k: usize| line.boxes[k].rect;
    assert_eq!(
        line.boxes.iter().map(|b| (b.piece, b.slot)).collect::<Vec<_>>(),
        [(0, Slot::Text), (1, Slot::Over), (1, Slot::Under), (2, Slot::Text)]
    );
    assert_eq!(rect(0), Rect { x: 10.0 + PAD, y: 10.0, w: 2.0, h: 4.0 });
    let small = 4.0 * STACK;
    // As wide as its wider line; the bar on the middle line, between them.
    assert_eq!((rect(1).x, rect(1).w, rect(2).w), (13.0, 4.0, 4.0), "no narrower than the text is high");
    assert_eq!(rect(1).h, small);
    assert!(rect(1).y + rect(1).h < 12.0 && rect(2).y > 12.0 && rect(1).y > 8.0 && rect(2).y + rect(2).h < 16.0, "within the row");
    assert_eq!(line.bars, [[[13.0, 12.0], [17.0, 12.0]]]);
    assert_eq!(rect(3).x, 17.0);
    assert_eq!(line.at([14.0, 11.0]).map(|b| (b.piece, b.slot)), Some((1, Slot::Over)));
    assert_eq!(line.at([14.0, 13.0]).map(|b| (b.piece, b.slot)), Some((1, Slot::Under)));
    assert_eq!(line.at([40.0, 12.0]), None);
}

/// A header too wide for its column goes in two lines, split where the wider is narrowest; one
/// that fits, or has no space, stays as it is.
#[test]
fn a_wide_header_takes_two_lines() {
    // Every letter as wide as the text is high.
    let width = |t: &str, h: f64| t.chars().count() as f64 * h;
    let cell = Rect { x: 0.0, y: 0.0, w: 12.0, h: TWO_LINE_ROW };
    let (ps, line) = two_lines("Зазор в углу, мм", cell, 1.0, &width).unwrap();
    assert_eq!(ps, [Piece::Text("Зазор в".into()), Piece::Text("углу, мм".into())]);
    let [a, b] = &line.boxes[..] else { panic!() };
    assert!(a.rect.y + a.rect.h < b.rect.y && (a.rect.y + b.rect.y + b.rect.h) / 2.0 == cell.h / 2.0);
    assert_eq!(two_lines("Имя", cell, 1.0, &width), None);
    assert_eq!(two_lines("Сверхдлинноеоднослово", cell, 1.0, &width), None);
    let mut t = grid();
    t.set_height(0, TWO_LINE_ROW);
    assert_eq!(t.rows(), [TWO_LINE_ROW, ROW, ROW]);
}

#[test]
fn merged_layout_omits_interior_grid_lines_and_computes_span_rects() {
    let t = Table::new(vec![10.0, 20.0, 30.0], 3);
    let spans = [Span { row: 0, col: 0, row_span: 2, col_span: 2 }];
    let laid = layout_merged(&t, &spans);
    assert_eq!(laid.span(spans[0]), Some(Rect { x: 0.0, y: 0.0, w: 30.0, h: 16.0 }));
    assert_eq!(laid.span(Span { row: 0, col: 0, row_span: 0, col_span: 1 }), None);
    // The horizontal line at y = 8.0 must only span column 2 (x = 30..60), not cross the merge.
    assert!(laid.lines.contains(&[[30.0, 8.0], [60.0, 8.0]]));
    assert!(!laid.lines.iter().any(|l| (l[0][1] - 8.0).abs() < 1e-9 && l[0][0] < 30.0));
    // The vertical line at x = 10.0 must only span row 2 (y = 16..24), not cross rows 0..2.
    assert!(laid.lines.contains(&[[10.0, 16.0], [10.0, 24.0]]));
    assert!(!laid.lines.iter().any(|l| (l[0][0] - 10.0).abs() < 1e-9 && l[0][1] < 16.0));
}
