//! Pure fold-run and hunk-range helpers shared between the engine
//! (walkthrough hunk indexing) and the code pane document builder.

use perch_git::{DisplayBuffer, LineStatus, Row};

/// How many lines of context stay in view on each side of a change or an
/// anchor. A run that is not longer than twice this is shown whole: a
/// divider hiding two lines is worse than the two lines.
pub const CONTEXT_LINES: usize = 3;

/// How many lines a divider's Up or Down reveals at one end of its run,
/// as github.com's expanders do. A run between two changes of this many
/// lines or fewer offers All instead, since one click of either would
/// open it whole anyway.
pub const REVEAL_STEP: usize = 20;

/// How a divider's expander opens its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Expand {
    Down,
    Up,
    All,
}

/// What a hidden run's divider says it stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HiddenLabel {
    /// Hunks another step has: that step, by its index in the
    /// walkthrough's steps, and how many hunks.
    Elsewhere { step: usize, changes: usize },
    /// Hunks no step has, and how many.
    Unwalked { changes: usize },
}

/// A run of display lines a walkthrough's step hides behind one divider:
/// one or more of the file's hunks that it does not show, and the
/// unchanged lines between them and the hunks it does. Unlike a fold it
/// has changes and ghosts in it, so it has no head lines to reveal by and
/// no expanders; its divider says where the hunks are instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Hidden {
    /// First and last display line hidden, inclusive.
    pub first: usize,
    pub last: usize,
    /// The hunks it holds, numbered from 1 down the file, inclusive.
    pub hunks: (usize, usize),
    pub label: HiddenLabel,
}

impl Hidden {
    /// Whether a display line is behind it.
    pub fn holds(&self, display: usize) -> bool {
        (self.first..=self.last).contains(&display)
    }
}

/// The display line of each head line, by head line. The buffer keeps the
/// head's lines in order, so the table is the head rows' positions.
pub fn display_of_heads(buffer: &DisplayBuffer) -> Vec<usize> {
    buffer
        .rows
        .iter()
        .enumerate()
        .filter_map(|(display, row)| row.head_line().map(|_| display))
        .collect()
}

/// A run of unchanged display lines a divider stands for. The run has no
/// ghost in it, so its head lines are as consecutive as its display lines,
/// and `first_head` places it in the head file for the reveals, which are
/// in head lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Run {
    /// First and last display line hidden, inclusive.
    pub first: usize,
    pub last: usize,
    /// The head line `first` is.
    pub first_head: usize,
    /// The head lines of the run as the folds have it by default, which
    /// this is a piece of once the reveals have cut it: what Reset folds
    /// back to, and what a reveal has to overlap for Reset to be offered,
    /// so that the divider above a run revealed in the middle offers it.
    pub default_heads: (usize, usize),
}

impl Run {
    /// A run of the default folds, which is its own default.
    pub fn new(first: usize, last: usize, first_head: usize) -> Self {
        let last_head = first_head + (last - first);
        Self {
            first,
            last,
            first_head,
            default_heads: (first_head, last_head),
        }
    }

    /// The head line `last` is.
    pub fn last_head(&self) -> usize {
        self.first_head + (self.last - self.first)
    }

    /// How many lines the run hides.
    pub fn len(&self) -> usize {
        self.last - self.first + 1
    }

    /// The expanders the run's divider holds, top to bottom, a row each,
    /// as github.com chooses them: Up alone for a run that starts the file,
    /// which has no code above it to grow down, and Down alone for one
    /// that ends it; between two changes, All for a run one step opens
    /// whole, and Down over Up for a longer one. `len` is the length of
    /// the buffer the run is in.
    pub fn expanders(&self, len: usize) -> &'static [Expand] {
        if self.first == 0 {
            &[Expand::Up]
        } else if self.last + 1 >= len {
            &[Expand::Down]
        } else if self.len() <= REVEAL_STEP {
            &[Expand::All]
        } else {
            &[Expand::Down, Expand::Up]
        }
    }

    /// The head lines an expander reveals.
    pub fn reveals(&self, expand: Expand) -> (usize, usize) {
        match expand {
            Expand::Down => self.top(),
            Expand::Up => self.bottom(),
            Expand::All => self.whole(),
        }
    }

    /// The head lines Down reveals: the first `REVEAL_STEP` of the run,
    /// which follow the code above the divider.
    pub fn top(&self) -> (usize, usize) {
        (
            self.first_head,
            (self.first_head + REVEAL_STEP - 1).min(self.last_head()),
        )
    }

    /// The head lines Up reveals: the last `REVEAL_STEP` of the run,
    /// which lead into the code below the divider.
    pub fn bottom(&self) -> (usize, usize) {
        (
            (self.last_head() + 1)
                .saturating_sub(REVEAL_STEP)
                .max(self.first_head),
            self.last_head(),
        )
    }

    /// The head lines All reveals: every one.
    pub fn whole(&self) -> (usize, usize) {
        (self.first_head, self.last_head())
    }
}

/// A hunk as a git header counts it: how many lines of each file come
/// before it, and how many of each it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HunkRange {
    pub old_before: usize,
    pub old_count: usize,
    pub new_before: usize,
    pub new_count: usize,
}

impl HunkRange {
    /// The header's ranges, as git writes them: `@@ -12,7 +12,8 @@`, a
    /// count of one left off, and an empty side numbered by the line
    /// before it.
    pub fn header(&self) -> String {
        let side = |before: usize, count: usize| match count {
            0 => format!("{before},0"),
            1 => format!("{}", before + 1),
            n => format!("{},{n}", before + 1),
        };
        format!(
            "@@ -{} +{} @@",
            side(self.old_before, self.old_count),
            side(self.new_before, self.new_count)
        )
    }

