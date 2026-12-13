//! Expressions for parameters and dimensions (M3c, D57): numbers, parameter names, `+ - * /`,
//! unary minus, parentheses, `pi`, and the functions `sqrt abs min max sin cos tan` (angles in
//! degrees, as everywhere in a model).
//!
//! After `cadcraft-constraints` (`expr.rs`; MIT OR Apache-2.0, © ArtCraft Team and the CADCraft
//! contributors), extended with functions. Trigonometry goes through `libm`: values are the same
//! bit for bit on every platform (D34).

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Longest expression accepted (characters).
const MAX_LEN: usize = 1024;
/// Deepest nesting (parentheses, unary minus, calls) and parameter reference chain.
const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExprError {
    Syntax(String),
    Unknown(String),
    Cycle(String),
    DivZero,
    TooDeep,
    NotFinite,
    /// A function outside its domain, such as the root of a negative number.
    Domain(String),
}

impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(m) => write!(f, "syntax error: {m}"),
            Self::Unknown(n) => write!(f, "unknown parameter `{n}`"),
            Self::Cycle(n) => write!(f, "parameter `{n}` depends on itself"),
            Self::DivZero => write!(f, "division by zero"),
            Self::TooDeep => write!(f, "expression too long or too deeply nested"),
            Self::NotFinite => write!(f, "the result is not a finite number"),
            Self::Domain(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for ExprError {}

/// A number in a model: given, or an expression of the model's parameters. In JSON a number or a
/// string: `12.5`, `"w / 2 - gap"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Num {
    Value(f64),
    Expr(String),
}

impl Num {
    /// The number, with parameter values from `lookup`.
    pub fn resolve(&self, lookup: &impl Fn(&str) -> Result<f64, ExprError>) -> Result<f64, ExprError> {
        match self {
            Self::Value(v) => Ok(*v),
            Self::Expr(e) => eval(e, lookup),
        }
    }

    /// The number once resolved; `None` for an expression.
    pub fn value(&self) -> Option<f64> {
        match self {
            Self::Value(v) => Some(*v),
            Self::Expr(_) => None,
        }
    }
}

impl fmt::Display for Num {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(v) => write!(f, "{v}"),
            Self::Expr(e) => write!(f, "{e}"),
        }
    }
}

impl From<f64> for Num {
    fn from(v: f64) -> Self {
        Self::Value(v)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Func {
    Sqrt,
    Abs,
    Min,
    Max,
    Sin,
    Cos,
    Tan,
}

const FUNCS: [(&str, Func); 7] =
    [("sqrt", Func::Sqrt), ("abs", Func::Abs), ("min", Func::Min), ("max", Func::Max), ("sin", Func::Sin), ("cos", Func::Cos), ("tan", Func::Tan)];

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Num(f64),
    Var(String),
    Neg(Box<Expr>),
    Bin(u8, Box<Expr>, Box<Expr>),
    Call(Func, Vec<Expr>),
}

/// A valid parameter name: a letter (of any alphabet: `диам`) or `_`, then letters, digits or
/// `_`; not `pi` or a function.
pub fn valid_name(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(ch) if ch.is_alphabetic() || ch == '_')
        && c.all(|ch| ch.is_alphanumeric() || ch == '_')
        && s.chars().count() <= 64
        && !s.eq_ignore_ascii_case("pi")
        && !FUNCS.iter().any(|(n, _)| s.eq_ignore_ascii_case(n))
}

/// A numeric literal as entered by the engineer. JSON numbers still use a dot.
pub fn parse_number(text: &str) -> Result<f64, std::num::ParseFloatError> {
    let text = text.trim();
    if !text.contains([',', '−']) {
        return text.parse();
    }
    text.chars()
        .map(|c| match c {
            ',' => '.',
            '−' => '-',
            _ => c,
        })
        .collect::<String>()
        .parse()
}

