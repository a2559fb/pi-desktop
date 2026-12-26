/// Continue Markdown lists at a UTF-8 cursor offset; an empty item ends the list.
/// Returning None lets the native editor handle normal newlines and selections.
pub fn continue_list(text: &str, cursor: usize) -> Option<(String, usize)> {
    let before = text.get(..cursor)?;
    let line = before.rsplit('\n').next()?;
    let item = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - item.len()];
    let digits = item.bytes().take_while(u8::is_ascii_digit).count();
    let (prefix, body) = if (1..=9).contains(&digits) {
        let rest = &item[digits..];
        let sep = [". ", ") ", "、"]
            .into_iter()
            .find(|s| rest.starts_with(s))?;
        let next = item[..digits].parse::<u32>().ok()? + 1;
        (format!("{next:0digits$}{sep}"), &rest[sep.len()..])
    } else {
        let marker = ["- ", "* ", "+ "]
            .into_iter()
            .find(|m| item.starts_with(m))?;
        let rest = &item[marker.len()..];
        if let Some(body) = ["[ ] ", "[x] ", "[X] "]
            .iter()
            .find_map(|m| rest.strip_prefix(m))
        {
            (format!("{marker}[ ] "), body)
        } else {
            (marker.to_owned(), rest)
        }
    };
    let tail = &text[cursor..];
    let mut out = if body.trim().is_empty() {
        if !tail.split('\n').next()?.trim().is_empty() {
            return None;
        }
        before[..before.len() - line.len()].to_owned()
    } else {
        format!("{before}\n{indent}{prefix}")
    };
    let pos = out.len();
    out.push_str(tail);
    Some((out, pos))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbered_and_nested_lists() {
        for (line, expected) in [
            ("1. 中文", "1. 中文\n2. "),
            ("  09) abc", "  09) abc\n  10) "),
            ("3、甲", "3、甲\n4、"),
            ("- [x] task", "- [x] task\n- [ ] "),
            ("1. abc\n2. ", "1. abc\n"),
        ] {
            assert_eq!(
                continue_list(line, line.len()),
                Some((expected.into(), expected.len()))
            );
        }
        assert_eq!(continue_list("普通文本", 3), None);
        assert_eq!(continue_list("1. 中文", 4), None);
        assert_eq!(
            continue_list("1. 中文", 6),
            Some(("1. 中\n2. 文".into(), 10))
        );
    }
}
