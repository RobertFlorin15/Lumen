use std::cmp::Ordering;

/// Case-insensitive natural filename comparison (`img2.jpg` < `img10.jpg`).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ab = a.bytes().peekable();
    let mut bb = b.bytes().peekable();

    loop {
        match (ab.peek().copied(), bb.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                // Collect digit runs and compare numerically without overflow.
                let mut a_digits = Vec::new();
                let mut b_digits = Vec::new();
                while let Some(c) = ab.peek().copied() {
                    if c.is_ascii_digit() {
                        a_digits.push(ab.next().unwrap());
                    } else {
                        break;
                    }
                }
                while let Some(c) = bb.peek().copied() {
                    if c.is_ascii_digit() {
                        b_digits.push(bb.next().unwrap());
                    } else {
                        break;
                    }
                }
                let a_trimmed = strip_leading_zeros(&a_digits);
                let b_trimmed = strip_leading_zeros(&b_digits);
                let ord = a_trimmed
                    .len()
                    .cmp(&b_trimmed.len())
                    .then_with(|| a_trimmed.cmp(b_trimmed));
                if ord != Ordering::Equal {
                    return ord;
                }
                let len_ord = a_digits.len().cmp(&b_digits.len());
                if len_ord != Ordering::Equal {
                    return len_ord;
                }
            }
            _ => {
                let ac = ab.next().unwrap().to_ascii_lowercase();
                let bc = bb.next().unwrap().to_ascii_lowercase();
                let ord = ac.cmp(&bc);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn strip_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_nonzero = digits.iter().position(|&b| b != b'0');
    match first_nonzero {
        Some(idx) => &digits[idx..],
        None => &digits[digits.len().saturating_sub(1)..],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_numeric_runs_naturally() {
        let mut names = vec!["img10.jpg", "img2.jpg", "IMG1.jpg", "img03.jpg", "img20.jpg"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec!["IMG1.jpg", "img2.jpg", "img03.jpg", "img10.jpg", "img20.jpg"]
        );
    }
}