/// A semicolon at this call's depth frees commas for decimal fractions.
/// Nested calls choose their own separator.
fn argument_separator(args: &[u8], function: Func) -> u8 {
    if !matches!(function, Func::Min | Func::Max) {
        return b';';
    }
    let mut depth = 0;
    for byte in args {
        match byte {
            b'(' => depth += 1,
            b')' if depth == 0 => break,
            b')' => depth -= 1,
            b';' if depth == 0 => return b';',
            _ => {}
        }
    }
    b','
}

struct Parser<'a> {
    comma_separator: bool,
    s: &'a [u8],
    i: usize,
    depth: usize,
    /// Where each parameter name stands in the text: byte ranges.
    vars: Vec<std::ops::Range<usize>>,
}

impl Parser<'_> {
    fn peek(&mut self) -> Option<u8> {
        while self.s.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
        self.s.get(self.i).copied()
    }

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, ExprError>) -> Result<T, ExprError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ExprError::TooDeep);
        }
        let r = f(self);
        self.depth -= 1;
        r
    }

    fn sum(&mut self) -> Result<Expr, ExprError> {
        self.nested(|p| {
            let mut e = p.product()?;
            while let Some(c @ (b'+' | b'-')) = p.peek() {
                p.i += 1;
                e = Expr::Bin(c, Box::new(e), Box::new(p.product()?));
            }
            Ok(e)
        })
    }

    fn product(&mut self) -> Result<Expr, ExprError> {
        let mut e = self.unary()?;
        while let Some(c @ (b'*' | b'/')) = self.peek() {
            self.i += 1;
            e = Expr::Bin(c, Box::new(e), Box::new(self.unary()?));
        }
        Ok(e)
    }

    fn unary(&mut self) -> Result<Expr, ExprError> {
        match self.peek() {
            Some(b'-') => {
                self.i += 1;
                self.nested(|p| Ok(Expr::Neg(Box::new(p.unary()?))))
            }
            Some(b'+') => {
                self.i += 1;
                self.nested(Self::unary)
            }
            _ => self.atom(),
        }
    }

    fn word(&mut self, ok: impl Fn(u8) -> bool) -> &str {
        let start = self.i;
        while self.s.get(self.i).is_some_and(|c| ok(*c)) {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i]).unwrap_or_default()
    }

    fn atom(&mut self) -> Result<Expr, ExprError> {
        let decimal_comma = !self.comma_separator;
        let numeric = |c: u8| c.is_ascii_digit() || c == b'.' || (decimal_comma && c == b',');
        match self.peek() {
            Some(b'(') => {
                self.i += 1;
                let separator = std::mem::take(&mut self.comma_separator);
                let e = self.sum()?;
                self.comma_separator = separator;
                self.expect(b')')?;
                Ok(e)
            }
            Some(c) if numeric(c) => {
                let start = self.i;
                self.word(numeric);
                // Exponent: 1e3, 2.5E-2.
                if self.s.get(self.i).is_some_and(|c| *c == b'e' || *c == b'E') {
                    let save = self.i;
                    self.i += 1;
                    if self.s.get(self.i).is_some_and(|c| *c == b'+' || *c == b'-') {
                        self.i += 1;
                    }
                    if self.word(|c| c.is_ascii_digit()).is_empty() {
                        self.i = save;
                    }
                }
                let t = std::str::from_utf8(&self.s[start..self.i]).unwrap_or_default();
                parse_number(t).map(Expr::Num).map_err(|_| ExprError::Syntax(format!("bad number `{t}`")))
            }
            // A name's letters may be of any alphabet: the bytes of a character beyond ASCII are
            // taken whole, then the name is checked by its characters.
            Some(c) if c.is_ascii_alphabetic() || c == b'_' || !c.is_ascii() => {
                let start = self.i;
                let name = self.word(|c| c.is_ascii_alphanumeric() || c == b'_' || !c.is_ascii()).to_string();
                let end = self.i;
                if !name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    return Err(ExprError::Syntax(format!("`{name}` is not a name: letters, digits and `_`")));
                }
                if name.eq_ignore_ascii_case("pi") {
                    return Ok(Expr::Num(std::f64::consts::PI));
                }
                if self.peek() != Some(b'(') {
                    self.vars.push(start..end);
                    return Ok(Expr::Var(name));
                }
                let f = FUNCS
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&name))
                    .map(|f| f.1)
                    .ok_or_else(|| ExprError::Syntax(format!("unknown function `{name}`")))?;
                self.i += 1;
                let separator = argument_separator(&self.s[self.i..], f);
                let outer = std::mem::replace(&mut self.comma_separator, separator == b',');
                let args = self.nested(|p| {
                    let mut args = vec![p.sum()?];
                    while p.peek() == Some(separator) {
                        p.i += 1;
                        args.push(p.sum()?);
                    }
                    p.expect(b')')?;
                    Ok(args)
                })?;
                self.comma_separator = outer;
                let ok = match f {
                    Func::Min | Func::Max => !args.is_empty(),
                    _ => args.len() == 1,
                };
                if !ok {
                    return Err(ExprError::Syntax(format!(
                        "`{name}` takes {}",
                        if matches!(f, Func::Min | Func::Max) { "one or more arguments" } else { "one argument" }
                    )));
                }
                Ok(Expr::Call(f, args))
            }
            Some(c) => Err(ExprError::Syntax(format!("unexpected `{}`", c as char))),
            None => Err(ExprError::Syntax("unexpected end".into())),
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), ExprError> {
        if self.peek() != Some(c) {
            return Err(ExprError::Syntax(format!("missing `{}`", c as char)));
        }
        self.i += 1;
        Ok(())
    }
}

