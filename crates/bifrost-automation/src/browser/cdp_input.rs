use serde_json::json;

use crate::browser::cdp::CdpSession;
use crate::config::Result;

const CDP_MODIFIER_SHIFT: u32 = 8;

/// Normalized per-character CDP `Input.dispatchKeyEvent` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CharKeyEvent {
    pub key: String,
    pub code: String,
    pub virtual_key_code: u32,
    pub modifiers: u32,
    pub text: Option<String>,
}

/// Converts a single character into its US-layout CDP descriptor (Unicode text does not synthesize an IME).
pub(crate) fn char_to_key_event(ch: char) -> CharKeyEvent {
    match ch {
        '\n' | '\r' => CharKeyEvent {
            key: "Enter".to_string(),
            code: "Enter".to_string(),
            virtual_key_code: 13,
            modifiers: 0,
            text: Some("\r".to_string()),
        },
        '\t' => CharKeyEvent {
            key: "Tab".to_string(),
            code: "Tab".to_string(),
            virtual_key_code: 9,
            modifiers: 0,
            text: None,
        },
        '\x08' => CharKeyEvent {
            key: "Backspace".to_string(),
            code: "Backspace".to_string(),
            virtual_key_code: 8,
            modifiers: 0,
            text: None,
        },
        '\x1b' => CharKeyEvent {
            key: "Escape".to_string(),
            code: "Escape".to_string(),
            virtual_key_code: 27,
            modifiers: 0,
            text: None,
        },
        ' ' => CharKeyEvent {
            key: " ".to_string(),
            code: "Space".to_string(),
            virtual_key_code: 32,
            modifiers: 0,
            text: Some(" ".to_string()),
        },
        'a'..='z' => {
            let upper = ch.to_ascii_uppercase();
            CharKeyEvent {
                key: ch.to_string(),
                code: format!("Key{upper}"),
                virtual_key_code: upper as u32,
                modifiers: 0,
                text: Some(ch.to_string()),
            }
        }
        'A'..='Z' => CharKeyEvent {
            key: ch.to_string(),
            code: format!("Key{ch}"),
            virtual_key_code: ch as u32,
            modifiers: CDP_MODIFIER_SHIFT,
            text: Some(ch.to_string()),
        },
        '0'..='9' => CharKeyEvent {
            key: ch.to_string(),
            code: format!("Digit{ch}"),
            virtual_key_code: ch as u32,
            modifiers: 0,
            text: Some(ch.to_string()),
        },
        _ => {
            let mapped = match ch {
                '-' => Some(("Minus", 189, 0)),
                '=' => Some(("Equal", 187, 0)),
                '[' => Some(("BracketLeft", 219, 0)),
                ']' => Some(("BracketRight", 221, 0)),
                '\\' => Some(("Backslash", 220, 0)),
                ';' => Some(("Semicolon", 186, 0)),
                '\'' => Some(("Quote", 222, 0)),
                '`' => Some(("Backquote", 192, 0)),
                ',' => Some(("Comma", 188, 0)),
                '.' => Some(("Period", 190, 0)),
                '/' => Some(("Slash", 191, 0)),
                '!' => Some(("Digit1", 49, CDP_MODIFIER_SHIFT)),
                '@' => Some(("Digit2", 50, CDP_MODIFIER_SHIFT)),
                '#' => Some(("Digit3", 51, CDP_MODIFIER_SHIFT)),
                '$' => Some(("Digit4", 52, CDP_MODIFIER_SHIFT)),
                '%' => Some(("Digit5", 53, CDP_MODIFIER_SHIFT)),
                '^' => Some(("Digit6", 54, CDP_MODIFIER_SHIFT)),
                '&' => Some(("Digit7", 55, CDP_MODIFIER_SHIFT)),
                '*' => Some(("Digit8", 56, CDP_MODIFIER_SHIFT)),
                '(' => Some(("Digit9", 57, CDP_MODIFIER_SHIFT)),
                ')' => Some(("Digit0", 48, CDP_MODIFIER_SHIFT)),
                '_' => Some(("Minus", 189, CDP_MODIFIER_SHIFT)),
                '+' => Some(("Equal", 187, CDP_MODIFIER_SHIFT)),
                '{' => Some(("BracketLeft", 219, CDP_MODIFIER_SHIFT)),
                '}' => Some(("BracketRight", 221, CDP_MODIFIER_SHIFT)),
                '|' => Some(("Backslash", 220, CDP_MODIFIER_SHIFT)),
                ':' => Some(("Semicolon", 186, CDP_MODIFIER_SHIFT)),
                '"' => Some(("Quote", 222, CDP_MODIFIER_SHIFT)),
                '<' => Some(("Comma", 188, CDP_MODIFIER_SHIFT)),
                '>' => Some(("Period", 190, CDP_MODIFIER_SHIFT)),
                '?' => Some(("Slash", 191, CDP_MODIFIER_SHIFT)),
                '~' => Some(("Backquote", 192, CDP_MODIFIER_SHIFT)),
                _ => None,
            };
            if let Some((code, vk, modifiers)) = mapped {
                CharKeyEvent {
                    key: ch.to_string(),
                    code: code.to_string(),
                    virtual_key_code: vk,
                    modifiers,
                    text: Some(ch.to_string()),
                }
            } else {
                let s = ch.to_string();
                CharKeyEvent {
                    key: s.clone(),
                    code: String::new(),
                    virtual_key_code: 0,
                    modifiers: 0,
                    text: Some(s),
                }
            }
        }
    }
}

