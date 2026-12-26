//! Natural ordering for file names: case-insensitive, digit runs compared as numbers
//! ("IMG_2" before "IMG_10"), German umlauts and common accents sorted with their base
//! letter (DIN 5007-1: "ä" like "a").

use std::cmp::Ordering;

/// The base letter of accented letters that sort with it; None for any other character
/// ("ß" and lower case are up to the caller).
fn base(c: char) -> Option<char> {
    Some(match c {
        'ä' | 'Ä' | 'à' | 'á' | 'â' | 'ã' | 'å' | 'À' | 'Á' | 'Â' | 'Ã' | 'Å' => 'a',
        'ö' | 'Ö' | 'ò' | 'ó' | 'ô' | 'õ' | 'ø' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ø' => 'o',
        'ü' | 'Ü' | 'ù' | 'ú' | 'û' | 'Ù' | 'Ú' | 'Û' => 'u',
        'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
        'ç' | 'Ç' => 'c',
        'ñ' | 'Ñ' => 'n',
        _ => return None,
    })
}

/// The characters a run of text sorts by.
fn folded(text: &str) -> impl Iterator<Item = char> {
    text.chars().flat_map(|c| {
        let (one, more) = if c.is_ascii() {
            (Some(c.to_ascii_lowercase()), None)
        } else if let Some(b) = base(c) {
            (Some(b), None)
        } else if c == 'ß' {
            (Some('s'), Some('s'.to_lowercase()))
        } else {
            (None, Some(c.to_lowercase()))
        };
        one.into_iter().chain(more.into_iter().flatten())
    })
}

/// The length of the run of digits, or of anything else, that `s` starts with.
fn run(s: &str, digits: bool) -> usize {
    s.bytes()
        .position(|b| b.is_ascii_digit() != digits)
        .unwrap_or(s.len())
}

/// Digits without leading zeros. None when the number is beyond `u128`: such a run is
/// compared as text.
fn number(digits: &str) -> Option<&str> {
    let n = digits.trim_start_matches('0');
    // u128::MAX has 39 digits.
    (n.len() < 39 || n.parse::<u128>().is_ok()).then_some(n)
}

/// Where the comparison of two names has to start: the first byte that differs, or the start
/// of the number it is in. None when one name begins with the other.
fn first_difference(a: &str, b: &str) -> Option<usize> {
    let mut i = a.bytes().zip(b.bytes()).position(|(m, n)| m != n)?;
    while i > 0 && a.as_bytes()[i - 1].is_ascii_digit() {
        i -= 1;
    }
    while !a.is_char_boundary(i) {
        i -= 1;
    }
    Some(i)
}

