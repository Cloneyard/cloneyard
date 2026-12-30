//! What a program's output says to its terminal: the OSC 7501 status probe and reports, and the private modes it sets.

use std::collections::BTreeMap;
use std::mem;

use serde::{Deserialize, Serialize};

/// The longest control sequence kept; a longer one is skipped to its end.
const LIMIT: usize = 64 * 1024;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

/// What the scanner found in a program's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// `OSC 7501 ; ?`: the program asks whether the terminal takes its status reports.
    Probe,
    /// A report about the program itself, as opposed to one with an `id`, which is about one of its tasks.
    Report(Report),
}

/// One OSC 7501 report, as its fields: `state`, `app`, `kind` and so on, with `msg` and `title` decoded from base64.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Report(pub BTreeMap<String, String>);

impl Report {
    /// The holder's own report on a program that is silent at its start, as Claude Code is while a dialog waits for an answer.
    #[must_use]
    pub fn at_dialog() -> Self {
        Self(BTreeMap::from(
            [("state", "blocked"), ("kind", "startup")]
                .map(|(key, value)| (key.to_owned(), value.to_owned())),
        ))
    }

    /// The program's state, such as `working`, `blocked`, `idle`, `done` or `clear`.
    #[must_use]
    pub fn state(&self) -> Option<&str> {
        self.0.get("state").map(String::as_str)
    }

    fn parse(fields: &[u8]) -> Self {
        let fields = String::from_utf8_lossy(fields);
        let mut report = BTreeMap::new();
        for field in fields.split(':') {
            let Some((key, value)) = field.split_once('=') else {
                continue;
            };
            let value = match key {
                "msg" | "title" => base64(value)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .unwrap_or_else(|| value.to_owned()),
                _ => value.to_owned(),
            };
            report.insert(key.to_owned(), value);
        }
        Self(report)
    }
}

/// Reads a program's output a piece at a time, so a sequence may be split anywhere between two pieces.
#[derive(Debug, Default)]
pub struct Scanner {
    state: State,
    sequence: Vec<u8>,
    /// Whether the sequence outgrew [`LIMIT`], so it is skipped to its end.
    overflow: bool,
    modes: BTreeMap<u16, bool>,
    keyboard: Keyboard,
}

/// What the program did to the keyboard of its terminal, past the private modes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Keyboard {
    /// How many flags of the kitty keyboard protocol it pushed (`CSI > n u`) and didn't pop (`CSI < n u`).
    pub kitty: u16,
    /// Whether it turned on xterm's `modifyOtherKeys` (`CSI > 4 ; n m`).
    pub modify_other_keys: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    Csi,
    Osc,
    /// An `ESC` inside an OSC, which `\` makes its end.
    OscEscape,
}