fn parse(text: &str) -> Result<Expr, ExprError> {
    parse_noting(text).map(|(e, _)| e)
}

/// The expression and where its parameter names stand in `text`.
fn parse_noting(text: &str) -> Result<(Expr, Vec<std::ops::Range<usize>>), ExprError> {
    if text.len() > MAX_LEN {
        return Err(ExprError::TooDeep);
    }
    if text.trim().is_empty() {
        return Err(ExprError::Syntax("empty expression".into()));
    }
    let mut p = Parser { comma_separator: false, s: text.as_bytes(), i: 0, depth: 0, vars: Vec::new() };
    let e = p.sum()?;
    if p.peek().is_some() {
        return Err(ExprError::Syntax(format!("unexpected `{}`", text[p.i..].trim())));
    }
    Ok((e, p.vars))
}

/// `text` with each parameter name `with` gives a replacement for replaced by it, in
/// parentheses: `2 * w` with `w` → `a + 1` is `2 * (a + 1)`. Names it leaves are kept.
pub fn substitute(text: &str, with: &impl Fn(&str) -> Option<String>) -> Result<String, ExprError> {
    let (_, vars) = parse_noting(text)?;
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for r in vars {
        if let Some(new) = with(&text[r.clone()]) {
            out.push_str(&text[done..r.start]);
            out.push('(');
            out.push_str(&new);
            out.push(')');
            done = r.end;
        }
    }
    out.push_str(&text[done..]);
    Ok(out)
}

