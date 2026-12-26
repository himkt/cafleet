use regex::Regex;
use serde_json::json;
use unicode_width::{UnicodeWidthChar, char_iter_width};

fn ranges(matches: impl Fn(char) -> bool) -> Vec<(u32, u32)> {
    let mut result: Vec<(u32, u32)> = Vec::new();
    for c in (char::MIN..=char::MAX).filter(|&c| matches(c)) {
        let code = u32::from(c);
        if let Some((_, last)) = result.last_mut().filter(|(_, last)| *last + 1 == code) {
            *last = code;
        } else {
            result.push((code, code));
        }
    }
    result
}

fn main() {
    let selector = Regex::new(r"\p{Variation_Selector}").unwrap();
    let mut variations = Vec::new();
    let mut emoji = None;
    for mark in (char::MIN..=char::MAX).take_while(|c| c.len_utf16() == 1) {
        if !selector.is_match(mark.encode_utf8(&mut [0; 4])) {
            continue;
        }
        let pair_width = |base| char_iter_width([base, mark].into_iter());
        let changes = ranges(|base| {
            base.width()
                .is_some_and(|w| w > 0 && (pair_width(base) > 1) != (w > 1))
        });
        if changes.is_empty() {
            continue;
        }
        if ('0'..='9').all(|digit| pair_width(digit) == 2) {
            assert!(emoji.replace(u32::from(mark)).is_none());
        }
        variations.push((u32::from(mark), changes));
    }
    println!(
        "{}",
        json!({
            "replacementCharacter": u32::from(char::REPLACEMENT_CHARACTER),
            "emojiSelector": emoji.expect("emoji presentation widens digits"),
            "zeroWidth": ranges(|c| c.width() == Some(0)),
            "wideWidth": ranges(|c| c.width().is_some_and(|w| w > 1)),
            "variations": variations,
        })
    );
}