/// Compare two names, without allocating: a folder of thousands of files is sorted on every
/// page load.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    // Most of a folder's names start the same way, and what starts the same sorts the same.
    let Some(i) = first_difference(a, b) else {
        // "a" before "ab", "1" before "12".
        return a.len().cmp(&b.len());
    };
    let (m, n) = (a.as_bytes()[i], b.as_bytes()[i]);
    if m.is_ascii() && n.is_ascii() {
        match (m.is_ascii_digit(), n.is_ascii_digit()) {
            (false, false) => {
                let order = m.to_ascii_lowercase().cmp(&n.to_ascii_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
            }
            (true, true) => {}
            // Text that ends here, at a number, before text that goes on.
            (digit, _) if i > 0 => {
                return if digit {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            _ => {}
        }
    }
    by_runs(&a[i..], &b[i..]).then_with(|| a.cmp(b))
}

/// Compare run by run: numbers by value, text by its folded characters.
fn by_runs(mut x: &str, mut y: &str) -> Ordering {
    loop {
        let (Some(p), Some(q)) = (x.bytes().next(), y.bytes().next()) else {
            // One name ran out: the shorter one first.
            return x.len().min(1).cmp(&y.len().min(1));
        };
        let (p, q) = (p.is_ascii_digit(), q.is_ascii_digit());
        let ((r, x2), (s, y2)) = (x.split_at(run(x, p)), y.split_at(run(y, q)));
        let order = match (
            p.then(|| number(r)).flatten(),
            q.then(|| number(s)).flatten(),
        ) {
            // By value, then "2" before "02".
            (Some(m), Some(n)) => (m.len(), m, r.len()).cmp(&(n.len(), n, s.len())),
            // Numbers before text.
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => folded(r).cmp(folded(s)),
        };
        if order != Ordering::Equal {
            return order;
        }
        (x, y) = (x2, y2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The order spelled out with sort keys; `natural_cmp` must agree with it.
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    enum Part {
        /// Number value, then digit count (so "02" sorts after "2" on a tie).
        Num(u128, usize),
        Text(String),
    }

    fn key(name: &str) -> Vec<Part> {
        let mut parts = Vec::new();
        let mut rest = name;
        while let Some(first) = rest.bytes().next() {
            let digits = first.is_ascii_digit();
            let (part, tail) = rest.split_at(run(rest, digits));
            let trimmed = part.trim_start_matches('0');
            parts.push(match trimmed.parse::<u128>() {
                Ok(n) if digits => Part::Num(n, part.len()),
                _ if digits && trimmed.is_empty() => Part::Num(0, part.len()),
                _ if digits => Part::Text(part.into()),
                _ => Part::Text(
                    part.chars()
                        .map(|c| match base(c) {
                            Some(b) => b.to_string(),
                            None if c == 'ß' => "ss".into(),
                            None => c.to_lowercase().collect(),
                        })
                        .collect(),
                ),
            });
            rest = tail;
        }
        parts
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]
        #[test]
        fn agrees_with_the_sort_keys(
            a in "([aAbBzZ _.äÄßẞéİ0-9]{0,8}|[0-9]{37,42}|\\PC{0,6}){0,2}",
            b in "([aAbBzZ _.äÄßẞéİ0-9]{0,8}|[0-9]{37,42}|\\PC{0,6}){0,2}",
        ) {
            let want = key(&a).cmp(&key(&b)).then_with(|| a.cmp(&b));
            prop_assert_eq!(natural_cmp(&a, &b), want);
            prop_assert_eq!(natural_cmp(&b, &a), want.reverse());
        }

        /// The same after a shared start, which the comparison skips.
        #[test]
        fn a_shared_start_changes_nothing(
            start in "[aZ äß_.é0-9]{0,6}|[0-9]{37,42}|\\PC{0,3}",
            a in "[aAbBzZ _.äÄßẞéİ0-9]{0,6}|[0-9]{37,42}|\\PC{0,4}",
            b in "[aAbBzZ _.äÄßẞéİ0-9]{0,6}|[0-9]{37,42}|\\PC{0,4}",
        ) {
            let (a, b) = (format!("{start}{a}"), format!("{start}{b}"));
            let want = key(&a).cmp(&key(&b)).then_with(|| a.cmp(&b));
            prop_assert_eq!(natural_cmp(&a, &b), want, "{:?} {:?}", a, b);
        }
    }

    fn sorted(mut v: Vec<&str>) -> Vec<&str> {
        v.sort_by(|a, b| natural_cmp(a, b));
        v
    }

    #[test]
    fn numbers_and_case() {
        assert_eq!(
            sorted(vec!["IMG_10.jpg", "img_2.jpg", "IMG_1.jpg"]),
            ["IMG_1.jpg", "img_2.jpg", "IMG_10.jpg"]
        );
        assert_eq!(sorted(vec!["b", "A", "a"]), ["A", "a", "b"]);
        assert_eq!(
            sorted(vec!["file02", "file2", "file1"]),
            ["file1", "file2", "file02"]
        );
    }

    #[test]
    fn umlauts_sort_with_base_letter() {
        assert_eq!(
            sorted(vec!["Zebra", "Äpfel", "Apfel", "Birne"]),
            ["Apfel", "Äpfel", "Birne", "Zebra"]
        );
        assert_eq!(
            sorted(vec!["Strasse 2", "Straße 1"]),
            ["Straße 1", "Strasse 2"]
        );
    }

    #[test]
    fn huge_digit_runs_dont_panic() {
        let long = "9".repeat(60);
        assert_eq!(sorted(vec![&long, "1"]), ["1", long.as_str()]);
    }
}