/// Each event consumes one source character except CRLF, which consumes two.
fn key_events(text: &str) -> impl Iterator<Item = (CharKeyEvent, usize)> + '_ {
    let mut chars = text.chars().peekable();
    std::iter::from_fn(move || {
        let ch = chars.next()?;
        let crlf = ch == '\r' && chars.next_if_eq(&'\n').is_some();
        Some((char_to_key_event(ch), 1 + usize::from(crlf)))
    })
}

#[derive(Default)]
pub(crate) struct InputProgress {
    pub dispatched: usize,
    pub completed_chars: usize,
}

impl CdpSession {
    async fn dispatch_shift(&mut self, pressed: bool) -> Result<()> {
        self.send_command(
            "Input.dispatchKeyEvent",
            json!({
                "type": if pressed {"rawKeyDown" } else { "keyUp"},
                "modifiers": if pressed { CDP_MODIFIER_SHIFT } else { 0 },
                "key":"Shift", "code":"ShiftLeft", "windowsVirtualKeyCode":16,"location":1
            }),
        )
        .await?;
        Ok(())
    }

    /// Number of character key-downs, excluding modifier events.
    pub async fn type_text_key_events(&mut self, text: &str) -> Result<usize> {
        Ok(self.dispatch_text(text).await?.dispatched)
    }

    pub(crate) async fn dispatch_text(&mut self, text: &str) -> Result<InputProgress> {
        let mut progress = InputProgress::default();
        for (ev, consumed) in key_events(text) {
            if self.pending_dialog().is_some() {
                break;
            }
            let shifted = ev.modifiers & CDP_MODIFIER_SHIFT != 0;
            if shifted {
                self.dispatch_shift(true).await?;
                if self.pending_dialog().is_some() {
                    break;
                }
            }
            let mut down_params = json!({
                "type": "keyDown",
                "modifiers": ev.modifiers,
                "key": ev.key,
                "code": ev.code,
                "windowsVirtualKeyCode": ev.virtual_key_code,
            });
            if let Some(ref txt) = ev.text {
                down_params["text"] = json!(txt);
                down_params["unmodifiedText"] = json!(txt);
            }
            self.send_command("Input.dispatchKeyEvent", down_params)
                .await?;
            progress.dispatched += 1;
            if self.pending_dialog().is_some() {
                break;
            }
            self.send_command(
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyUp",
                    "modifiers": ev.modifiers,
                    "key": ev.key,
                    "code": ev.code,
                    "windowsVirtualKeyCode": ev.virtual_key_code,
                }),
            )
            .await?;
            if self.pending_dialog().is_some() {
                break;
            }
            progress.completed_chars += consumed;
            if shifted {
                self.dispatch_shift(false).await?;
            }
        }
        Ok(progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_control_ascii_shifted_and_unicode_characters() {
        let tokens: Vec<_> = key_events("aB9!\t-\r\n\n你")
            .map(|(event, _)| event)
            .collect();
        assert_eq!(tokens.len(), 9);

        assert_eq!(tokens[0].key, "a");
        assert_eq!(tokens[0].code, "KeyA");
        assert_eq!(tokens[0].virtual_key_code, 65);
        assert_eq!(tokens[0].modifiers, 0);
        assert_eq!(tokens[0].text.as_deref(), Some("a"));

        assert_eq!(tokens[1].key, "B");
        assert_eq!(tokens[1].code, "KeyB");
        assert_eq!(tokens[1].virtual_key_code, 66);
        assert_eq!(tokens[1].modifiers, 8);
        assert_eq!(tokens[1].text.as_deref(), Some("B"));

        assert_eq!(tokens[2].code, "Digit9");
        assert_eq!(tokens[2].virtual_key_code, 57);
        assert_eq!(tokens[2].modifiers, 0);

        assert_eq!(tokens[3].key, "!");
        assert_eq!(tokens[3].code, "Digit1");
        assert_eq!(tokens[3].virtual_key_code, 49);
        assert_eq!(tokens[3].modifiers, 8);
        assert_eq!(tokens[3].text.as_deref(), Some("!"));

        assert_eq!(tokens[4].key, "Tab");
        assert_eq!(tokens[4].code, "Tab");
        assert_eq!(tokens[4].virtual_key_code, 9);
        assert_eq!(tokens[4].text, None);

        assert_eq!(tokens[5].key, "-");
        assert_eq!(tokens[5].code, "Minus");
        assert_eq!(tokens[5].virtual_key_code, 189);
        assert_eq!(tokens[5].modifiers, 0);

        // \r\n collapses to a single Enter event
        assert_eq!(tokens[6].key, "Enter");
        assert_eq!(tokens[6].code, "Enter");
        assert_eq!(tokens[6].virtual_key_code, 13);
        assert_eq!(tokens[6].text.as_deref(), Some("\r"));

        assert_eq!(tokens[7].key, "Enter");

        assert_eq!(tokens[8].key, "你");
        assert_eq!(tokens[8].code, "");
        assert_eq!(tokens[8].virtual_key_code, 0);
        assert_eq!(tokens[8].text.as_deref(), Some("你"));

        // Verify remaining punctuation and special control characters
        for ch in [
            ' ', '=', '[', ']', '\\', ';', '\'', '`', ',', '.', '/', '@', '#', '$', '%', '^', '&',
            '*', '(', ')', '_', '+', '{', '}', '|', ':', '"', '<', '>', '?', '~', '\x08', '\x1b',
        ] {
            let ev = char_to_key_event(ch);
            assert!(!ev.code.is_empty(), "expected non-empty code for {ch:?}");
            assert!(ev.virtual_key_code > 0, "expected vk > 0 for {ch:?}");
        }
    }
}
