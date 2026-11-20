use runx_contracts::{TextEdit, TextReplacement};

/// One editor for native file edits and package authoring. Exact text runs
/// sequentially; line ranges address the original snapshot, without overlap.
pub(crate) fn edit_text(
    path: &str,
    text: &str,
    edits: &[TextEdit],
) -> Result<(String, u64), String> {
    if edits.is_empty() {
        return Err("edits names at least one edit".to_owned());
    }
    if matches!(edits[0], TextEdit::Lines { .. }) {
        return edit_lines(path, text, edits);
    }
    let replacements = edits
        .iter()
        .map(|edit| match edit {
            TextEdit::Replace(replacement) => Ok(replacement),
            TextEdit::Lines { .. } => {
                Err("use exact replacements or line ranges, never both in one file".to_owned())
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    replace_text(path, text, replacements)
}

pub(crate) fn replace_text<'a>(
    path: &str,
    text: &str,
    edits: impl IntoIterator<Item = &'a TextReplacement>,
) -> Result<(String, u64), String> {
    let mut contents = text.to_owned();
    let mut replacements = 0;
    for (
        index,
        TextReplacement {
            line,
            old,
            new,
            replace_all,
        },
    ) in edits.into_iter().enumerate()
    {
        if old.is_empty() {
            return Err(format!("edit {index} names no old text"));
        }
        if old == new {
            return Err(format!("edit {index} changes nothing"));
        }
        let range = match line {
            Some(line) => {
                let line = usize::try_from(line.get() - 1).unwrap_or(usize::MAX);
                let mut lines = contents.split_inclusive('\n');
                let offset = lines.by_ref().take(line).map(str::len).sum::<usize>();
                let text = lines
                    .next()
                    .ok_or_else(|| format!("edit {index}: its line is outside {path}"))?;
                offset..offset + text.len()
            }
            None => 0..contents.len(),
        };
        let on = line.map_or_else(String::new, |line| format!(" on line {line}"));
        let selected = &contents[range.clone()];
        let found = selected.matches(old.as_str()).count();
        match (found, replace_all) {
            (0, _) => return Err(format!("edit {index}: its old text is not in {path}{on}")),
            (1, _) | (_, true) => {
                let changed = selected.replace(old.as_str(), new);
                contents.replace_range(range, &changed);
            }
            (found, false) => {
                return Err(format!(
                    "edit {index}: its old text occurs {found} times in {path}{on}; narrow it to one line, make it unique or set replace_all"
                ));
            }
        }
        replacements += found as u64;
    }
    if replacements == 0 {
        return Err("edits names at least one edit".to_owned());
    }
    Ok((contents, replacements))
}

fn edit_lines(path: &str, text: &str, edits: &[TextEdit]) -> Result<(String, u64), String> {
    let mut offsets = vec![0];
    for line in text.split_inclusive('\n') {
        offsets.push(offsets.last().copied().unwrap_or(0) + line.len());
    }
    let mut ranges = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        let TextEdit::Lines {
            start_line,
            line_count,
            new,
        } = edit
        else {
            return Err("use exact replacements or line ranges, never both in one file".to_owned());
        };
        let start = usize::try_from(start_line.get() - 1).ok();
        let end = start_line
            .get()
            .checked_sub(1)
            .and_then(|start| start.checked_add(*line_count))
            .and_then(|end| usize::try_from(end).ok());
        let Some((start, end)) = start
            .zip(end)
            .and_then(|(start, end)| offsets.get(start).zip(offsets.get(end)))
        else {
            return Err(format!("edit {index}: its line range is outside {path}"));
        };
        if &text[*start..*end] == new {
            return Err(format!("edit {index} changes nothing"));
        }
        ranges.push((*start, *end, new));
    }
    ranges.sort_by_key(|(start, end, _)| (*start, *end));
    if ranges
        .windows(2)
        .any(|pair| pair[0].0 == pair[1].0 || pair[0].1 > pair[1].0)
    {
        return Err(format!("line ranges overlap in {path}"));
    }
    let mut contents = text.to_owned();
    for (start, end, new) in ranges.into_iter().rev() {
        contents.replace_range(start..end, new);
    }
    Ok((contents, edits.len() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_keep_original_coordinates_and_exact_bytes() -> Result<(), Box<dyn std::error::Error>>
    {
        let edits: Vec<TextEdit> = serde_json::from_value(serde_json::json!([
            {"start_line":1,"line_count":1,"new":"first\ninserted\n"},
            {"start_line":3,"line_count":1,"new":"last \\d+"}
        ]))?;
        assert_eq!(
            edit_text("demo", "α\r\nβ\r\nγ", &edits)?.0,
            "first\ninserted\nβ\r\nlast \\d+"
        );
        let insert: Vec<TextEdit> = serde_json::from_value(serde_json::json!([
            {"start_line":4,"line_count":0,"new":"\nappended"}
        ]))?;
        assert_eq!(
            edit_text("demo", "α\r\nβ\r\nγ", &insert)?.0,
            "α\r\nβ\r\nγ\nappended"
        );
        for edits in [
            serde_json::json!([{"start_line":5,"line_count":0,"new":"bad"}]),
            serde_json::json!([{"start_line":1,"line_count":2,"new":"a"},{"start_line":2,"line_count":1,"new":"b"}]),
            serde_json::json!([{"start_line":1,"line_count":0,"new":"a"},{"start_line":1,"line_count":1,"new":"b"}]),
            serde_json::json!([{"start_line":1,"line_count":1,"new":"a"},{"old":"γ","new":"b"}]),
        ] {
            assert!(
                edit_text(
                    "demo",
                    "α\r\nβ\r\nγ",
                    &serde_json::from_value::<Vec<TextEdit>>(edits)?
                )
                .is_err()
            );
        }
        Ok(())
    }
}
