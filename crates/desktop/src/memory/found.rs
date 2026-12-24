//! What the memory extension found, read from the text it answers with.

/// A part of a note that has the words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    /// Where the part starts, counted from 1.
    pub line: u32,
    pub text: String,
}

/// The parts found, best first, and what else the extension says, such as
/// that nothing was found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub hits: Vec<Hit>,
    pub says: Vec<String>,
}

/// `path:first-last (score 1.00)`, the line above each part.
fn heading(line: &str) -> Option<Hit> {
    let (place, score) = line.strip_suffix(')')?.rsplit_once(" (score ")?;
    score.parse::<f64>().ok()?;
    let (path, lines) = place.rsplit_once(':')?;
    let (first, last) = lines.split_once('-')?;
    last.parse::<u32>().ok()?;
    Some(Hit {
        path: path.to_owned(),
        line: first.parse().ok()?,
        text: String::new(),
    })
}

/// A block about the search itself, after the parts found.
fn is_notice(block: &str) -> bool {
    let notice = block.starts_with("[skipped ") || block.starts_with("[stopped at ");
    notice && block.ends_with(']')
}

impl Found {
    pub fn parse(text: &str) -> Self {
        let mut found = Self::default();
        for block in text.split("\n\n") {
            let (first, rest) = block.split_once('\n').unwrap_or((block, ""));
            if let Some(mut hit) = heading(first) {
                hit.text = rest.to_owned();
                found.hits.push(hit);
            } else if let Some(hit) = found.hits.last_mut().filter(|_| !is_notice(block)) {
                // A blank line within the part.
                hit.text.push('\n');
                hit.text.push_str(block);
            } else if !block.trim().is_empty() {
                found.says.push(block.trim_matches(['[', ']']).to_owned());
            }
        }
        for hit in &mut found.hits {
            hit.text = hit.text.trim().to_owned();
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> String {
        a206_core::Id::new_v4().simple().to_string()
    }

    #[test]
    fn parts_and_notices_are_told_apart() {
        let (first, second, folder) = (words(), words(), words());
        let text = format!(
            "MEMORY.md:3-9 (score 2.41)\n# {first}\n\n[a list]\n\nmemory/a:b/{folder}.md:12-12 (score 0.30)\n{second}\n\n[skipped 2 files that are not UTF-8 text]"
        );
        let found = Found::parse(&text);
        let hit = |path: String, line, text: String| Hit { path, line, text };
        assert_eq!(
            found.hits,
            [
                hit("MEMORY.md".to_owned(), 3, format!("# {first}\n[a list]")),
                hit(format!("memory/a:b/{folder}.md"), 12, second),
            ]
        );
        assert_eq!(found.says, ["skipped 2 files that are not UTF-8 text"]);
    }

    #[test]
    fn finding_nothing_is_said_as_the_extension_says_it() {
        let says = format!("no matches in {} memory files", words().len());
        let found = Found::parse(&says);
        assert_eq!(
            found,
            Found {
                hits: vec![],
                says: vec![says]
            }
        );
        assert_eq!(Found::parse(""), Found::default());
    }
}
