//! A list of texts as people edit it: one a line.

/// `value` as part of a line: as it is, or as a JSON string when a line would
/// not say it whole.
pub(crate) fn write_one(value: &str, plain: bool) -> String {
    if plain && !value.trim_start().starts_with('"') && !value.contains(char::is_control) {
        value.to_owned()
    } else {
        serde_json::Value::from(value).to_string()
    }
}

/// What [`write_one`] wrote; text that is no JSON string is itself.
pub(crate) fn read_one(text: &str) -> String {
    let quoted = text.trim();
    let quoted = quoted
        .starts_with('"')
        .then(|| serde_json::from_str(quoted));
    match quoted {
        Some(Ok(value)) => value,
        _ => text.to_owned(),
    }
}

/// `values` as text to edit, one a line. [`read`] reads the same back.
pub fn write(values: &[String]) -> String {
    let lines = values
        .iter()
        .map(|value| write_one(value, !value.is_empty() && value.trim() == value));
    lines.collect::<Vec<_>>().join("\n")
}

/// The texts of `text`, one a line without the blanks around it. One in
/// double quotes is a JSON string, which can hold any text.
pub fn read(text: &str) -> Vec<String> {
    said(text).map(read_one).collect()
}

/// The texts of `text` as they stand, one a line without the blanks around
/// it: quotes are part of them.
pub fn plain(text: &str) -> Vec<String> {
    said(text).map(str::to_owned).collect()
}

fn said(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|line| !line.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_reads_back_as_it_was() {
        let word = uuid::Uuid::new_v4().simple().to_string();
        let values = [
            word.clone(),
            String::new(),
            format!(" {word} "),
            format!("{word}\n{word}"),
            format!("\"{word}\""),
            format!(" \"{word}\""),
            format!("\"{word}\" and = {word}"),
            format!("--{word}={{\"a\": 1}}"),
        ];
        let lines = write(&values);
        assert_eq!(lines.lines().count(), values.len(), "{lines}");
        assert_eq!(read(&lines), values);
    }

    #[test]
    fn quotes_are_json_only_where_the_reader_says_so() {
        let word = uuid::Uuid::new_v4().simple().to_string();
        let quoted = format!("\"{word}\"");
        let text = format!("--stdio\n\n  {quoted} \n\"");
        assert_eq!(read(&text), ["--stdio", &word, "\""]);
        assert_eq!(plain(&text), ["--stdio", &quoted, "\""]);
    }
}
