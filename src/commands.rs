//! Command-bar parsing and invocation context.
//!
//! First phase command bars contain whitespace-separated Scheme procedure
//! names only. Names are kept verbatim in the editable buffer; analysis marks
//! tokens that are defined/callable or unknown so the renderer can style them
//! without rewriting the user's text.

use std::collections::BTreeSet;

/// Which level of the workspace a command bar belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandLevel {
    Global,
    Column,
    Panel,
}

/// Explicit execution context passed to every command invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvocationContext {
    Global,
    Column {
        column: u64,
    },
    Panel {
        column: u64,
        panel: u64,
        kind: String,
        path: Option<String>,
    },
    Repl {
        column: u64,
        panel: u64,
    },
}

impl InvocationContext {
    pub fn level(&self) -> CommandLevel {
        match self {
            InvocationContext::Global => CommandLevel::Global,
            InvocationContext::Column { .. } => CommandLevel::Column,
            InvocationContext::Panel { .. } | InvocationContext::Repl { .. } => CommandLevel::Panel,
        }
    }

    pub fn column(&self) -> Option<u64> {
        match self {
            InvocationContext::Global => None,
            InvocationContext::Column { column }
            | InvocationContext::Panel { column, .. }
            | InvocationContext::Repl { column, .. } => Some(*column),
        }
    }

    pub fn panel(&self) -> Option<u64> {
        match self {
            InvocationContext::Panel { panel, .. } | InvocationContext::Repl { panel, .. } => {
                Some(*panel)
            }
            _ => None,
        }
    }

    pub fn kind(&self) -> Option<&str> {
        match self {
            InvocationContext::Panel { kind, .. } => Some(kind),
            InvocationContext::Repl { .. } => Some("repl"),
            _ => None,
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            InvocationContext::Panel { path, .. } => path.as_deref(),
            _ => None,
        }
    }

    /// Stable textual representation exposed to Scheme through `(context)`.
    pub fn describe(&self) -> String {
        match self {
            InvocationContext::Global => "global".to_string(),
            InvocationContext::Column { column } => format!("column:{column}"),
            InvocationContext::Panel {
                column,
                panel,
                kind,
                path,
            } => {
                let path = path.clone().unwrap_or_default();
                format!("panel:{column}:{panel}:{kind}:{path}")
            }
            InvocationContext::Repl { column, panel } => {
                format!("panel:{column}:{panel}:repl:")
            }
        }
    }
}

/// One whitespace-delimited command name with character offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandToken {
    pub name: String,
    /// Character offset of the first character.
    pub start: usize,
    /// Character offset one past the last character.
    pub end: usize,
    /// Whether the token is a syntactically valid procedure name.
    pub valid: bool,
    /// Whether the name currently resolves to a defined procedure.
    pub defined: bool,
}

impl CommandToken {
    pub fn executable(&self) -> bool {
        self.valid && self.defined
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandBarAnalysis {
    pub tokens: Vec<CommandToken>,
}

impl CommandBarAnalysis {
    pub fn token_at_char(&self, char_index: usize) -> Option<&CommandToken> {
        self.tokens
            .iter()
            .find(|t| char_index >= t.start && char_index < t.end)
    }

    pub fn token_by_name<'a>(&'a self, name: &str) -> Option<&'a CommandToken> {
        self.tokens.iter().find(|t| t.name == name)
    }
}

/// Scheme identifiers may contain letters, digits and common symbol chars.
pub fn is_command_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if first.is_ascii_digit() {
        return false;
    }
    name.chars().all(|c| {
        c.is_alphanumeric()
            || matches!(
                c,
                '!' | '$'
                    | '%'
                    | '&'
                    | '*'
                    | '+'
                    | '-'
                    | '.'
                    | '/'
                    | ':'
                    | '<'
                    | '='
                    | '>'
                    | '?'
                    | '@'
                    | '^'
                    | '_'
                    | '~'
            )
    })
}

/// Parse whitespace-separated names from command-bar text.
pub fn parse_command_tokens(text: &str, defined: &BTreeSet<String>) -> Vec<CommandToken> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    let mut buf = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                let valid = is_command_name(&buf);
                tokens.push(CommandToken {
                    defined: valid && defined.contains(&buf),
                    name: std::mem::take(&mut buf),
                    start: s,
                    end: count,
                    valid,
                });
            }
        } else {
            if start.is_none() {
                start = Some(count);
            }
            buf.push(ch);
        }
        count += 1;
    }
    if let Some(s) = start {
        let valid = is_command_name(&buf);
        tokens.push(CommandToken {
            defined: valid && defined.contains(&buf),
            name: buf,
            start: s,
            end: count,
            valid,
        });
    }
    tokens
}

pub fn analyze_command_bar(text: &str, defined: &BTreeSet<String>) -> CommandBarAnalysis {
    CommandBarAnalysis {
        tokens: parse_command_tokens(text, defined),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_whitespace_separated_names_with_offsets() {
        let defined = names(&["copy", "refresh"]);
        let bar = "  copy   refresh\tunknown  ";
        let tokens = parse_command_tokens(bar, &defined);
        assert_eq!(tokens.len(), 3);
        assert_eq!(tokens[0].name, "copy");
        assert_eq!((tokens[0].start, tokens[0].end), (2, 6));
        assert!(tokens[0].executable());
        assert_eq!(tokens[1].name, "refresh");
        assert_eq!((tokens[1].start, tokens[1].end), (9, 16));
        assert!(tokens[1].executable());
        assert_eq!(tokens[2].name, "unknown");
        assert!(tokens[2].valid);
        assert!(!tokens[2].defined);
        assert!(!tokens[2].executable());
        let slice: String = bar
            .chars()
            .skip(tokens[1].start)
            .take(tokens[1].end - tokens[1].start)
            .collect();
        assert_eq!(slice, "refresh");
    }

    #[test]
    fn marks_invalid_expression_tokens_as_not_executable() {
        let defined = names(&["copy", "(copy)"]);
        let tokens = parse_command_tokens("copy (copy)", &defined);
        assert!(tokens[0].executable());
        assert!(!tokens[1].valid);
        assert!(!tokens[1].executable());
        // Text is preserved verbatim.
        assert!(tokens.iter().any(|t| t.name == "(copy)"));
    }

    #[test]
    fn token_hit_testing_uses_character_ranges() {
        let defined = names(&["copy"]);
        let analysis = analyze_command_bar("复制 copy", &defined);
        assert_eq!(analysis.tokens.len(), 2);
        assert_eq!(analysis.token_at_char(0).unwrap().name, "复制");
        assert_eq!(analysis.token_at_char(3).unwrap().name, "copy");
        assert!(analysis.token_at_char(2).is_none());
    }

    #[test]
    fn context_description_is_explicit_per_level() {
        assert_eq!(InvocationContext::Global.describe(), "global");
        let column = InvocationContext::Column { column: 7 };
        assert_eq!(column.describe(), "column:7");
        assert_eq!(column.level(), CommandLevel::Column);
        let panel = InvocationContext::Panel {
            column: 1,
            panel: 9,
            kind: "directory".into(),
            path: Some("C:/work".into()),
        };
        assert_eq!(panel.describe(), "panel:1:9:directory:C:/work");
        assert_eq!(panel.level(), CommandLevel::Panel);
        assert_eq!(panel.column(), Some(1));
        assert_eq!(panel.panel(), Some(9));
    }
}
