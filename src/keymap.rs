//! Configurable key bindings.
//!
//! A keymap maps a [`KeyScope`] + normalized [`KeyChord`] to a command name.
//! Panel-specific scopes are checked before the column/global fallback, and
//! command execution still goes through the unified dispatcher.

use std::collections::{BTreeMap, HashMap};

use canvat::{Key, KeyEvent};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyScope {
    Global,
    Column,
    Directory,
    Editor,
    Repl,
    Tasks,
    Search,
    FileSet,
    Help,
    Output,
    Compare,
    Terminal,
    Places,
}

impl KeyScope {
    pub fn label(self) -> &'static str {
        match self {
            KeyScope::Global => "Global",
            KeyScope::Column => "Column",
            KeyScope::Directory => "Directory",
            KeyScope::Editor => "Editor",
            KeyScope::Repl => "REPL",
            KeyScope::Tasks => "Tasks",
            KeyScope::Search => "Search",
            KeyScope::FileSet => "File Set",
            KeyScope::Help => "Help",
            KeyScope::Output => "Output",
            KeyScope::Compare => "Compare",
            KeyScope::Terminal => "Terminal",
            KeyScope::Places => "Places",
        }
    }

    pub fn parse(input: &str) -> Result<Self, String> {
        match input.trim().to_ascii_lowercase().as_str() {
            "global" => Ok(KeyScope::Global),
            "column" => Ok(KeyScope::Column),
            "directory" | "dir" => Ok(KeyScope::Directory),
            "editor" | "edit" => Ok(KeyScope::Editor),
            "repl" => Ok(KeyScope::Repl),
            "tasks" | "task" => Ok(KeyScope::Tasks),
            "search" => Ok(KeyScope::Search),
            "fileset" | "file-set" | "file set" | "files" => Ok(KeyScope::FileSet),
            "help" => Ok(KeyScope::Help),
            "output" | "out" => Ok(KeyScope::Output),
            "compare" | "cmp" => Ok(KeyScope::Compare),
            "terminal" | "term" => Ok(KeyScope::Terminal),
            "places" | "place" => Ok(KeyScope::Places),
            other => Err(format!("unknown key scope: {other}")),
        }
    }

    pub fn for_panel_kind(kind: &str) -> Option<Self> {
        match kind {
            "directory" => Some(KeyScope::Directory),
            "editor" => Some(KeyScope::Editor),
            "repl" => Some(KeyScope::Repl),
            "tasks" => Some(KeyScope::Tasks),
            "search" => Some(KeyScope::Search),
            "fileset" => Some(KeyScope::FileSet),
            "help" => Some(KeyScope::Help),
            "output" => Some(KeyScope::Output),
            "compare" => Some(KeyScope::Compare),
            "terminal" => Some(KeyScope::Terminal),
            "places" => Some(KeyScope::Places),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub key: Key,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl KeyChord {
    pub fn from_event(event: KeyEvent) -> Self {
        let key = normalize_key(event.key);
        Self {
            key,
            ctrl: event.ctrl,
            alt: event.alt,
            shift: event.shift,
        }
    }

    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("empty key binding".into());
        }
        let parts: Vec<&str> = if trimmed.contains('+') {
            trimmed.split('+').map(str::trim).collect()
        } else if trimmed.contains('-') {
            trimmed.split('-').map(str::trim).collect()
        } else {
            vec![trimmed]
        };
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut key = None;
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty() {
                return Err(format!("invalid key binding: {input}"));
            }
            let lower = part.to_ascii_lowercase();
            let is_last = index + 1 == parts.len();
            match lower.as_str() {
                "ctrl" | "control" | "c" if !is_last => ctrl = true,
                "shift" | "s" if !is_last => shift = true,
                "alt" | "meta" | "a" | "m" if !is_last => alt = true,
                _ if is_last => key = Some(parse_key(part)?),
                _ => return Err(format!("invalid key binding modifier: {part}")),
            }
        }
        let Some(key) = key else {
            return Err(format!("missing key in binding: {input}"));
        };
        Ok(Self {
            key,
            ctrl,
            alt,
            shift,
        })
    }

    pub fn label(self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        parts.push(key_label(self.key));
        parts.join("+")
    }
}

fn normalize_key(key: Key) -> Key {
    match key {
        Key::Char(ch) if ch.is_ascii_alphabetic() => Key::Char(ch.to_ascii_lowercase()),
        other => other,
    }
}

