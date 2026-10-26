//! A walkthrough of a branch: the steps an agent split it into, and what
//! they were written for.
//!
//! One per item, kept in the cache and never sent anywhere. A walkthrough
//! is for one base and one head, and records the blobs every file changed
//! between them had, so that a push can be told apart from a rebase that
//! left the files as they were.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// A walkthrough, as written and as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Walkthrough {
    pub item_id: String,
    /// The merge base and the head Branch read when it was written.
    pub base: String,
    pub head: String,
    /// Who wrote it: the agent by `perch_agent::Backend::name`, the model,
    /// and the effort by `perch_agent::Effort::name`. A Rewrite runs the
    /// same.
    pub backend: String,
    pub model: String,
    pub effort: String,
    pub written_at: Timestamp,
    /// Every file changed between `base` and `head`, steps or not.
    pub files: Vec<WalkFile>,
    pub steps: Vec<WalkStep>,
}

/// A file changed between a walkthrough's base and head, by its blobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkFile {
    pub path: String,
    /// `None` for an added file.
    pub base_blob: Option<String>,
    /// `None` for a deleted file.
    pub head_blob: Option<String>,
}

/// One step: a file, the hunks of it the step covers, numbered from 1
/// down the file as the code pane folds it, and what the agent said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkStep {
    /// `s1`, `s2`, …, kept for the walkthrough's life, through rewrites.
    pub id: String,
    pub title: String,
    pub path: String,
    /// Empty for a binary file, which has none.
    pub hunks: Vec<usize>,
    /// GitHub Markdown.
    pub body: String,
}

impl Walkthrough {
    /// A step by its id.
    pub fn step(&self, id: &str) -> Option<&WalkStep> {
        self.steps.iter().find(|s| s.id == id)
    }

    /// Where a step is in the steps, by its id.
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.steps.iter().position(|s| s.id == id)
    }

    /// The record of a file, by path.
    pub fn file(&self, path: &str) -> Option<&WalkFile> {
        self.files.iter().find(|f| f.path == path)
    }
}
