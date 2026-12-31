//! Prepares texts from session files for display: one line, bounded length and no secrets.

use mon_collect::redact::redact_text;

use crate::activity::TITLE;

/// Bytes considered before cleaning. Requests can contain whole pasted files.
const CONSIDERED: usize = 16 * 1024;

/// Returns the text on one line with at most `limit` characters, or `None` if nothing remains.
pub fn clean(text: &str, limit: usize) -> Option<String> {
    // Redact before shortening so that a cut cannot hide the beginning of a secret.
    let mut end = text.len().min(CONSIDERED);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let text = redact_text(&without_tags(&text[..end]));
    let mut line = String::new();
    let mut length = 0;
    for word in text.split_whitespace() {
        let word_length = word.chars().count();
        if length + word_length + usize::from(length > 0) > limit {
            if length == 0 {
                line.extend(word.chars().take(limit.saturating_sub(1)));
            }
            line.push('…');
            return Some(line);
        }
        if length > 0 {
            line.push(' ');
            length += 1;
        }
        line.push_str(word);
        length += word_length;
    }
    (!line.is_empty()).then_some(line)
}

/// Like [`clean`] for sentences. Drops Markdown emphasis, which would show as bare characters.
pub fn prose(text: &str, limit: usize) -> Option<String> {
    clean(&text.replace("**", "").replace('`', ""), limit)
}

/// The work a Git branch is named after: `fix/12-search-page` is `Search page`. Main branches and
/// invented names say nothing about it.
pub fn topic(branch: &str) -> Option<String> {
    if branch.starts_with("claude/") || branch.starts_with("worktree-") {
        return None;
    }
    let name = branch.rsplit('/').next()?;
    if matches!(
        name,
        "main" | "master" | "trunk" | "develop" | "dev" | "HEAD"
    ) {
        return None;
    }
    let words: Vec<&str> = name
        .split(['-', '_', ' '])
        .filter(|word| !word.is_empty())
        .collect();
    let is_number = |word: &&str| word.chars().all(|character| character.is_ascii_digit());
    let first = words.iter().position(|word| !is_number(word))?;
    let topic = words[first..].join(" ");
    let mut characters = topic.chars();
    let initial = characters.next()?;
    clean(
        &format!("{}{}", initial.to_uppercase(), characters.as_str()),
        TITLE,
    )
}

/// Removes `<name …>` and `</name>` markers the agents add around their own notes. Comparisons and
/// placeholders such as `a < b` stay.
fn without_tags(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        output.push_str(&rest[..start]);
        let tag = &rest[start + 1..];
        let named = tag.strip_prefix('/').unwrap_or(tag);
        let end = tag.find('>').filter(|end| {
            *end < 200
                && named.starts_with(|character: char| character.is_ascii_lowercase())
                && !tag[..*end].contains(['<', '\n'])
        });
        match end {
            Some(end) => {
                output.push(' ');
                rest = &tag[end + 1..];
            }
            None => {
                output.push('<');
                rest = tag;
            }
        }
    }
    output.push_str(rest);
    output
}

/// Milliseconds since the Unix epoch for `2026-03-04T05:06:07.089Z`, the only form both agents
/// write.
pub fn parse_time(text: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| -> Option<u64> { text.get(range)?.parse().ok() };
    let separators = [(4, '-'), (7, '-'), (10, 'T'), (13, ':'), (16, ':')];
    if !text.ends_with('Z')
        || separators.iter().any(|(at, separator)| {
            !text
                .get(*at..)
                .is_some_and(|rest| rest.starts_with(*separator))
        })
    {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Count days with years starting in March so that leap days come last.
    let shifted = if month <= 2 { year - 1 } else { year };
    let month_index = (month + 9) % 12;
    let days = shifted * 365 + shifted / 4 - shifted / 100
        + shifted / 400
        + (month_index * 153 + 2) / 5
        + day
        - 1;
    let days = days.checked_sub(719_468)?;
    let fraction = text.get(20..text.len() - 1).unwrap_or_default();
    let millis = format!("{fraction:0<3}").get(..3)?.parse::<u64>().ok()?;
    Some(
        ((days * 24 + number(11..13)?) * 60 + number(14..16)?) * 60_000
            + number(17..19)? * 1000
            + millis,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_become_one_bounded_line_without_markers_or_secrets() {
        assert_eq!(
            clean("  Build the shop\n\n and  test it ", 100).as_deref(),
            Some("Build the shop and test it")
        );
        assert_eq!(clean("one two three", 8).as_deref(), Some("one two…"));
        assert_eq!(clean("ä".repeat(20).as_str(), 5).as_deref(), Some("ääää…"));
        assert_eq!(clean(" \n ", 10), None);
        assert_eq!(
            clean("<note kind=\"a\">Fix if a < b</note>", 100).as_deref(),
            Some("Fix if a < b")
        );
        assert_eq!(
            prose("**Done**: `make` works", 100).as_deref(),
            Some("Done: make works")
        );
        let shown = clean("SHOP_TOKEN=abc123 cargo test", 100).unwrap();
        assert!(
            !shown.contains("abc123") && shown.ends_with("cargo test"),
            "{shown}"
        );
        // A pasted file is cut within a character without a panic.
        assert!(clean(&"ä".repeat(CONSIDERED), 40).is_some());
    }

    #[test]
    fn branches_name_the_work() {
        for (branch, expected) in [
            ("task/12-search-page-is-slow", Some("Search page is slow")),
            ("fix/übersicht_im_shop", Some("Übersicht im shop")),
            ("vouchers", Some("Vouchers")),
            ("shop-7-vouchers", Some("Shop 7 vouchers")),
            ("task/12", None),
            ("main", None),
            ("claude/hopeful-lake-3f2a", None),
            ("worktree-hopeful-lake", None),
            ("", None),
        ] {
            assert_eq!(topic(branch).as_deref(), expected, "{branch}");
        }
    }

    #[test]
    fn times_are_read_and_other_texts_refused() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_time("2024-02-29T12:30:15.250Z"),
            Some(1_709_209_815_250)
        );
        assert_eq!(
            parse_time("2026-01-01T00:00:00.5Z"),
            Some(1_767_225_600_500)
        );
        for text in [
            "",
            "yesterday",
            "2026-13-01T00:00:00Z",
            "2026-01-01 00:00:00",
            "ä026-01-01T00:00:00Z",
        ] {
            assert_eq!(parse_time(text), None, "{text}");
        }
    }
}