fn parse_key(token: &str) -> Result<Key, String> {
    let lower = token.trim().to_ascii_lowercase();
    let key = match lower.as_str() {
        "enter" | "return" => Key::Enter,
        "esc" | "escape" => Key::Esc,
        "tab" => Key::Tab,
        "backtab" | "back-tab" => Key::BackTab,
        "backspace" | "bs" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "insert" | "ins" => Key::Insert,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "space" => Key::Char(' '),
        _ if lower.len() > 1 && lower.starts_with('f') => {
            let number = lower[1..]
                .parse::<u8>()
                .map_err(|_| format!("unknown key: {token}"))?;
            if (1..=24).contains(&number) {
                Key::F(number)
            } else {
                return Err(format!("function key out of range: {token}"));
            }
        }
        _ if token.chars().count() == 1 => {
            let ch = token.chars().next().unwrap();
            Key::Char(if ch.is_ascii_alphabetic() {
                ch.to_ascii_lowercase()
            } else {
                ch
            })
        }
        _ => return Err(format!("unknown key: {token}")),
    };
    Ok(key)
}

fn key_label(key: Key) -> String {
    match key {
        Key::Char(' ') => "Space".into(),
        Key::Char(ch) if ch.is_ascii_alphabetic() => ch.to_ascii_uppercase().to_string(),
        Key::Char(ch) => ch.to_string(),
        Key::Enter => "Enter".into(),
        Key::Esc => "Esc".into(),
        Key::Tab => "Tab".into(),
        Key::BackTab => "BackTab".into(),
        Key::Backspace => "Backspace".into(),
        Key::Delete => "Delete".into(),
        Key::Insert => "Insert".into(),
        Key::Up => "Up".into(),
        Key::Down => "Down".into(),
        Key::Left => "Left".into(),
        Key::Right => "Right".into(),
        Key::Home => "Home".into(),
        Key::End => "End".into(),
        Key::PageUp => "PageUp".into(),
        Key::PageDown => "PageDown".into(),
        Key::F(number) => format!("F{number}"),
        Key::Unknown => "?".into(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Keymap {
    bindings: HashMap<(KeyScope, KeyChord), String>,
}

impl Keymap {
    pub fn new() -> Self {
        let mut map = Self::default();
        map.install_defaults();
        map
    }

    fn install_defaults(&mut self) {
        let defaults: &[(KeyScope, &str, &str)] = &[
            (KeyScope::Global, "Ctrl+S", "save"),
            (KeyScope::Global, "Ctrl+W", "close"),
            (KeyScope::Global, "Ctrl+M", "maximize"),
            (KeyScope::Global, "F1", "help"),
            (KeyScope::Global, "Ctrl+Shift+P", "more"),
            (KeyScope::Global, "Ctrl+P", "locate"),
            (KeyScope::Global, "F3", "preview"),
            (KeyScope::Directory, "F5", "ls"),
            (KeyScope::Directory, "Ctrl+F", "find"),
            (KeyScope::Directory, "Ctrl+Shift+F", "grep"),
            (KeyScope::Directory, "Shift+F2", "wdir"),
            (KeyScope::Directory, "Ctrl+G", "collect"),
            (KeyScope::Search, "Ctrl+F", "find"),
            (KeyScope::Search, "Ctrl+G", "collect"),
            (KeyScope::FileSet, "Ctrl+G", "collect"),
        ];
        for (scope, chord, command) in defaults {
            if let Ok(chord) = KeyChord::parse(chord) {
                self.bind(*scope, chord, (*command).to_string());
            }
        }
    }

    pub fn bind(&mut self, scope: KeyScope, chord: KeyChord, command: String) -> Option<String> {
        self.bindings.insert((scope, chord), command)
    }

    pub fn unbind(&mut self, scope: KeyScope, chord: KeyChord) -> Option<String> {
        self.bindings.remove(&(scope, chord))
    }

    pub fn resolve(&self, scopes: &[KeyScope], chord: KeyChord) -> Option<&str> {
        for scope in scopes {
            if let Some(command) = self.bindings.get(&(*scope, chord)) {
                return Some(command.as_str());
            }
        }
        None
    }

    pub fn bindings_for(&self, scope: KeyScope) -> Vec<(String, String)> {
        let mut bindings: Vec<(String, String)> = self
            .bindings
            .iter()
            .filter(|((candidate_scope, _), _)| *candidate_scope == scope)
            .map(|((_, chord), command)| (chord.label(), command.clone()))
            .collect();
        bindings.sort();
        bindings
    }

    /// Shortcut labels currently bound to `command`, global bindings first.
    pub fn shortcuts_for_command(&self, command: &str) -> Vec<String> {
        let mut shortcuts: Vec<(u8, String)> = self
            .bindings
            .iter()
            .filter(|((_, _), bound)| bound.eq_ignore_ascii_case(command))
            .map(|((scope, chord), _)| {
                let rank = u8::from(*scope != KeyScope::Global);
                let label = if *scope == KeyScope::Global {
                    chord.label()
                } else {
                    format!("{} ({})", chord.label(), scope.label())
                };
                (rank, label)
            })
            .collect();
        shortcuts.sort();
        shortcuts.dedup();
        shortcuts.into_iter().map(|(_, label)| label).collect()
    }

    /// All bound shortcuts grouped by command name (used by Help hints).
    pub fn shortcut_map(&self) -> BTreeMap<String, Vec<String>> {
        let commands: std::collections::BTreeSet<String> = self
            .bindings
            .values()
            .map(|command| command.to_ascii_lowercase())
            .collect();
        commands
            .into_iter()
            .map(|command| {
                let shortcuts = self.shortcuts_for_command(&command);
                (command, shortcuts)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: Key, ctrl: bool, alt: bool, shift: bool) -> KeyEvent {
        KeyEvent {
            key,
            ctrl,
            alt,
            shift,
        }
    }

    #[test]
    fn parses_and_normalizes_key_chords() {
        let chord = KeyChord::parse("ctrl+shift+p").unwrap();
        assert_eq!(chord.label(), "Ctrl+Shift+P");
        assert_eq!(chord, KeyChord::parse("C-S-P").unwrap());
        assert_eq!(
            chord,
            KeyChord::from_event(key(Key::Char('P'), true, false, true))
        );
        assert_eq!(KeyChord::parse("Alt-Left").unwrap().label(), "Alt+Left");
        assert_eq!(KeyChord::parse("F5").unwrap().key, Key::F(5));
        assert_eq!(KeyChord::parse("Space").unwrap().key, Key::Char(' '));
        assert!(KeyChord::parse("Ctrl+NoSuchKey").is_err());
        assert!(KeyChord::parse("F25").is_err());
    }

    #[test]
    fn resolves_scoped_bindings_before_global_fallback() {
        let mut map = Keymap::new();
        assert_eq!(
            map.resolve(
                &[KeyScope::Directory, KeyScope::Global],
                KeyChord::parse("F5").unwrap()
            ),
            Some("ls")
        );
        assert_eq!(
            map.resolve(
                &[KeyScope::Search, KeyScope::Global],
                KeyChord::parse("F5").unwrap()
            ),
            None
        );
        assert_eq!(
            map.resolve(
                &[KeyScope::Directory, KeyScope::Global],
                KeyChord::parse("Ctrl+S").unwrap()
            ),
            Some("save")
        );
        map.bind(
            KeyScope::Directory,
            KeyChord::parse("F5").unwrap(),
            "hash".into(),
        );
        assert_eq!(
            map.resolve(
                &[KeyScope::Directory, KeyScope::Global],
                KeyChord::parse("F5").unwrap()
            ),
            Some("hash")
        );
        assert!(
            map.unbind(KeyScope::Directory, KeyChord::parse("F5").unwrap())
                .is_some()
        );
        assert!(
            map.bindings_for(KeyScope::Directory)
                .iter()
                .any(|(chord, command)| chord == "Ctrl+F" && command == "find")
        );
        assert_eq!(
            map.resolve(
                &[KeyScope::Global],
                KeyChord::parse("Ctrl+Shift+P").unwrap()
            ),
            Some("more")
        );
        assert_eq!(
            map.shortcuts_for_command("collect"),
            vec!["Ctrl+G (Directory)", "Ctrl+G (File Set)", "Ctrl+G (Search)"]
        );
        let all = map.shortcut_map();
        assert_eq!(all.get("locate"), Some(&vec!["Ctrl+P".to_string()]));
        assert_eq!(all.get("more"), Some(&vec!["Ctrl+Shift+P".to_string()]));
    }
}
