//! Sketch fillet and chamfer presets (D284, D420).
use crate::i18n::I18n;

pub type ChamferPreset = (f64, Option<Dimension>);
pub type Presets = (Vec<f64>, Vec<ChamferPreset>);

/// Walk the sorted list in either direction, including both types of second dimension.
pub fn step(presets: &[ChamferPreset], current: Option<ChamferPreset>, up: bool) -> Option<ChamferPreset> {
    if up {
        presets.iter().find(|p| Some(**p) > current).or(presets.first())
    } else {
        presets.iter().rev().find(|p| Some(**p) < current).or(presets.last())
    }
    .copied()
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Dimension {
    Length(f64),
    Angle(f64),
}

pub fn positive(text: &str) -> Option<f64> {
    let n = crate::draw::short(text.trim().replace(',', ".").parse().ok()?);
    (n.is_finite() && n > 0.).then_some(n)
}

impl Dimension {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().strip_suffix(['d', '°']) {
            Some(degrees) => positive(degrees).filter(|d| *d < 180.).map(Self::Angle),
            None => positive(text).map(Self::Length),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Length(n) => n.to_string(),
            Self::Angle(n) => format!("{n}°"),
        }
    }

    pub fn from_input(b: &crate::fillet::Second) -> Self {
        if b.angle { Self::Angle(b.number) } else { Self::Length(b.number) }
    }

    pub fn input(self) -> crate::fillet::Second {
        let (number, angle) = match self {
            Self::Length(n) => (n, false),
            Self::Angle(n) => (n, true),
        };
        crate::fillet::Second { value: serde_json::json!(number), number, angle }
    }
}

pub fn chamfer_error(i18n: &I18n, i: usize) -> String {
    i18n.f(
        "presets-invalid-chamfer",
        "Chamfer { $row } needs a positive length and optionally another length or an angle such as 30d.",
        &[("row", &(i + 1).to_string())],
    )
}

#[derive(Default, Clone, Debug)]
pub struct Editor {
    pub fillet: Vec<String>,
    /// Each row: the first size, and the second (empty: none).
    pub chamfer: Vec<(String, String)>,
    pub error: Option<String>,
}

impl Editor {
    /// The rows of the presets now in force.
    pub fn of(fillet: &[f64], chamfer: &[ChamferPreset]) -> Self {
        Self {
            fillet: fillet.iter().map(|r| crate::draw::short(*r).to_string()).collect(),
            chamfer: chamfer.iter().map(|(a, b)| (crate::draw::short(*a).to_string(), b.map_or_else(String::new, Dimension::label))).collect(),
            error: None,
        }
    }

    /// Verify through the startup parser before dismissing the editor.
    pub fn save(&self, path: Option<&std::path::Path>, i18n: &I18n) -> Result<Presets, String> {
        let (fillet, chamfer) = self.parse(i18n)?;
        let path = path.ok_or_else(|| i18n.t("presets-no-file", "The settings file is not found").to_string())?;
        let sections = [
            ("fillet_presets".to_string(), crate::settings::fillet_json(&fillet)),
            ("chamfer_presets".to_string(), crate::settings::chamfer_json(&chamfer)),
        ];
        let failure = |reason: String| {
            i18n.f(
                "presets-save-error",
                "Could not save presets to { $path }. { $reason }",
                &[("path", &path.display().to_string()), ("reason", &reason)],
            )
        };
        crate::settings::save(path, &sections).map_err(failure)?;
        let text = std::fs::read_to_string(path).map_err(|e| failure(e.to_string()))?;
        let saved = crate::settings::parse(&text);
        if saved.fillet_presets != fillet || saved.chamfer_presets != chamfer {
            return Err(failure(i18n.t("presets-mismatch", "The saved values differ from the entries.").to_string()));
        }
        Ok((saved.fillet_presets, saved.chamfer_presets))
    }

    /// What the rows say: the presets, or why not (a row empty goes, one that is no positive
    /// number is said). Sorted, without repeats.
    pub fn parse(&self, i18n: &I18n) -> Result<Presets, String> {
        let mut fillet = Vec::new();
        for (i, row) in self.fillet.iter().enumerate() {
            if !row.trim().is_empty() {
                fillet.push(
                    positive(row)
                        .ok_or_else(|| i18n.f("presets-invalid-radius", "Radius { $row } must be positive.", &[("row", &(i + 1).to_string())]))?,
                );
            }
        }
        let mut chamfer = Vec::new();
        for (i, (a, b)) in self.chamfer.iter().enumerate() {
            if a.trim().is_empty() && b.trim().is_empty() {
                continue;
            }
            let error = || chamfer_error(i18n, i);
            let first = positive(a).ok_or_else(error)?;
            let second = if b.trim().is_empty() { None } else { Some(Dimension::parse(b).ok_or_else(error)?) };
            chamfer.push((first, second));
        }
        Ok((crate::settings::sorted_fillet(fillet), crate::settings::sorted_chamfer(chamfer)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows parse: empty rows go, what is no positive number is said, sorted, without repeats.
    #[test]
    fn the_rows_parse_into_presets() {
        let e = Editor {
            fillet: vec!["5".into(), "2".into(), String::new(), "5".into(), "x".into()],
            chamfer: vec![("2".into(), String::new()), ("2".into(), "4".into()), (String::new(), String::new()), ("0".into(), String::new())],
            error: None,
        };
        let said = e.parse(&I18n::of("en")).unwrap_err();
        assert!(said.contains("Radius 5"), "{said}");
        let e = Editor {
            fillet: vec!["5".into(), "2".into(), String::new(), "5".into()],
            chamfer: vec![("2".into(), String::new()), ("2".into(), "4".into()), (String::new(), String::new())],
            error: None,
        };
        let (fillet, chamfer) = e.parse(&I18n::of("en")).unwrap();
        assert_eq!(fillet, [2.0, 5.0], "sorted, without repeats, empty gone");
        assert_eq!(chamfer, [(2.0, None), (2.0, Some(crate::presets::Dimension::Length(4.0)))], "the empty row gone");
    }

    #[test]
    fn angle_rows_round_trip_and_report_the_visible_row() {
        let ru = I18n::of("ru");
        let mut e = Editor::default();
        for text in ["30d", "30°", "30", "180d"] {
            e.chamfer.push(("2".into(), text.into()));
        }
        assert!(e.parse(&ru).unwrap_err().contains("Фаска 4"));
        e.chamfer.pop();
        let (_, rows) = e.parse(&ru).unwrap();
        assert_eq!(rows, [(2., Some(Dimension::Length(30.))), (2., Some(Dimension::Angle(30.)))]);
        let reopened = Editor::of(&[], &rows);
        assert_eq!(reopened.chamfer[1].1, "30°");
        assert_eq!(reopened.parse(&ru).unwrap().1, rows);
    }

    /// Of the presets now in force the rows come, and the JSON keeps the pair as a pair.
    #[test]
    fn the_rows_of_the_presets_and_their_json() {
        let e = Editor::of(&[2.0, 5.0], &[(2.0, None), (2.0, Some(crate::presets::Dimension::Length(4.0)))]);
        assert_eq!(e.fillet, ["2", "5"]);
        assert_eq!(e.chamfer, [("2".into(), String::new()), ("2".into(), "4".into())]);
    }
}
