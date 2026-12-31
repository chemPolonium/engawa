//! Session operation journal and serializable undo records.
//!
//! The journal lives outside the UI panels so operation history and safe undo
//! metadata can be persisted independently from the workspace layout.

use std::path::PathBuf;

use crate::workspace::{hex_decode, hex_encode};

pub const MAX_OPERATIONS: usize = 500;
const JOURNAL_HEADER: &str = "engawa-journal-v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoAction {
    /// Forward mapping `old -> new` from a completed rename operation.
    Rename { pairs: Vec<(PathBuf, PathBuf)> },
    /// Delete only the copied destination if it still matches this fingerprint.
    Copy {
        source: PathBuf,
        destination: PathBuf,
        destination_fingerprint: String,
    },
    /// Move the destination back only if unchanged and the source path is free.
    Move {
        source: PathBuf,
        destination: PathBuf,
        destination_fingerprint: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationRecord {
    pub description: String,
    pub undo: Option<UndoAction>,
    pub undone: bool,
}

pub fn serialize_operations(records: &[OperationRecord]) -> String {
    let mut out = String::from(JOURNAL_HEADER);
    out.push('\n');
    for record in records {
        let description = hex_encode(&record.description);
        let undone = if record.undone { "1" } else { "0" };
        let action = match &record.undo {
            None => "none".to_string(),
            Some(UndoAction::Rename { pairs }) => {
                let mut fields = vec!["rename".to_string()];
                for (old, new) in pairs {
                    fields.push(hex_encode(&old.display().to_string()));
                    fields.push(hex_encode(&new.display().to_string()));
                }
                fields.join("\t")
            }
            Some(UndoAction::Copy {
                source,
                destination,
                destination_fingerprint,
            }) => [
                "copy".to_string(),
                hex_encode(&source.display().to_string()),
                hex_encode(&destination.display().to_string()),
                hex_encode(destination_fingerprint),
            ]
            .join("\t"),
            Some(UndoAction::Move {
                source,
                destination,
                destination_fingerprint,
            }) => [
                "move".to_string(),
                hex_encode(&source.display().to_string()),
                hex_encode(&destination.display().to_string()),
                hex_encode(destination_fingerprint),
            ]
            .join("\t"),
        };
        out.push_str(&format!("{description}\t{undone}\t{action}\n"));
    }
    out
}

pub fn parse_operations(data: &str) -> Vec<OperationRecord> {
    let mut records = Vec::new();
    let mut lines = data.lines();
    if lines.next() != Some(JOURNAL_HEADER) {
        return records;
    }
    for line in lines {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 3 {
            continue;
        }
        let Some(description) = hex_decode(fields[0]) else {
            continue;
        };
        let undone = match fields[1] {
            "0" => false,
            "1" => true,
            _ => continue,
        };
        let undo = match fields[2] {
            "none" => None,
            "rename" => {
                let mut pairs = Vec::new();
                let mut valid = true;
                let payload = &fields[3..];
                if payload.len() % 2 != 0 {
                    valid = false;
                } else {
                    let (payload_pairs, _) = payload.as_chunks::<2>();
                    for pair in payload_pairs {
                        match (hex_decode(pair[0]), hex_decode(pair[1])) {
                            (Some(old), Some(new)) => {
                                pairs.push((PathBuf::from(old), PathBuf::from(new)));
                            }
                            _ => {
                                valid = false;
                                break;
                            }
                        }
                    }
                }
                if !valid {
                    continue;
                }
                Some(UndoAction::Rename { pairs })
            }
            "copy" | "move" if fields.len() >= 6 => {
                let Some(source) = hex_decode(fields[3]) else {
                    continue;
                };
                let Some(destination) = hex_decode(fields[4]) else {
                    continue;
                };
                let Some(fingerprint) = hex_decode(fields[5]) else {
                    continue;
                };
                if fields[2] == "copy" {
                    Some(UndoAction::Copy {
                        source: PathBuf::from(source),
                        destination: PathBuf::from(destination),
                        destination_fingerprint: fingerprint,
                    })
                } else {
                    Some(UndoAction::Move {
                        source: PathBuf::from(source),
                        destination: PathBuf::from(destination),
                        destination_fingerprint: fingerprint,
                    })
                }
            }
            _ => continue,
        };
        records.push(OperationRecord {
            description,
            undo,
            undone,
        });
        if records.len() > MAX_OPERATIONS {
            records.remove(0);
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_roundtrips_all_undo_record_types() {
        let records = vec![
            OperationRecord {
                description: "rename a.txt -> b.txt".into(),
                undo: Some(UndoAction::Rename {
                    pairs: vec![
                        (
                            PathBuf::from("C:/work/a.txt"),
                            PathBuf::from("C:/work/b.txt"),
                        ),
                        (
                            PathBuf::from("C:/work/c.txt"),
                            PathBuf::from("C:/work/d.txt"),
                        ),
                    ],
                }),
                undone: false,
            },
            OperationRecord {
                description: "copied and verified C:/work/copy.txt".into(),
                undo: Some(UndoAction::Copy {
                    source: PathBuf::from("C:/work/original.txt"),
                    destination: PathBuf::from("C:/work/copy.txt"),
                    destination_fingerprint: "fnv1a64:0123456789abcdef".into(),
                }),
                undone: true,
            },
            OperationRecord {
                description: "moved to C:/work/elsewhere.txt".into(),
                undo: Some(UndoAction::Move {
                    source: PathBuf::from("C:/work/old.txt"),
                    destination: PathBuf::from("C:/work/elsewhere.txt"),
                    destination_fingerprint: "fnv1a64:fedcba9876543210".into(),
                }),
                undone: false,
            },
            OperationRecord {
                description: "task #9 done".into(),
                undo: None,
                undone: false,
            },
        ];
        let serialized = serialize_operations(&records);
        assert_eq!(parse_operations(&serialized), records);
    }

    #[test]
    fn journal_ignores_malformed_lines_and_unknown_headers() {
        assert!(parse_operations("not a journal\nfoo\tbar").is_empty());
        let data = "engawa-journal-v1\n\
                    not-enough-fields\n\
                    zz\t0\tnone\n\
                    6869\tmaybe\tnone\n\
                    6869\t0\tunknown\n\
                    6869\t0\tmove\tzz\n\
                    6869\t0\tnone\n";
        let records = parse_operations(data);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].description, "hi");
        assert!(records[0].undo.is_none());
    }
}