fn value(e: &Expr, lookup: &dyn Fn(&str) -> Result<f64, ExprError>) -> Result<f64, ExprError> {
    let v = match e {
        Expr::Num(v) => *v,
        Expr::Var(n) => lookup(n)?,
        Expr::Neg(a) => -value(a, lookup)?,
        Expr::Bin(op, a, b) => {
            let (x, y) = (value(a, lookup)?, value(b, lookup)?);
            match op {
                b'+' => x + y,
                b'-' => x - y,
                b'*' => x * y,
                _ if y == 0.0 => return Err(ExprError::DivZero),
                _ => x / y,
            }
        }
        Expr::Call(f, args) => {
            let args = args.iter().map(|a| value(a, lookup)).collect::<Result<Vec<_>, _>>()?;
            let x = args[0];
            match f {
                Func::Sqrt if x < 0.0 => return Err(ExprError::Domain(format!("square root of {x}"))),
                Func::Sqrt => x.sqrt(),
                Func::Abs => x.abs(),
                Func::Min => args.iter().copied().fold(f64::INFINITY, f64::min),
                Func::Max => args.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                Func::Sin => libm::sin(x.to_radians()),
                Func::Cos => libm::cos(x.to_radians()),
                Func::Tan => libm::tan(x.to_radians()),
            }
        }
    };
    if v.is_finite() { Ok(v) } else { Err(ExprError::NotFinite) }
}

/// Evaluates `text`, taking parameter values from `lookup`.
pub fn eval(text: &str, lookup: &impl Fn(&str) -> Result<f64, ExprError>) -> Result<f64, ExprError> {
    value(&parse(text)?, lookup)
}