    /// The hunk of display lines `start` up to `end`, exclusive, by the
    /// counts `lines_before` gives.
    pub fn between(before: &[(usize, usize)], start: usize, end: usize) -> Self {
        let ((old_before, new_before), (old_end, new_end)) = (before[start], before[end]);
        HunkRange {
            old_before,
            old_count: old_end - old_before,
            new_before,
            new_count: new_end - new_before,
        }
    }
}

/// The hunk shown below each divider, by fold: the display lines from the
/// one after its run up to the next run, or to the end of the buffer.
/// `None` for a run that ends the buffer, which has nothing below it and,
/// as on github.com, no header. Every ghost and every unchanged line is a
/// line of the base, in order, and every line that is not a ghost is one
/// of the head, so one pass counts both.
///
/// `None` too for a fold past the end of `buffer`. The divider layer's
/// labels read the file and the doc's folds, and when a reload shortens
/// the file they run once with the new buffer and the old folds, before
/// the doc is rebuilt and the folds catch up.
pub fn hunks_below(buffer: &DisplayBuffer, folds: &[Run]) -> Vec<Option<HunkRange>> {
    let before = lines_before(buffer);
    folds
        .iter()
        .enumerate()
        .map(|(i, run)| {
            let start = run.last + 1;
            if start >= buffer.len() {
                return None;
            }
            let end = folds.get(i + 1).map_or(buffer.len(), |next| next.first);
            if end > buffer.len() || start > end {
                return None;
            }
            Some(HunkRange::between(&before, start, end))
        })
        .collect()
}

/// The base and head lines before each display line of a buffer, and past
/// the last. Every ghost and every unchanged line is a line of the base,
/// in order, and every line that is not a ghost is one of the head, so one
/// pass counts both.
pub fn lines_before(buffer: &DisplayBuffer) -> Vec<(usize, usize)> {
    let mut before = Vec::with_capacity(buffer.len() + 1);
    let (mut old, mut new) = (0, 0);
    before.push((old, new));
    for row in &buffer.rows {
        match row {
            Row::Deleted { .. } => old += 1,
            Row::Head {
                status: LineStatus::Unchanged,
                ..
            } => {
                old += 1;
                new += 1;
            }
            Row::Head { .. } => new += 1,
        }
        before.push((old, new));
    }
    before
}

/// What each divider's row says, by fold: the header of the hunk below
/// it, `@@ -1473,6 +1509,7 @@ impl Manifest {`, with the context git
/// would give it from `base`, the base file's text, when there is one.
/// `None` where `hunks_below` has no hunk.
pub fn hunk_labels(
    buffer: &DisplayBuffer,
    base: Option<&str>,
    folds: &[Run],
) -> Vec<Option<String>> {
    let base: Option<Vec<&str>> = base.map(|base| base.lines().collect());
    hunks_below(buffer, folds)
        .into_iter()
        .map(|hunk| {
            let hunk = hunk?;
            let context = base
                .as_deref()
                .and_then(|base| perch_git::hunk_context(base, hunk.old_before));
            Some(match context {
                Some(context) => format!("{} {context}", hunk.header()),
                None => hunk.header(),
            })
        })
        .collect()
}

/// The default folds of a buffer: every run of unchanged display lines,
/// less the context at each end that touches something, where what is
/// left to hide is more than six lines. A divider over six lines or fewer
/// is worse than the lines, so such a run is shown whole; the same rule
/// governs the pieces a reveal leaves. The run at the top of the file
/// keeps its context before the first change and folds from line one; the
/// run at the bottom keeps its context after the last and folds to the
/// end. A buffer that is one run has nothing to fold around and gives none.
///
/// What a run is folded around is a change, a ghost, or a line in
/// `anchors`, which are inclusive head line ranges, zero based: the
/// reader's threads from their first line to their last, and GitHub's
/// review comments. A line an anchor sits on is never folded.
pub fn runs(buffer: &DisplayBuffer, anchors: &[(usize, usize)]) -> Vec<Run> {
    let len = buffer.len();
    let display_of_head = display_of_heads(buffer);
    let mut anchored = vec![false; len];
    for &(first, last) in anchors {
        for head in first..=last.max(first) {
            if let Some(&display) = display_of_head.get(head) {
                anchored[display] = true;
            }
        }
    }
    let foldable = |display: usize| {
        buffer.rows[display].status() == Some(LineStatus::Unchanged) && !anchored[display]
    };

    let mut out = Vec::new();
    let mut display = 0;
    while display < len {
        if !foldable(display) {
            display += 1;
            continue;
        }
        let start = display;
        while display < len && foldable(display) {
            display += 1;
        }
        let end = display - 1;

        let at_top = start == 0;
        let at_bottom = end + 1 == len;
        if at_top && at_bottom {
            continue;
        }
        // A run no longer than its context at both ends has nothing left
        // to hide.
        if end - start < 2 * CONTEXT_LINES {
            continue;
        }
        let first = if at_top { start } else { start + CONTEXT_LINES };
        let last = if at_bottom { end } else { end - CONTEXT_LINES };
        // Six lines or fewer left to hide: shown whole, as a reveal's piece
        // of that size is.
        if first > last || last - first < 2 * CONTEXT_LINES {
            continue;
        }
        let Some(first_head) = buffer.head_line(first) else {
            continue;
        };
        out.push(Run::new(first, last, first_head));
    }
    out
}
