//! Notifications that a program prints for its user: `OSC 9 ; text` and `OSC 777 ; notify ; title ; text`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

/// The bytes of one sequence. A longer one is no notification.
const LIMIT: usize = 4096;
const TITLE_CHARS: usize = 120;
const BODY_CHARS: usize = 400;
/// A program in a loop must not flood the user.
const AT_ONCE: usize = 5;
const WITHIN: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Notice {
    title: Option<String>,
    body: String,
}

/// Finds them in the output of one terminal, at whatever byte the output was split.
#[derive(Default)]
pub(crate) struct Notices {
    place: Place,
    body: Vec<u8>,
    told: VecDeque<Instant>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Place {
    #[default]
    Ground,
    Escape,
    Osc,
    /// Another string, such as a DCS. What looks like a sequence in it is data.
    Other,
    /// After an ESC in a string: the end of it, or the start of the next sequence.
    OscEscape,
    OtherEscape,
}

impl Notices {
    pub(crate) fn feed(&mut self, mut bytes: &[u8], now: Instant) -> Vec<Notice> {
        let mut found = Vec::new();
        loop {
            if self.place == Place::Ground {
                let Some(at) = bytes.iter().position(|&byte| byte == 0x1b) else { break };
                bytes = &bytes[at..];
            }
            let Some((&byte, rest)) = bytes.split_first() else { break };
            bytes = rest;
            self.place = match (self.place, byte) {
                (_, 0x18 | 0x1a) => Place::Ground,
                (Place::Osc, 0x1b) => Place::OscEscape,
                (Place::Other, 0x1b) => Place::OtherEscape,
                (Place::Osc, 0x07) | (Place::OscEscape, b'\\') => {
                    found.extend(read(&self.body).filter(|_| self.may_tell(now)));
                    Place::Ground
                }
                (Place::Osc, _) => {
                    // One byte more tells that it is too long.
                    if self.body.len() <= LIMIT {
                        self.body.push(byte);
                    }
                    Place::Osc
                }
                (Place::Other, _) => Place::Other,
                (_, 0x1b) => Place::Escape,
                (_, b']') => {
                    self.body.clear();
                    Place::Osc
                }
                (_, b'P' | b'X' | b'^' | b'_') => Place::Other,
                _ => Place::Ground,
            };
        }
        found
    }

    fn may_tell(&mut self, now: Instant) -> bool {
        self.told.retain(|&at| now.saturating_duration_since(at) < WITHIN);
        let may = self.told.len() < AT_ONCE;
        if may {
            self.told.push_back(now);
        }
        may
    }
}

fn read(sequence: &[u8]) -> Option<Notice> {
    if sequence.len() > LIMIT {
        return None;
    }
    let sequence = String::from_utf8_lossy(sequence);
    let (title, body) = match sequence.split_once(';')? {
        ("9", text) if !is_of_conemu(text) => ("", text),
        ("777", rest) => {
            let text = rest.strip_prefix("notify;")?;
            text.split_once(';').unwrap_or(("", text))
        }
        _ => return None,
    };
    let (title, body) = (clean(title, TITLE_CHARS), clean(body, BODY_CHARS));
    match (title.is_empty(), body.is_empty()) {
        (true, true) => None,
        (false, true) => Some(Notice { title: None, body: title }),
        (is_untitled, false) => Some(Notice { title: (!is_untitled).then_some(title), body }),
    }
}

/// ConEmu and Windows Terminal have commands with a number there, such as `9;4;1;50` for the progress.
fn is_of_conemu(text: &str) -> bool {
    let number = text.split(';').next().unwrap_or_default();
    (1..=2).contains(&number.len()) && number.bytes().all(|byte| byte.is_ascii_digit())
}

/// One line without control characters.
fn clean(text: &str, limit: usize) -> String {
    let words: Vec<_> =
        text.split(|c: char| c.is_control() || c.is_whitespace()).filter(|word| !word.is_empty()).collect();
    words.join(" ").chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(title: Option<&str>, body: &str) -> Notice {
        Notice { title: title.map(str::to_owned), body: body.to_owned() }
    }

    fn found(output: &[u8]) -> Vec<Notice> {
        Notices::default().feed(output, Instant::now())
    }

    #[test]
    fn reads_both_forms_at_every_split() {
        let tests = notice(Some("Tests"), "2 failed; 40 passed");
        for (output, expected) in [
            ("a\x1b]9;Build is done\x07b", notice(None, "Build is done")),
            ("\x1b]9;Готово 🎉\x1b\\", notice(None, "Готово 🎉")),
            ("\x1b]777;notify;Tests;2 failed; 40 passed\x1b\\", tests),
            ("\x1b]777;notify;Only a title\x07", notice(None, "Only a title")),
            ("\x1b]777;notify;Only a title;\x07", notice(None, "Only a title")),
            ("\x1b]0;left open\x1b]9;  two\nlines \x07", notice(None, "two lines")),
        ] {
            for split in 0..=output.len() {
                let (mut notices, (before, after)) = (Notices::default(), output.as_bytes().split_at(split));
                let mut all = notices.feed(before, Instant::now());
                all.extend(notices.feed(after, Instant::now()));
                assert_eq!(all, std::slice::from_ref(&expected), "{output:?} at {split}");
            }
        }
    }

    #[test]
    fn leaves_everything_else_alone() {
        for output in [
            "\x1b]9;4;1;50\x07",
            "\x1b]9;12\x07",
            "\x1b]9;9;\"C:\\shop\"\x07",
            "\x1b]9;\x07",
            "\x1b]9\x07",
            "\x1b]777;notify;;\x07",
            "\x1b]777;precmd\x07",
            "\x1b]0;title\x07",
            "\x1b]9;stopped\x18\x07",
            "\x1b]9;never ends",
            "\x1bPq\x1b[0m\x07]9;data\x07\x1b\\",
        ] {
            assert_eq!(found(output.as_bytes()), [], "{output:?}");
        }
        assert_eq!(found(b"\x1bPdata]9;no\x07\x1b\\\x1b]9;yes\x07"), [notice(None, "yes")]);
    }

    #[test]
    fn keeps_a_notification_short() {
        let of = |size| found(format!("\x1b]9;{}\x07", "a".repeat(size)).as_bytes());
        assert_eq!(of(LIMIT - 2), [notice(None, &"a".repeat(BODY_CHARS))]);
        assert_eq!(of(LIMIT - 1), []);
    }

    #[test]
    fn a_loop_does_not_flood_the_user() {
        let (mut notices, start) = (Notices::default(), Instant::now());
        let many = b"\x1b]9;again\x07".repeat(AT_ONCE + 3);
        assert_eq!(notices.feed(&many, start).len(), AT_ONCE);
        assert_eq!(notices.feed(&many, start + WITHIN / 2).len(), 0);
        assert_eq!(notices.feed(&many, start + WITHIN).len(), AT_ONCE);
    }
}
