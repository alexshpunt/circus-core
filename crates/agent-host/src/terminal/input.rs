//! What a person or `hc send` types into the terminal.

use std::mem;

const ESCAPE: u8 = 0x1b;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const CTRL_C: u8 = 0x03;
const CTRL_U: u8 = 0x15;
const BACKSPACE: [u8; 2] = [0x08, 0x7f];

#[derive(Debug, PartialEq, Eq)]
pub enum Key {
    /// The draft is ready.
    Send(String),
    Interrupt,
}

/// Collects the keys into a draft of one message.
#[derive(Default)]
pub struct Input {
    /// Bytes of a sequence or a character that is not complete yet.
    rest: Vec<u8>,
    draft: String,
    pastes: bool,
}

impl Input {
    pub fn draft(&self) -> &str {
        &self.draft
    }

    /// `bytes` is everything that one read returned. A key arrives in one piece, so an escape at the end is the
    /// key and not the start of a sequence.
    pub fn read(&mut self, bytes: &[u8]) -> Vec<Key> {
        let mut bytes = [mem::take(&mut self.rest).as_slice(), bytes].concat();
        let mut keys = Vec::new();
        while !bytes.is_empty() {
            let used = if self.pastes {
                self.read_paste(&bytes)
            } else {
                self.read_key(&bytes, &mut keys)
            };
            if used == 0 {
                self.rest = bytes;
                break;
            }
            bytes.drain(..used);
        }
        keys
    }

    /// Returns how many bytes it used. Zero means that more bytes must come.
    fn read_paste(&mut self, bytes: &[u8]) -> usize {
        if bytes.starts_with(PASTE_END) {
            self.pastes = false;
            return PASTE_END.len();
        }
        if PASTE_END.starts_with(bytes) {
            return 0;
        }
        match bytes[0] {
            // A terminal pastes the end of a line as Enter.
            b'\r' => {
                self.draft.push('\n');
                1
            }
            _ => self.read_text(bytes),
        }
    }

    fn read_key(&mut self, bytes: &[u8], keys: &mut Vec<Key>) -> usize {
        match bytes[0] {
            // Two reads of a fast sender can come as one.
            ESCAPE if bytes.len() == 1 || bytes[1] == ESCAPE => {
                keys.push(Key::Interrupt);
                1
            }
            ESCAPE => self.read_sequence(bytes),
            b'\r' | b'\n' => {
                let message = mem::take(&mut self.draft);
                if !message.trim().is_empty() {
                    keys.push(Key::Send(message));
                }
                1
            }
            CTRL_C | CTRL_U => {
                self.draft.clear();
                1
            }
            key if BACKSPACE.contains(&key) => {
                self.draft.pop();
                1
            }
            _ => self.read_text(bytes),
        }
    }

    /// Only the start of a paste has a meaning here. Arrows and the like do nothing.
    fn read_sequence(&mut self, bytes: &[u8]) -> usize {
        if bytes.starts_with(PASTE_START) {
            self.pastes = true;
            return PASTE_START.len();
        }
        if bytes[1] != b'[' && bytes[1] != b'O' {
            // Alt with a key.
            return 2;
        }
        let end = bytes[2..]
            .iter()
            .position(|byte| (0x40..=0x7e).contains(byte));
        end.map_or(0, |end| end + 3)
    }

    /// Takes one character.
    fn read_text(&mut self, bytes: &[u8]) -> usize {
        let length = match bytes[0] {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        };
        let Some(character) = bytes.get(..length) else {
            return 0;
        };
        // Bytes that are no text do nothing.
        let characters = str::from_utf8(character).unwrap_or_default().chars();
        let is_text = |character: &char| !character.is_control() || "\n\t".contains(*character);
        self.draft.extend(characters.filter(is_text));
        length
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(text: &str) -> Key {
        Key::Send(text.to_owned())
    }

    #[test]
    fn a_paste_keeps_its_lines_and_enter_sends_it() {
        let mut input = Input::default();
        let keys = input.read("\x1b[200~one\rдва\n\x1b[31mthree\x1b[201~\r".as_bytes());
        assert_eq!(keys, [send("one\nдва\n[31mthree")]);
    }

    #[test]
    fn an_interrupt_and_a_message_can_come_at_once() {
        let mut input = Input::default();
        let keys = input.read(b"\x1b\x1b[200~go\x1b[201~\r");
        assert_eq!(keys, [Key::Interrupt, send("go")]);
    }

    #[test]
    fn a_split_read_changes_nothing() {
        let typed = "\x1b[200~два\x1b[201~!\r".as_bytes();
        for split in 2..typed.len() {
            let mut input = Input::default();
            let mut keys = input.read(&typed[..split]);
            keys.extend(input.read(&typed[split..]));
            assert_eq!(keys, [send("два!")], "split at {split}");
        }
    }

    #[test]
    fn typed_keys_edit_the_draft() {
        let mut input = Input::default();
        assert_eq!(input.read(b"gone\x03no\x7f\x1b[Aw"), []);
        assert_eq!(input.draft(), "nw");
        assert_eq!(input.read(b"\x1b"), [Key::Interrupt]);
        assert_eq!(
            input.read(b"\r\r"),
            [send("nw")],
            "an empty line is no message"
        );
    }
}
