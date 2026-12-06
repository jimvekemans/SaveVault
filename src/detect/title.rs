//! Game title normalisation for matching titles from launchers against the save database.
//!
//! `normalize_title` is adapted from Ludusavi (`src/scan/title.rs`), Copyright (c) 2020
//! Matthew T. Kennerly, used under the MIT licence (see `THIRD_PARTY_NOTICES.md`). The rules
//! and the test cases are Ludusavi's; the implementation here avoids a regex dependency.

const GAP_SYMBOLS: [char; 5] = ['™', '®', '©', ':', '-'];
const DROPPED_SYMBOLS: [char; 6] = ['\'', '"', '‘', '’', '“', '”'];

/// Lower-cases a title and strips what differs between stores for the same game: a trailing
/// year, an "… Edition" suffix, trademark signs, quotes and repeated spaces.
pub fn normalize_title(title: &str) -> String {
    let mut s = title.to_lowercase();

    // " (2000)" at the end.
    if s.ends_with(')')
        && let Some(open) = s.rfind(" (")
        && s[open + 2..s.len() - 1].chars().all(|c| c.is_ascii_digit())
        && open + 3 < s.len()
    {
        s.truncate(open);
    }

    if s.ends_with(" edition") {
        // Any edition clearly separated by punctuation: "Foo: Any Arbitrary Edition".
        let punctuated = s.char_indices().find(|&(i, c)| {
            GAP_SYMBOLS.contains(&c) && {
                let after = &s[i + c.len_utf8()..];
                after.starts_with(' ') && after.len() > " edition".len() + 1
            }
        });
        if let Some((i, _)) = punctuated {
            s.truncate(i);
        } else if let Some(stripped) = s.strip_suffix(" game of the year edition") {
            s = stripped.to_string();
        } else {
            // A single-word edition: "Foo Special Edition". More words might be part of the title.
            let head = &s[..s.len() - " edition".len()];
            if let Some(space) = head.rfind(' ')
                && space + 1 < head.len()
            {
                s.truncate(space);
            }
        }
    }

    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for c in s.chars() {
        let c = if GAP_SYMBOLS.contains(&c) { ' ' } else { c };
        if DROPPED_SYMBOLS.contains(&c) {
            continue;
        }
        if c == ' ' {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    out.trim().to_string()
}

/// Jaro-Winkler similarity of two strings, from 0.0 (nothing in common) to 1.0 (equal).
/// Used to match a launcher's spelling of a title to the database's when they differ slightly.
pub fn jaro_winkler(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() || b.is_empty() {
        return if a.is_empty() && b.is_empty() {
            1.0
        } else {
            0.0
        };
    }
    let window = (a.len().max(b.len()) / 2).saturating_sub(1);
    let mut b_used = vec![false; b.len()];
    let mut a_matches: Vec<char> = Vec::new();
    for (i, &ca) in a.iter().enumerate() {
        let lo = i.saturating_sub(window);
        let hi = (i + window + 1).min(b.len());
        for j in lo..hi {
            if !b_used[j] && b[j] == ca {
                b_used[j] = true;
                a_matches.push(ca);
                break;
            }
        }
    }
    let m = a_matches.len();
    if m == 0 {
        return 0.0;
    }
    let b_matches: Vec<char> = b
        .iter()
        .zip(&b_used)
        .filter(|(_, used)| **used)
        .map(|(c, _)| *c)
        .collect();
    let transpositions = a_matches
        .iter()
        .zip(&b_matches)
        .filter(|(x, y)| x != y)
        .count()
        / 2;
    let m = m as f64;
    let jaro =
        (m / a.len() as f64 + m / b.len() as f64 + (m - transpositions as f64) / m)
            / 3.0;
    let prefix = a.iter().zip(&b).take(4).take_while(|(x, y)| x == y).count() as f64;
    jaro + prefix * 0.1 * (1.0 - jaro)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases from Ludusavi's own `can_normalize_title` test.
    #[test]
    fn matches_ludusavi_normalisation_cases() {
        for input in [
            "foo bar",
            "Foo Bar",
            "Foo Bar: Any Arbitrary Edition",
            "Foo Bar - Any Arbitrary Edition",
            "Foo Bar™ Any Arbitrary Edition",
            "Foo Bar® - Any Arbitrary Edition",
            "Foo Bar Game of the Year Edition",
            "Foo Bar Special Edition",
            "Foo Bar (2000)",
            "Foo:Bar",
            "Foo: Bar",
            "Fo'o Bar",
            "Foo \"Bar\"",
            "  Foo  Bar  ",
        ] {
            assert_eq!(normalize_title(input), "foo bar", "input: {input:?}");
        }
    }

    #[test]
    fn jaro_winkler_matches_the_reference_values() {
        // Textbook values for the algorithm.
        assert!((jaro_winkler("martha", "marhta") - 0.9611).abs() < 0.001);
        assert!((jaro_winkler("dixon", "dicksonx") - 0.8133).abs() < 0.001);
        assert_eq!(jaro_winkler("same", "same"), 1.0);
        assert_eq!(jaro_winkler("abc", "xyz"), 0.0);
        assert_eq!(jaro_winkler("", "x"), 0.0);
    }

    #[test]
    fn keeps_titles_that_only_look_like_editions() {
        // More than one word before "edition" may be the real title.
        assert_eq!(
            normalize_title("Deus Ex Human Revolution"),
            "deus ex human revolution"
        );
        assert_eq!(normalize_title("Edition"), "edition");
        assert_eq!(
            normalize_title("Sid Meier's Civilization® VI"),
            "sid meiers civilization vi"
        );
        assert_eq!(
            normalize_title("Yakuza 0 (Director)"),
            "yakuza 0 (director)"
        );
    }
}
