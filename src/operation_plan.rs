//! Structured file-operation plans shared by copy/move/link/delete commands,
//! drag-and-drop, and paste. A plan snapshots sources before any filesystem
//! change, resolves targets, records conflict/confirmation policy, and is then
//! reviewed/resolved before dispatch.

use std::path::{Path, PathBuf};

use crate::layout::PanelId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationKind {
    Copy,
    Move,
    Link,
    Delete,
}

impl OperationKind {
    pub fn verb(self) -> &'static str {
        match self {
            OperationKind::Copy => "Copy",
            OperationKind::Move => "Move",
            OperationKind::Link => "Link",
            OperationKind::Delete => "Delete",
        }
    }

    pub fn lower_verb(self) -> &'static str {
        match self {
            OperationKind::Copy => "copy",
            OperationKind::Move => "move",
            OperationKind::Link => "link",
            OperationKind::Delete => "delete",
        }
    }

    pub fn destructive(self) -> bool {
        matches!(self, OperationKind::Move | OperationKind::Delete)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictPolicy {
    Ask,
    Overwrite,
    Skip,
    Fail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmationPolicy {
    Never,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanEntryState {
    Pending,
    Overwrite,
    Skip,
}

impl PlanEntryState {
    pub fn label(self) -> &'static str {
        match self {
            PlanEntryState::Pending => "Ready",
            PlanEntryState::Overwrite => "Overwrite",
            PlanEntryState::Skip => "Skip",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlanEntry {
    pub source: PathBuf,
    pub source_is_dir: bool,
    pub source_len: u64,
    pub target: Option<PathBuf>,
    pub state: PlanEntryState,
}

impl PlanEntry {
    pub fn target_exists(&self) -> bool {
        self.target.as_ref().is_some_and(|target| target.exists())
    }
}

#[derive(Clone, Debug)]
pub struct FileOperationPlan {
    pub kind: OperationKind,
    pub entries: Vec<PlanEntry>,
    pub target: Option<PathBuf>,
    pub conflict_policy: ConflictPolicy,
    pub confirmation: ConfirmationPolicy,
    pub scope_label: String,
    pub source_panel: Option<PanelId>,
}

impl FileOperationPlan {
    pub fn source_snapshot(source: &Path) -> (Option<PathBuf>, bool, u64) {
        std::fs::metadata(source)
            .map(|meta| (Some(source.to_path_buf()), meta.is_dir(), meta.len()))
            .unwrap_or((None, false, 0))
    }

    pub fn transfer(
        kind: OperationKind,
        sources: Vec<PathBuf>,
        target: PathBuf,
        conflict_policy: ConflictPolicy,
        confirmation: ConfirmationPolicy,
        scope_label: String,
        source_panel: Option<PanelId>,
    ) -> Result<Self, String> {
        if sources.is_empty() {
            return Err("no items to operate on".into());
        }
        let target_is_dir = target.is_dir();
        if sources.len() > 1 && !target_is_dir {
            return Err("destination must be an existing directory for multiple items".into());
        }
        let entries = sources
            .into_iter()
            .map(|source| {
                let (snapshot, is_dir, len) = Self::source_snapshot(&source);
                let final_target = if target_is_dir {
                    target.join(source.file_name().unwrap_or_default())
                } else {
                    target.clone()
                };
                PlanEntry {
                    source: snapshot.unwrap_or(source),
                    source_is_dir: is_dir,
                    source_len: len,
                    target: Some(final_target),
                    state: PlanEntryState::Pending,
                }
            })
            .collect();
        Ok(Self {
            kind,
            entries,
            target: Some(target),
            conflict_policy,
            confirmation,
            scope_label,
            source_panel,
        })
    }

    pub fn delete(
        sources: Vec<PathBuf>,
        scope_label: String,
        source_panel: Option<PanelId>,
    ) -> Result<Self, String> {
        if sources.is_empty() {
            return Err("no items to delete".into());
        }
        let entries = sources
            .into_iter()
            .map(|source| {
                let (snapshot, is_dir, len) = Self::source_snapshot(&source);
                PlanEntry {
                    source: snapshot.unwrap_or(source),
                    source_is_dir: is_dir,
                    source_len: len,
                    target: None,
                    state: PlanEntryState::Pending,
                }
            })
            .collect();
        Ok(Self {
            kind: OperationKind::Delete,
            entries,
            target: None,
            conflict_policy: ConflictPolicy::Fail,
            confirmation: ConfirmationPolicy::Danger,
            scope_label,
            source_panel,
        })
    }

    pub fn source_paths(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .map(|entry| entry.source.clone())
            .collect()
    }

    pub fn pending_conflicts(&self) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.state == PlanEntryState::Pending && entry.target_exists())
            .map(|(index, _)| index)
            .collect()
    }

    pub fn estimated_bytes(&self) -> u64 {
        self.entries
            .iter()
            .filter(|entry| entry.state != PlanEntryState::Skip)
            .map(|entry| entry.source_len)
            .sum()
    }

    pub fn confirm_text(&self) -> (String, String) {
        let count = self.entries.len();
        let sources = self.source_paths();
        match self.kind {
            OperationKind::Delete => {
                let (title, verb) = if cfg!(windows) {
                    (format!("Move {count} item(s) to Recycle Bin"), "Recycle")
                } else {
                    (format!("Delete {count} item(s)"), "Delete")
                };
                let header = format!("{verb} {count} item(s) ({})", self.scope_label);
                (title, confirm_target_message(&[header], &sources))
            }
            OperationKind::Move => {
                let header = format!("Move {count} item(s) ({})", self.scope_label);
                let mut lines = vec![header];
                if let Some(target) = &self.target {
                    lines.push(format!("To: {}", target.display()));
                }
                (
                    format!("Confirm move of {count} item(s)"),
                    confirm_target_message(&lines, &sources),
                )
            }
            OperationKind::Copy | OperationKind::Link => {
                let header = format!(
                    "{} {count} item(s) ({})",
                    self.kind.verb(),
                    self.scope_label
                );
                let mut lines = vec![header];
                if let Some(target) = &self.target {
                    lines.push(format!("To: {}", target.display()));
                }
                (
                    format!("Confirm {} of {count} item(s)", self.kind.lower_verb()),
                    confirm_target_message(&lines, &sources),
                )
            }
        }
    }
}

pub fn confirm_target_message(header_lines: &[String], paths: &[PathBuf]) -> String {
    // Confirmation modals render at most four message rows.
    const MAX_LINES: usize = 4;
    let mut lines: Vec<String> = header_lines.iter().take(MAX_LINES).cloned().collect();
    let slots = MAX_LINES.saturating_sub(lines.len());
    if paths.is_empty() {
        return lines.join("\n");
    }
    if slots == 0 {
        if let Some(last) = lines.last_mut() {
            last.push_str(&format!(" · {} item(s)", paths.len()));
        }
    } else if paths.len() <= slots {
        lines.extend(paths.iter().map(|path| path.display().to_string()));
    } else if slots >= 2 {
        for path in paths.iter().take(slots - 1) {
            lines.push(path.display().to_string());
        }
        lines.push(format!("… and {} more", paths.len() - (slots - 1)));
    } else {
        lines.push(format!(
            "{} … and {} more",
            paths[0].display(),
            paths.len() - 1
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "engawa-plan-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn transfer_plan_resolves_targets_and_tracks_conflicts() {
        let dir = temp_dir("transfer");
        let src_dir = dir.join("src");
        let dst_dir = dir.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let first = src_dir.join("one.txt");
        let second = src_dir.join("two.txt");
        std::fs::write(&first, b"one").unwrap();
        std::fs::write(&second, b"two").unwrap();
        std::fs::write(dst_dir.join("two.txt"), b"existing").unwrap();

        let mut plan = FileOperationPlan::transfer(
            OperationKind::Copy,
            vec![first.clone(), second.clone()],
            dst_dir.clone(),
            ConflictPolicy::Ask,
            ConfirmationPolicy::Never,
            "2 selected item(s)".into(),
            None,
        )
        .unwrap();
        assert_eq!(plan.entries.len(), 2);
        assert_eq!(plan.entries[0].target, Some(dst_dir.join("one.txt")));
        assert_eq!(plan.entries[1].target, Some(dst_dir.join("two.txt")));
        assert_eq!(plan.entries[0].source_len, 3);
        assert_eq!(plan.estimated_bytes(), 6);
        assert_eq!(plan.pending_conflicts(), vec![1]);
        plan.entries[1].state = PlanEntryState::Skip;
        assert!(plan.pending_conflicts().is_empty());
        assert_eq!(plan.estimated_bytes(), 3);
        let (title, message) = plan.confirm_text();
        assert!(title.contains("Confirm copy of 2 item(s)"), "{title}");
        assert!(
            message.contains(&dst_dir.display().to_string()),
            "{message}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delete_plan_is_dangerous_and_reports_windows_title() {
        let dir = temp_dir("delete");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"a").unwrap();
        let plan = FileOperationPlan::delete(vec![file.clone()], "1 selected item(s)".into(), None)
            .unwrap();
        assert_eq!(plan.kind, OperationKind::Delete);
        assert_eq!(plan.confirmation, ConfirmationPolicy::Danger);
        let (title, message) = plan.confirm_text();
        assert!(message.contains("a.txt"), "{message}");
        if cfg!(windows) {
            assert!(title.contains("Recycle Bin"), "{title}");
        } else {
            assert!(title.contains("Delete"), "{title}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