impl Scanner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads `bytes`, which go on from the last piece, and gives what they hold, in order.
    pub fn scan(&mut self, bytes: &[u8]) -> Vec<Found> {
        let mut found = Vec::new();
        for &byte in bytes {
            self.step(byte, &mut found);
        }
        found
    }

    /// The private modes (`CSI ? n h` and `CSI ? n l`), each as the program last set it.
    #[must_use]
    pub fn modes(&self) -> &BTreeMap<u16, bool> {
        &self.modes
    }

    #[must_use]
    pub fn keyboard(&self) -> Keyboard {
        self.keyboard
    }

    /// The sequences that set a new terminal's private modes as the program last set them.
    #[must_use]
    pub fn replay(&self) -> Vec<u8> {
        let mut replay = Vec::new();
        for on in [true, false] {
            let modes: Vec<String> = self
                .modes
                .iter()
                .filter(|(_, set)| **set == on)
                .map(|(mode, _)| mode.to_string())
                .collect();
            if !modes.is_empty() {
                replay.extend_from_slice(
                    format!("\x1b[?{}{}", modes.join(";"), if on { 'h' } else { 'l' }).as_bytes(),
                );
            }
        }
        replay
    }

    fn step(&mut self, byte: u8, found: &mut Vec<Found>) {
        match self.state {
            State::Ground => {
                if byte == ESC {
                    self.state = State::Escape;
                }
            }
            State::Escape => self.escape(byte),
            State::Csi => match byte {
                ESC => self.state = State::Escape,
                // CAN and SUB cancel a sequence.
                0x18 | 0x1a => self.state = State::Ground,
                0x40..=0x7e => {
                    self.csi(byte);
                    self.state = State::Ground;
                }
                _ => self.push(byte),
            },
            State::Osc => match byte {
                BEL => self.osc(found),
                ESC => self.state = State::OscEscape,
                0x18 | 0x1a => self.state = State::Ground,
                _ => self.push(byte),
            },
            State::OscEscape => {
                if byte == b'\\' {
                    self.osc(found);
                } else {
                    self.escape(byte);
                }
            }
        }
    }

    fn escape(&mut self, byte: u8) {
        self.sequence.clear();
        self.overflow = false;
        self.state = match byte {
            b'[' => State::Csi,
            b']' => State::Osc,
            ESC => State::Escape,
            _ => State::Ground,
        };
    }

    fn push(&mut self, byte: u8) {
        if self.sequence.len() < LIMIT {
            self.sequence.push(byte);
        } else {
            self.overflow = true;
        }
    }

    fn csi(&mut self, last: u8) {
        if self.overflow {
            return;
        }
        let sequence = mem::take(&mut self.sequence);
        let (marker, params) = match sequence.split_first() {
            Some((&marker, params)) if matches!(marker, b'?' | b'>' | b'<' | b'=') => {
                (Some(marker), params)
            }
            _ => (None, sequence.as_slice()),
        };
        if params
            .iter()
            .any(|byte| !byte.is_ascii_digit() && *byte != b';')
        {
            return;
        }
        let numbers: Vec<u16> = params
            .split(|byte| *byte == b';')
            .map(|number| {
                std::str::from_utf8(number)
                    .ok()
                    .and_then(|number| number.parse().ok())
                    .unwrap_or(0)
            })
            .collect();
        match (marker, last) {
            (Some(b'?'), b'h' | b'l') => {
                for mode in numbers.into_iter().filter(|mode| *mode != 0) {
                    self.modes.insert(mode, last == b'h');
                }
            }
            (Some(b'>'), b'u') => self.keyboard.kitty = self.keyboard.kitty.saturating_add(1),
            (Some(b'<'), b'u') => {
                let popped = numbers.first().copied().filter(|n| *n > 0).unwrap_or(1);
                self.keyboard.kitty = self.keyboard.kitty.saturating_sub(popped);
            }
            (Some(b'>'), b'm') if numbers.first() == Some(&4) => {
                self.keyboard.modify_other_keys = numbers.get(1).is_some_and(|level| *level > 0);
            }
            _ => {}
        }
    }

    fn osc(&mut self, found: &mut Vec<Found>) {
        self.state = State::Ground;
        if self.overflow {
            return;
        }
        let sequence = mem::take(&mut self.sequence);
        let Some(fields) = sequence.strip_prefix(b"7501;") else {
            return;
        };
        if fields == b"?" {
            found.push(Found::Probe);
            return;
        }
        let report = Report::parse(fields);
        if !report.0.contains_key("id") {
            found.push(Found::Report(report));
        }
    }
}