/// Values of all parameters, each defined by an expression of the others: one result per name.
/// Cycles and unknown names are errors of the parameters that meet them.
pub fn parameter_values(defs: &BTreeMap<String, Num>) -> BTreeMap<String, Result<f64, ExprError>> {
    fn of(
        name: &str,
        defs: &BTreeMap<String, Num>,
        done: &std::cell::RefCell<BTreeMap<String, Result<f64, ExprError>>>,
        stack: &std::cell::RefCell<Vec<String>>,
    ) -> Result<f64, ExprError> {
        if let Some(r) = done.borrow().get(name) {
            return r.clone();
        }
        if stack.borrow().iter().any(|s| s == name) {
            return Err(ExprError::Cycle(name.to_string()));
        }
        if stack.borrow().len() >= MAX_DEPTH {
            return Err(ExprError::TooDeep);
        }
        let def = defs.get(name).ok_or_else(|| ExprError::Unknown(name.to_string()))?;
        stack.borrow_mut().push(name.to_string());
        let r = def.resolve(&|n| of(n, defs, done, stack));
        stack.borrow_mut().pop();
        done.borrow_mut().insert(name.to_string(), r.clone());
        r
    }
    let done = std::cell::RefCell::new(BTreeMap::new());
    let stack = std::cell::RefCell::new(Vec::new());
    for name in defs.keys() {
        let _ = of(name, defs, &done, &stack);
    }
    done.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constant(t: &str) -> Result<f64, ExprError> {
        eval(t, &|n| Err(ExprError::Unknown(n.to_string())))
    }

    #[test]
    fn substitution_keeps_precedence() {
        let with = |n: &str| match n {
            "w" => Some("a + 1".to_string()),
            "h" => Some("40".to_string()),
            _ => None,
        };
        assert_eq!(substitute("2*w - h/2 + gap", &with).unwrap(), "2*(a + 1) - (40)/2 + gap");
        assert_eq!(substitute("max(w, 1e3) + pi", &with).unwrap(), "max((a + 1), 1e3) + pi");
        assert_eq!(constant(&substitute("2*w", &|_| Some("3+1".into())).unwrap()), Ok(8.0));
        assert!(substitute("2*", &with).is_err());
    }

    #[test]
    fn decimal_commas_keep_function_arguments_distinct() {
        assert_eq!(constant("2*,5 + 1,25e1"), Ok(13.5));
        assert_eq!(constant("max(1,2) + 0,5"), Ok(2.5));
        assert_eq!(constant("min(1,5; 2.5)"), Ok(1.5));
        assert_eq!(constant("max(min(2,5; 3,1),sqrt(2,25))"), Ok(2.5));
        assert_eq!(constant("min(max(1,2); 3,4)"), Ok(2.0));
        assert_eq!(constant("max((1,5),1)"), Ok(1.5));
        assert!(constant("1,2.3").is_err());
        assert!(constant("1,2,3").is_err());
    }

    #[test]
    fn arithmetic_and_functions() {
        assert_eq!(constant("1+2*3"), Ok(7.0));
        assert_eq!(constant("(1+2)*3"), Ok(9.0));
        assert_eq!(constant("-2*-3"), Ok(6.0));
        assert_eq!(constant("8-2-1"), Ok(5.0));
        assert_eq!(constant("1e2+.5"), Ok(100.5));
        assert_eq!(constant("sqrt(16) + abs(-2) + max(1, 7, 3) - min(4, 2)"), Ok(11.0));
        assert_eq!(constant("sin(30)"), Ok(libm::sin(30f64.to_radians())));
        assert!((constant("cos(60)").unwrap() - 0.5).abs() < 1e-15);
        assert!((constant("tan(45)").unwrap() - 1.0).abs() < 1e-15);
        assert!((constant("PI").unwrap() - std::f64::consts::PI).abs() == 0.0);
    }

    #[test]
    fn errors() {
        assert_eq!(constant("1/0"), Err(ExprError::DivZero));
        assert!(matches!(constant("sqrt(-1)"), Err(ExprError::Domain(_))));
        for bad in ["1+", "(1", "1 2", "", "1.2.3", "×", "foo(1)", "sqrt()", "sqrt(1, 2)", "min()"] {
            assert!(matches!(constant(bad), Err(ExprError::Syntax(_))), "{bad}");
        }
        assert!(matches!(constant("x"), Err(ExprError::Unknown(_))));
        assert!(matches!(constant("1e308*1e308"), Err(ExprError::NotFinite)));
        assert!(matches!(constant(&"(".repeat(500)), Err(ExprError::TooDeep)));
        assert!(matches!(constant(&"-".repeat(500)), Err(ExprError::TooDeep)));
    }

    /// Names in any alphabet (issue #57): an engineer names a parameter in their own language.
    #[test]
    fn names_of_any_alphabet() {
        assert!(valid_name("диам") && valid_name("ширина_2") && valid_name("é") && !valid_name("×") && !valid_name("2а") && !valid_name("а-б"));
        let lookup = |n: &str| match n {
            "диам" => Ok(10.0),
            "w" => Ok(1.0),
            _ => Err(ExprError::Unknown(n.into())),
        };
        assert_eq!(eval("диам / 2 + w", &lookup), Ok(6.0));
        assert_eq!(eval("2*диам", &lookup), Ok(20.0));
        assert!(matches!(eval("диам×2", &lookup), Err(ExprError::Syntax(_))));
        let renamed = substitute("диам/2 + w", &|n| (n == "диам").then(|| "d".to_string())).unwrap();
        assert_eq!(renamed, "(d)/2 + w");
    }

    #[test]
    fn parameters_and_cycles() {
        let defs: BTreeMap<String, Num> =
            [("w", "10"), ("h", "w/2"), ("a", "b+1"), ("b", "a+1"), ("c", "zz")].map(|(k, v)| (k.to_string(), Num::Expr(v.to_string()))).into();
        let v = parameter_values(&defs);
        assert_eq!(v["h"], Ok(5.0));
        assert_eq!(v["w"], Ok(10.0));
        assert!(matches!(v["a"], Err(ExprError::Cycle(_))));
        assert!(matches!(v["c"], Err(ExprError::Unknown(_))));
        assert!(valid_name("d1") && valid_name("_w") && !valid_name("1d") && !valid_name("a-b") && !valid_name("pi") && !valid_name("sqrt"));
    }

    #[test]
    fn numbers_in_json() {
        let n: Vec<Num> = serde_json::from_str(r#"[2.5, "w / 2"]"#).unwrap_or_default();
        assert_eq!(n, vec![Num::Value(2.5), Num::Expr("w / 2".into())]);
    }
}
