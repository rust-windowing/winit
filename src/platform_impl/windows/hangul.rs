//! Putting a syllable back together that the Korean IME closed too early.
//!
//! When a mouse button is pressed while the thread is busy, the IME ends its composition ahead of
//! the keys still waiting in the queue. The rest of the syllable then arrives as loose jamo.

const LEADS: &str = "ㄱㄲㄴㄷㄸㄹㅁㅂㅃㅅㅆㅇㅈㅉㅊㅋㅌㅍㅎ";
const VOWELS: &str = "ㅏㅐㅑㅒㅓㅔㅕㅖㅗㅘㅙㅚㅛㅜㅝㅞㅟㅠㅡㅢㅣ";
/// The first one stands for "no final consonant".
const TAILS: &str = " ㄱㄲㄳㄴㄵㄶㄷㄹㄺㄻㄼㄽㄾㄿㅀㅁㅂㅄㅅㅆㅇㅈㅊㅋㅌㅍㅎ";
const PAIRS: &str = "ㅗㅏㅘ ㅗㅐㅙ ㅗㅣㅚ ㅜㅓㅝ ㅜㅔㅞ ㅜㅣㅟ ㅡㅣㅢ ㄱㅅㄳ ㄴㅈㄵ ㄴㅎㄶ ㄹㄱㄺ \
                     ㄹㅁㄻ ㄹㅂㄼ ㄹㅅㄽ ㄹㅌㄾ ㄹㅍㄿ ㄹㅎㅀ ㅂㅅㅄ";

fn index(table: &str, jamo: char) -> Option<u32> {
    table.chars().position(|c| c == jamo).map(|i| i as u32)
}

fn at(table: &str, index: u32) -> char {
    table.chars().nth(index as usize).unwrap_or(' ')
}

fn paired(first: char, second: char) -> Option<char> {
    let pair = PAIRS.split_whitespace().find(|pair| pair.chars().take(2).eq([first, second]))?;
    pair.chars().nth(2)
}

fn unpaired(both: char) -> Option<(char, char)> {
    let mut pair = PAIRS.split_whitespace().find(|pair| pair.ends_with(both))?.chars();
    Some((pair.next()?, pair.next()?))
}

fn syllable(lead: u32, vowel: u32, tail: u32) -> Option<char> {
    char::from_u32(0xac00 + (lead * 21 + vowel) * 28 + tail)
}

/// `text` with the jamo typed after it, as if the composition had never been interrupted. `None`
/// when they do not belong to one syllable.
pub fn join(text: &str, next: &str) -> Option<String> {
    let mut next = next.chars();
    let (jamo, None) = (next.next()?, next.next()) else { return None };
    let last = text.chars().last()?;
    let mut joined = text[..text.len() - last.len_utf8()].to_owned();
    let vowel = index(VOWELS, jamo);

    if !('가'..='힣').contains(&last) {
        joined.push(match (index(LEADS, last), vowel) {
            (Some(lead), Some(vowel)) => syllable(lead, vowel, 0)?,
            _ => paired(last, jamo)?,
        });
        return Some(joined);
    }

    let code = last as u32 - 0xac00;
    let (lead, middle, tail) = (code / 588, code / 28 % 21, code % 28);
    match (tail, vowel) {
        (0, Some(_)) => {
            let both = index(VOWELS, paired(at(VOWELS, middle), jamo)?)?;
            joined.push(syllable(lead, both, 0)?);
        },
        (0, None) => {
            let tail = index(TAILS, jamo).filter(|&tail| tail > 0)?;
            joined.push(syllable(lead, middle, tail)?);
        },
        // The final consonant, or its second half, starts the next syllable.
        (_, Some(vowel)) => {
            let tail = at(TAILS, tail);
            let (stays, moves) = unpaired(tail).unwrap_or((' ', tail));
            joined.push(syllable(lead, middle, index(TAILS, stays)?)?);
            joined.push(syllable(index(LEADS, moves)?, vowel, 0)?);
        },
        (_, None) => {
            let both = index(TAILS, paired(at(TAILS, tail), jamo)?)?;
            joined.push(syllable(lead, middle, both)?);
        },
    }
    Some(joined)
}

#[test]
fn joins_what_the_ime_cut() {
    for (text, next, joined) in [
        ("그", "ㄹ", Some("글")),
        ("ㄱ", "ㅡ", Some("그")),
        ("한그", "ㄹ", Some("한글")),
        ("고", "ㅏ", Some("과")),
        ("달", "ㄱ", Some("닭")),
        ("닭", "ㅏ", Some("달가")),
        ("글", "ㅏ", Some("그라")),
        ("갔", "ㅏ", Some("가싸")),
        ("ㅗ", "ㅣ", Some("ㅚ")),
        ("그", "ㄺ", Some("긁")),
        ("한", "ㄱ", None),
        ("그", "ㄸ", None),
        ("그", " ", None),
        ("가", "ㅏ", None),
        ("그", "라", None),
        ("a", "ㅏ", None),
        ("", "ㅏ", None),
        ("그", "", None),
    ] {
        assert_eq!(join(text, next).as_deref(), joined, "{text} + {next}");
    }
}