/// The bytes that standard base64, with or without its padding, stands for.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let mut bits = 0u32;
    let mut count = 0;
    for char in text.trim_end_matches('=').bytes() {
        let value = match char {
            b'A'..=b'Z' => char - b'A',
            b'a'..=b'z' => char - b'a' + 26,
            b'0'..=b'9' => char - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push(u8::try_from((bits >> count) & 0xff).ok()?);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Found, Keyboard, Report, Scanner, base64};

    fn report(fields: &[(&str, &str)]) -> Found {
        Found::Report(Report(
            fields
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        ))
    }

    const BLOCKED: &[u8] = b"\x1b]7501;state=blocked:app=claude-code:kind=permission:\
        msg=YXBwcm92ZSBCYXNoOiB0b3VjaCBjeS1zcGlrZS1wZXJtLnR4dA==\x07";

    fn blocked() -> Found {
        report(&[
            ("state", "blocked"),
            ("app", "claude-code"),
            ("kind", "permission"),
            ("msg", "approve Bash: touch cy-spike-perm.txt"),
        ])
    }

    #[test]
    fn finds_the_probe_and_a_report_split_at_every_byte() {
        let output = [
            b"text \x1b]7501;?\x07 more ".as_slice(),
            BLOCKED,
            b"\x1b]7501;?\x1b\\",
        ]
        .concat();

        for split in 0..=output.len() {
            let mut scanner = Scanner::new();
            let mut found = scanner.scan(&output[..split]);
            found.extend(scanner.scan(&output[split..]));

            assert_eq!(found, [Found::Probe, blocked(), Found::Probe], "{split}");
        }
    }

    #[test]
    fn finds_everything_when_the_output_comes_a_byte_at_a_time() {
        let mut scanner = Scanner::new();

        let found: Vec<Found> = BLOCKED
            .iter()
            .flat_map(|byte| scanner.scan(&[*byte]))
            .collect();

        assert_eq!(found, [blocked()]);
    }

    #[test]
    fn a_report_ends_with_bel_or_st() {
        let mut scanner = Scanner::new();

        let found = scanner.scan(
            b"\x1b]7501;state=working:app=claude-code\x07\x1b]7501;state=idle:app=claude-code\x1b\\",
        );

        assert_eq!(
            found,
            [
                report(&[("state", "working"), ("app", "claude-code")]),
                report(&[("state", "idle"), ("app", "claude-code")]),
            ]
        );
    }

    #[test]
    fn a_report_with_an_id_is_ignored_and_other_oscs_are_not_reports() {
        let mut scanner = Scanner::new();

        let found = scanner.scan(
            b"\x1b]7501;state=working:id=task-1\x07\x1b]0;title\x07\x1b]75011;state=x\x07\x1b]7501;state=clear\x07",
        );

        assert_eq!(found, [report(&[("state", "clear")])]);
    }

    #[test]
    fn a_msg_decodes_without_its_padding_and_one_that_is_no_base64_stays_as_it_is() {
        let mut scanner = Scanner::new();

        let found = scanner.scan(b"\x1b]7501;state=blocked:msg=aGk:title=not*base64\x07");

        assert_eq!(
            found,
            [report(&[
                ("state", "blocked"),
                ("msg", "hi"),
                ("title", "not*base64")
            ])]
        );
    }

    #[test]
    fn an_escape_inside_an_osc_that_is_no_st_starts_a_new_sequence() {
        let mut scanner = Scanner::new();

        let found = scanner.scan(b"\x1b]7501;state=working\x1b[?2004h\x1b]7501;?\x07");

        assert_eq!(found, [Found::Probe]);
        assert_eq!(scanner.modes(), &BTreeMap::from([(2004, true)]));
    }

    #[test]
    fn tracks_the_private_modes_as_last_set_also_split_and_several_at_once() {
        let mut scanner = Scanner::new();
        let output = b"\x1b[?2004h\x1b[?25l\x1b[?1004;2031h\x1b[?1004l\x1b[2J\x1b[>1u";

        for chunk in output.chunks(3) {
            scanner.scan(chunk);
        }

        assert_eq!(
            scanner.modes(),
            &BTreeMap::from([(25, false), (1004, false), (2004, true), (2031, true)])
        );
        assert_eq!(scanner.replay(), b"\x1b[?2004;2031h\x1b[?25;1004l");
    }

    #[test]
    fn a_program_that_set_no_mode_replays_nothing() {
        let mut scanner = Scanner::new();

        scanner.scan(b"plain \x1b[1;31mred\x1b[0m \x1b[?h");

        assert_eq!(scanner.replay(), b"");
    }

    #[test]
    fn tracks_the_kitty_keyboard_flags_and_modify_other_keys() {
        let mut scanner = Scanner::new();
        let mut seen = Vec::new();

        for output in [
            b"\x1b[>1u".as_slice(),
            b"\x1b[>4;2m",
            b"\x1b[>3u",
            b"\x1b[<u",
            b"\x1b[>4m",
            b"\x1b[<5u",
        ] {
            scanner.scan(output);
            seen.push(scanner.keyboard());
        }

        let keyboard = |kitty, modify_other_keys| Keyboard {
            kitty,
            modify_other_keys,
        };
        assert_eq!(
            seen,
            [
                keyboard(1, false),
                keyboard(1, true),
                keyboard(2, true),
                keyboard(1, true),
                keyboard(1, false),
                keyboard(0, false),
            ]
        );
    }

    #[test]
    fn an_over_long_sequence_is_skipped_to_its_end() {
        let mut scanner = Scanner::new();
        let long = [
            b"\x1b]7501;state=blocked:msg=".as_slice(),
            &vec![b'A'; 70_000],
            b"\x07\x1b]7501;?\x07",
        ]
        .concat();

        let found = scanner.scan(&long);

        assert_eq!(found, [Found::Probe]);
    }

    #[test]
    fn a_report_goes_into_json_as_an_object_of_its_fields() {
        let Found::Report(report) = blocked() else {
            unreachable!()
        };

        let json = serde_json::to_value(&report).unwrap();

        assert_eq!(
            json,
            serde_json::json!({
                "state": "blocked",
                "app": "claude-code",
                "kind": "permission",
                "msg": "approve Bash: touch cy-spike-perm.txt",
            })
        );
        assert_eq!(serde_json::from_value::<Report>(json).unwrap(), report);
        assert_eq!(report.state(), Some("blocked"));
    }

    #[test]
    fn base64_decodes_with_or_without_padding() {
        assert_eq!(base64("aGVsbG8=").as_deref(), Some(b"hello".as_slice()));
        assert_eq!(base64("aGVsbG8").as_deref(), Some(b"hello".as_slice()));
        assert_eq!(base64("a?").as_deref(), None);
    }
}
