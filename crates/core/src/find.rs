//! Finding a page, a conversation or an action by a few letters of its name.

/// How well `query`, in lower case, names something called `title`, best
/// first; `None` when it does not. `about` is what else is said of it.
pub fn rank<'a>(title: &str, about: impl IntoIterator<Item = &'a str>, query: &str) -> Option<u8> {
    let title = title.to_lowercase();
    let word_starts = |text: &str| {
        text.split(|c: char| !c.is_alphanumeric())
            .any(|word| word.starts_with(query))
    };
    if title.starts_with(query) {
        return Some(0);
    }
    if word_starts(&title) {
        return Some(1);
    }
    if title.contains(query) {
        return Some(2);
    }
    if about
        .into_iter()
        .any(|text| word_starts(&text.to_lowercase()))
    {
        return Some(3);
    }
    // Letters in order, as in "nc" for "New conversation".
    let mut letters = title.chars();
    query
        .chars()
        .filter(|c| !c.is_whitespace())
        .all(|wanted| letters.any(|c| c == wanted))
        .then_some(4)
}

/// The `entries` that `query` matches, best match first and otherwise in the
/// order they came; all of them for an empty query.
pub fn filter<T>(entries: Vec<T>, query: &str, rank: impl Fn(&T, &str) -> Option<u8>) -> Vec<T> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return entries;
    }
    let mut ranked: Vec<_> = entries
        .into_iter()
        .filter_map(|entry| rank(&entry, &query).map(|rank| (rank, entry)))
        .collect();
    // A stable sort keeps the order within each rank.
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, entry)| entry).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_match_comes_first() {
        let find = |query: &str| {
            let names = vec!["Import settings", "New conversation", "Settings", "Reset"];
            filter(names, query, |name, query| rank(name, [], query))
        };
        assert_eq!(find("set"), ["Settings", "Import settings", "Reset"]);
        assert_eq!(find("nc"), ["New conversation"]);
        assert_eq!(find("zzz"), Vec::<&str>::new());
        assert_eq!(find(" ").len(), 4);
        assert_eq!(rank("Home", ["Pages"], "page"), Some(3));
    }
}
