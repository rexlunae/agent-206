use a206_injection_scan::{find, remove_hidden};
use veritest::{model_check, property};

const BLACK_FLAG: char = '\u{1F3F4}';
const TAG_G: char = '\u{E0067}';
const CANCEL_TAG: char = '\u{E007F}';

fn is_tag(c: char) -> bool {
    ('\u{E0000}'..='\u{E007F}').contains(&c)
}

fn has_non_flag_tag(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == BLACK_FLAG
            && let Some(rel) = chars[i + 1..].iter().position(|c| *c == CANCEL_TAG)
            && rel > 0
            && chars[i + 1..i + 1 + rel]
                .iter()
                .all(|c| ('\u{E0020}'..='\u{E007E}').contains(c))
        {
            i += rel + 2;
            continue;
        }
        if is_tag(chars[i]) {
            return true;
        }
        i += 1;
    }
    false
}

#[property(cases = 256, seed = 0xa206_0010)]
fn remove_hidden_is_idempotent_and_find_is_sorted(base: String, tag_bytes: Vec<u8>) {
    let mut text = String::new();
    let mut chars = base.chars();
    for (idx, b) in tag_bytes.iter().enumerate() {
        if let Some(ch) = chars.next() {
            text.push(ch);
        }
        match b % 4 {
            0 => text.push(char::from_u32(0xE0020 + u32::from(*b % 95)).expect("valid tag scalar")),
            1 => text.push(BLACK_FLAG),
            2 => text.push(CANCEL_TAG),
            _ if idx % 2 == 0 => text.push(TAG_G),
            _ => {}
        }
    }
    text.extend(chars);

    let (cleaned, _runs) = remove_hidden(text);
    let (cleaned_twice, runs_twice) = remove_hidden(cleaned.clone());
    assert_eq!(cleaned_twice, cleaned);
    assert_eq!(runs_twice, 0);

    let found = find(&cleaned);
    for pair in found.windows(2) {
        assert!(pair[0].kind < pair[1].kind, "find output must be sorted");
    }
    for item in found {
        assert!(item.count > 0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum AppendChar {
    PlainA,
    Flag,
    TagG,
    Cancel,
}

#[model_check(max_states = 4_000, max_depth = 5, seed = 0xa206_0011)]
fn remove_hidden_flag_and_bare_tag_state_machine() {
    init! {
        String::new()
    }

    actions! {
        AppendChar::PlainA,
        AppendChar::Flag,
        AppendChar::TagG,
        AppendChar::Cancel,
    }

    step! {
        |state: &String, action: &AppendChar| {
            if state.chars().count() >= 5 {
                return None;
            }
            let mut next = state.clone();
            next.push(match action {
                AppendChar::PlainA => 'a',
                AppendChar::Flag => BLACK_FLAG,
                AppendChar::TagG => TAG_G,
                AppendChar::Cancel => CANCEL_TAG,
            });
            Some(next)
        }
    }

    invariant! {
        |state: &String| {
            let (cleaned, _runs) = remove_hidden(state.clone());
            let (twice, runs_twice) = remove_hidden(cleaned.clone());
            if twice != cleaned || runs_twice != 0 {
                return false;
            }
            if cleaned.chars().filter(|c| *c == 'a').count()
                != state.chars().filter(|c| *c == 'a').count()
            {
                return false;
            }
            if has_non_flag_tag(&cleaned) {
                return false;
            }
            // A complete valid subdivision flag sequence must be preserved.
            let flag_seq = format!("{BLACK_FLAG}{TAG_G}{CANCEL_TAG}");
            !state.contains(&flag_seq) || cleaned.contains(&flag_seq)
        }
    }
}
