//! The sums typed into search: `+ - * / ^ %` and parentheses. No Wayland here.
//! Ported from Smooth (crates/core/src/calc.rs, by fursonek, GPL-3.0), arithmetic only.
/// The result of `text`, or `None` when it is not a sum: a bare number is none, and neither is what
/// has no finite answer. Decimals go with a point or a comma, and the result is written likewise.
pub fn sum(text: &str) -> Option<String> {
    let s = text.trim().trim_end_matches('=').trim_end();
    // Long enough for any sum typed by hand, and it bounds the parser.
    if s.len() > 200 || is_date(s) {
        return None;
    }
    let mut p = Parser { c: s.replace(',', ".").replace('×', "*").replace('÷', "/").chars().collect(), i: 0, depth: 0, worked: false };
    let v = p.sum()?;
    if p.peek().is_some() || !p.worked {
        return None;
    }
    let shown = show(v);
    Some(if s.contains(',') { shown.replace('.', ",") } else { shown })
}

/// `2027-02-01` is a date, not two subtractions.
fn is_date(s: &str) -> bool {
    s.len() == 10 && s.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() })
}

fn show(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    if v.abs() < 1e-6 {
        let s = format!("{v:.6e}");
        let (n, power) = s.split_once('e').unwrap_or((&s, "0"));
        return format!("{}e{power}", n.trim_end_matches('0').trim_end_matches('.'));
    }
    // A computer keeps some fifteen digits; what a large number has behind them is noise.
    let decimals = (14 - v.abs().log10().floor() as i32).clamp(1, 10) as usize;
    format!("{v:.decimals$}").trim_end_matches('0').trim_end_matches('.').to_string()
}

struct Parser {
    c: Vec<char>,
    i: usize,
    depth: u32,
    /// Something was calculated.
    worked: bool,
}

impl Parser {
    fn peek(&mut self) -> Option<char> {
        while self.c.get(self.i).is_some_and(|c| c.is_whitespace()) {
            self.i += 1;
        }
        self.c.get(self.i).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let ok = self.peek() == Some(c);
        self.i += ok as usize;
        ok
    }

    fn sum(&mut self) -> Option<f64> {
        let (mut v, mut of_nothing) = self.product()?;
        let mut largest = v.abs();
        loop {
            let sign = if self.eat('+') {
                1.0
            } else if self.eat('-') {
                -1.0
            } else {
                return Some(v);
            };
            self.worked = true;
            let (mut by, percent) = self.product()?;
            // `100+10%` is ten percent more, as on a pocket calculator; `5%+5%` is `10%`.
            if !percent {
                of_nothing = false;
            } else if !of_nothing {
                by *= v;
            }
            largest = largest.max(by.abs());
            v += sign * by;
            // `1-0.9-0.1` is a hair below zero, only because computers count in halves.
            if v.abs() < largest * 1e-14 {
                (v, largest) = (0.0, 0.0);
            }
            if !v.is_finite() {
                return None;
            }
        }
    }

    /// A product, and whether it is only a number with `%`.
    fn product(&mut self) -> Option<(f64, bool)> {
        let (mut v, mut percent) = self.unary()?;
        loop {
            let divide = self.eat('/');
            // `2(3)` multiplies too.
            if !divide && !self.eat('*') && self.peek() != Some('(') {
                return Some((v, percent));
            }
            let (by, _) = self.unary()?;
            v = if divide { v / by } else { v * by };
            (percent, self.worked) = (false, true);
            if !v.is_finite() {
                return None;
            }
        }
    }

    fn unary(&mut self) -> Option<(f64, bool)> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let found = if self.eat('-') {
            self.unary().map(|(v, p)| (-v, p))
        } else if self.eat('+') {
            self.unary()
        } else {
            self.power()
        };
        self.depth -= 1;
        found
    }

    fn power(&mut self) -> Option<(f64, bool)> {
        let mut v = self.atom()?;
        let mut percent = false;
        while self.eat('%') {
            v /= 100.0;
            (percent, self.worked) = (true, true);
        }
        if self.eat('^') {
            v = v.powf(self.unary()?.0);
            (percent, self.worked) = (false, true);
        }
        v.is_finite().then_some((v, percent))
    }

    fn atom(&mut self) -> Option<f64> {
        if self.eat('(') {
            let v = self.sum()?;
            return self.eat(')').then_some(v);
        }
        self.peek();
        let from = self.i;
        while self.c.get(self.i).is_some_and(|c| c.is_ascii_digit() || *c == '.') {
            self.i += 1;
        }
        self.c[from..self.i].iter().collect::<String>().parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_what_is_a_sum() {
        for (s, v) in [
            ("2*(3+4)", "14"),
            ("2 + 3 * 4 - 1 =", "13"),
            ("-2^2", "-4"),
            ("2^3^2", "512"),
            ("2(3)", "6"),
            ("10/4", "2.5"),
            ("1,5*3", "4,5"),
            ("1.5*3", "4.5"),
            ("0.1+0.2", "0.3"),
            ("1-0.9-0.1", "0"),
            ("10/3", "3.3333333333"),
            ("100+10%", "110"),
            ("80-25%", "60"),
            ("5%+5%", "0.1"),
            ("50%", "0.5"),
            ("1/8000000", "1.25e-7"),
        ] {
            assert_eq!(sum(s).as_deref(), Some(v), "{s}");
        }
    }

    #[test]
    fn a_number_or_a_word_is_no_sum() {
        for bad in ["", "=", "42", "42=", "-5", "(5)", "2 3", "10 000", "3+", "c++", "x64", "sum", "2027-02-01", "1.2.3+1"] {
            assert_eq!(sum(bad), None, "{bad}");
        }
    }

    #[test]
    fn what_has_no_answer_offers_nothing() {
        for bad in ["1/0", "1/(1/0)", "0/0", "10^400", "(-8)^0.5"] {
            assert_eq!(sum(bad), None, "{bad}");
        }
        for deep in ["(".repeat(200), "2^".repeat(100), "-".repeat(200), "(".repeat(100_000)] {
            assert_eq!(sum(&deep), None);
        }
    }
}
