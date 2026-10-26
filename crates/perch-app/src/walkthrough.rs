//! A walkthrough of a branch, as far as it needs no window, no process and
//! no network: a file's hunks, which the agent names and a step folds by,
//! and the runs of them a step hides.
//!
//! A hunk is Code's own: the lines between two of the default folds
//! `doc::runs` makes for the file with no anchors, or between a fold and
//! the file's start or end, that have a change in them, numbered from 1
//! down the file. Two files with the same base and head blobs have the same
//! display buffer, and so the same hunks, which is what lets a step's
//! numbers stand for as long as its file's blobs do.

use perch_git::{DisplayBuffer, LineStatus, Row};

use crate::review::doc::{self, Hidden, HiddenLabel, HunkRange};

/// One of a file's hunks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// Its number, from 1 down the file.
    pub number: usize,
    /// Its first and last display line, inclusive, context and all.
    pub first: usize,
    pub last: usize,
    /// The header Code's divider over it would give it:
    /// `@@ -40,7 +40,9 @@ fn scan(`, with the function's context when the
    /// base has a line for it. `doc::hunk_labels` labels only a hunk with a
    /// divider over it, so the first hunk of a file that starts with a
    /// change gets its header here too.
    pub header: String,
}

/// A file's hunks, from its unified buffer and its base's text, when it
/// has one, for the headers' context.
pub fn hunks(buffer: &DisplayBuffer, base: Option<&str>) -> Vec<Hunk> {
    let len = buffer.len();
    let folds = doc::runs(buffer, &[]);
    let before = doc::lines_before(buffer);
    let base: Option<Vec<&str>> = base.map(|base| base.lines().collect());

    // The regions between the folds, and before the first and after the
    // last.
    let mut regions = Vec::with_capacity(folds.len() + 1);
    let mut start = 0;
    for fold in &folds {
        if fold.first > start {
            regions.push((start, fold.first - 1));
        }
        start = fold.last + 1;
    }
    if start < len {
        regions.push((start, len - 1));
    }

    let changed = |display: usize| {
        !matches!(
            buffer.rows[display],
            Row::Head {
                status: LineStatus::Unchanged,
                ..
            }
        )
    };
    regions
        .into_iter()
        .filter(|&(first, last)| (first..=last).any(changed))
        .enumerate()
        .map(|(i, (first, last))| {
            let range = HunkRange::between(&before, first, last + 1);
            let context = base
                .as_deref()
                .and_then(|base| perch_git::hunk_context(base, range.old_before));
            let header = match context {
                Some(context) => format!("{} {context}", range.header()),
                None => range.header(),
            };
            Hunk {
                number: i + 1,
                first,
                last,
                header,
            }
        })
        .collect()
}

/// What a hunk is to the step on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// The step shows it: one of its own, or one no step has that Show
    /// put back.
    Shown,
    /// Another step has it, by that step's index in the steps.
    Elsewhere(usize),
    /// No step has it.
    Unwalked,
}

/// The runs of a file's hunks the step on screen hides, each behind one
/// divider. A run is the hunks next to each other that one other step has,
/// or that no step has, with the unchanged lines between them and the
/// hunks shown, so that between two hunks shown there is one divider and
/// not a fold's, a run's and a fold's: it takes the lines above it back to
/// the last hunk shown, or to the top of the file, unless a run above has
/// them, and the lines below it to the next hunk, or to the end. `owner`
/// says what each hunk is, by number; `len` is the buffer's length.
pub fn hidden_runs(hunks: &[Hunk], len: usize, owner: impl Fn(usize) -> Owner) -> Vec<Hidden> {
    let owners: Vec<Owner> = hunks.iter().map(|h| owner(h.number)).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < hunks.len() {
        if owners[i] == Owner::Shown {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < hunks.len() && owners[j + 1] == owners[i] {
            j += 1;
        }
        let first = match i.checked_sub(1) {
            None => 0,
            Some(above) if owners[above] == Owner::Shown => hunks[above].last + 1,
            Some(_) => hunks[i].first,
        };
        let last = match hunks.get(j + 1) {
            Some(below) => below.first - 1,
            None => len.saturating_sub(1),
        };
        let changes = j - i + 1;
        let label = match owners[i] {
            Owner::Elsewhere(step) => HiddenLabel::Elsewhere { step, changes },
            _ => HiddenLabel::Unwalked { changes },
        };
        out.push(Hidden {
            first,
            last,
            hunks: (hunks[i].number, hunks[j].number),
            label,
        });
        i = j + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::doc::{build_hiding, build_split_hiding, DocRow, Reveals};
    use perch_git::file_diff;

    fn buffer(base: &str, head: &str) -> DisplayBuffer {
        DisplayBuffer::unified(head, base, &file_diff(base, head))
    }

    /// `n` lines numbered from `from`.
    fn context(from: usize, n: usize) -> String {
        (from..from + n).map(|i| format!("line {i}\n")).collect()
    }

    /// A file of `gaps.len() - 1` changes, each a line rewritten, with
    /// `gaps[k]` unchanged lines before change `k` and `gaps.last()` after
    /// the last. The base is the same with `old` for `new`.
    fn changes(gaps: &[usize]) -> (String, String) {
        let (mut base, mut head, mut at) = (String::new(), String::new(), 0);
        for (k, &gap) in gaps.iter().enumerate() {
            let lines = context(at, gap);
            base.push_str(&lines);
            head.push_str(&lines);
            at += gap;
            if k + 1 < gaps.len() {
                base.push_str(&format!("old {k}\n"));
                head.push_str(&format!("new {k}\n"));
            }
        }
        (base, head)
    }

    #[test]
    fn a_hunk_is_the_lines_between_two_default_folds_numbered_down_the_file() {
        // Three changes 30 lines apart, with 30 lines above and below.
        let (base, head) = changes(&[30, 30, 30, 30]);
        let b = buffer(&base, &head);
        let found = hunks(&b, Some(&base));
        let folds = doc::runs(&b, &[]);
        assert_eq!(folds.len(), 4, "one above, two between, one below");
        assert_eq!(
            found.iter().map(|h| h.number).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        for (hunk, (above, below)) in found.iter().zip(folds.iter().zip(&folds[1..])) {
            assert_eq!(hunk.first, above.last + 1);
            assert_eq!(hunk.last, below.first - 1);
        }
        // Code's headers: the hunk below each of the first three folds.
        let labels = doc::hunk_labels(&b, Some(&base), &folds);
        for (hunk, label) in found.iter().zip(&labels) {
            assert_eq!(Some(&hunk.header), label.as_ref());
        }
        assert!(found[0].header.starts_with("@@ -28,7 +28,7 @@"));
        assert!(
            found[1].header.ends_with(" line 56"),
            "the context is the nearest line of the base above the hunk: {}",
            found[1].header
        );
    }

    #[test]
    fn a_file_that_starts_with_a_change_has_a_header_for_its_first_hunk() {
        let (base, head) = changes(&[0, 30, 0]);
        let b = buffer(&base, &head);
        let found = hunks(&b, Some(&base));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].first, 0);
        assert_eq!(found[0].header, "@@ -1,4 +1,4 @@");
        assert_eq!(found[1].last, b.len() - 1);
    }

    #[test]
    fn changes_closer_than_a_fold_are_one_hunk() {
        // Seven lines between: git would split them, the code pane does
        // not fold fewer than thirteen.
        let (base, head) = changes(&[20, 7, 20]);
        let found = hunks(&buffer(&base, &head), Some(&base));
        assert_eq!(found.len(), 1);
        let (base, head) = changes(&[20, 13, 20]);
        assert_eq!(hunks(&buffer(&base, &head), Some(&base)).len(), 2);
    }

    #[test]
    fn the_same_sides_give_the_same_hunks_and_no_change_gives_none() {
        let (base, head) = changes(&[30, 30, 30]);
        assert_eq!(
            hunks(&buffer(&base, &head), Some(&base)),
            hunks(&buffer(&base, &head), Some(&base))
        );
        assert!(hunks(&buffer(&base, &base), Some(&base)).is_empty());
        assert!(hunks(&DisplayBuffer::default(), None).is_empty());
    }

    #[test]
    fn an_added_file_is_one_hunk_and_a_deleted_one_too() {
        let added = buffer("", &context(0, 50));
        assert_eq!(hunks(&added, None).len(), 1);
        let deleted = buffer(&context(0, 50), "");
        let found = hunks(&deleted, Some(&context(0, 50)));
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].first, found[0].last), (0, 49));
    }

    /// Hunks 1 and 3 of three shown, and 2 in step `step`.
    fn one_and_three(step: usize) -> impl Fn(usize) -> Owner {
        move |n| {
            if n == 2 {
                Owner::Elsewhere(step)
            } else {
                Owner::Shown
            }
        }
    }

    #[test]
    fn a_hunk_between_two_shown_is_one_divider_with_the_lines_about_it() {
        let (base, head) = changes(&[30, 30, 30, 30]);
        let b = buffer(&base, &head);
        let found = hunks(&b, Some(&base));
        let hidden = hidden_runs(&found, b.len(), one_and_three(5));
        assert_eq!(
            hidden,
            vec![Hidden {
                first: found[0].last + 1,
                last: found[2].first - 1,
                hunks: (2, 2),
                label: HiddenLabel::Elsewhere {
                    step: 5,
                    changes: 1
                },
            }]
        );
    }

    #[test]
    fn hunks_of_two_steps_side_by_side_are_two_dividers() {
        let (base, head) = changes(&[30, 30, 30, 30, 30]);
        let b = buffer(&base, &head);
        let found = hunks(&b, Some(&base));
        let hidden = hidden_runs(&found, b.len(), |n| match n {
            1 => Owner::Shown,
            2 => Owner::Elsewhere(3),
            3 => Owner::Elsewhere(4),
            _ => Owner::Unwalked,
        });
        assert_eq!(hidden.len(), 3);
        assert_eq!(hidden[0].first, found[0].last + 1);
        assert_eq!(
            hidden[0].last,
            found[2].first - 1,
            "it takes the lines below"
        );
        assert_eq!(hidden[1].first, found[2].first, "the run above took them");
        assert_eq!(hidden[2].last, b.len() - 1, "to the end of the file");
        assert_eq!(
            hidden[2].label,
            HiddenLabel::Unwalked { changes: 1 },
            "the last hunk is in no step"
        );
    }

    #[test]
    fn hunks_next_to_each_other_in_one_step_are_one_run() {
        let (base, head) = changes(&[30, 30, 30, 30]);
        let b = buffer(&base, &head);
        let found = hunks(&b, Some(&base));
        let hidden = hidden_runs(&found, b.len(), |n| {
            if n == 1 {
                Owner::Unwalked
            } else {
                Owner::Shown
            }
        });
        assert_eq!(hidden.len(), 1);
        assert_eq!((hidden[0].first, hidden[0].hunks), (0, (1, 1)));
        let hidden = hidden_runs(&found, b.len(), |n| {
            if n == 3 {
                Owner::Shown
            } else {
                Owner::Elsewhere(0)
            }
        });
        assert_eq!(
            hidden,
            vec![Hidden {
                first: 0,
                last: found[2].first - 1,
                hunks: (1, 2),
                label: HiddenLabel::Elsewhere {
                    step: 0,
                    changes: 2
                },
            }]
        );
    }

    #[test]
    fn a_step_showing_one_and_three_hides_two_in_the_stacked_layout() {
        let (base, head) = changes(&[30, 30, 30, 30]);
        let b = buffer(&base, &head);
        let found = hunks(&b, Some(&base));
        let hidden = hidden_runs(&found, b.len(), one_and_three(5));
        let folds = doc::runs(&b, &[]);
        let doc = build_hiding(&b, &folds, &hidden, &[], None);

        // The fold above hunk 1, hunk 1, the run, hunk 3, the fold below.
        let dividers: Vec<&DocRow> = doc
            .rows
            .iter()
            .filter(|r| matches!(r, DocRow::Divider { .. } | DocRow::Hidden { .. }))
            .collect();
        assert_eq!(dividers.len(), 3);
        assert_eq!(doc.folds.len(), 2, "the folds inside the run are gone");
        let row = doc
            .rows
            .iter()
            .position(|r| matches!(r, DocRow::Hidden { .. }))
            .unwrap();
        assert_eq!(doc.hidden_of(row), Some(hidden[0]));
        assert!(doc.text.contains("new 0") && doc.text.contains("new 2"));
        assert!(!doc.text.contains("new 1") && !doc.text.contains("old 1"));
        assert_eq!(doc.row_of_display(found[0].last), Some(row - 1));
        assert_eq!(doc.row_of_display(found[2].first), Some(row + 1));
        for display in hidden[0].first..=hidden[0].last {
            assert_eq!(doc.row_of_display(display), None, "display line {display}");
        }
    }

    #[test]
    fn a_step_showing_one_and_three_hides_two_in_a_split_too() {
        let (base, head) = changes(&[30, 30, 30, 30]);
        let b = buffer(&base, &head);
        let diff = file_diff(&base, &head);
        let alignment = perch_git::alignment(&diff, &base, &head);
        let found = hunks(&b, Some(&base));
        let hidden = hidden_runs(&found, b.len(), one_and_three(5));
        let folds = doc::runs(&b, &[]);
        let (left, right) = build_split_hiding(&alignment, &base, &b, &folds, &hidden, &[], None);
        assert_eq!(left.len(), right.len());
        let rows: Vec<usize> = (0..right.len())
            .filter(|&r| right.hidden_of(r).is_some())
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(left.hidden_of(rows[0]), right.hidden_of(rows[0]));
        assert!(!right.text.contains("new 1"));
        assert!(
            !left.text.contains("old 1"),
            "the removed line goes with it"
        );
        assert!(left.text.contains("old 0") && left.text.contains("old 2"));
    }

    #[test]
    fn shown_again_the_hunks_are_back_and_folded_as_code_folds_them() {
        let (base, head) = changes(&[30, 30, 30, 30]);
        let b = buffer(&base, &head);
        let found = hunks(&b, Some(&base));
        let folds = doc::runs(&b, &[]);
        let unwalked = hidden_runs(&found, b.len(), |n| {
            if n == 2 {
                Owner::Unwalked
            } else {
                Owner::Shown
            }
        });
        assert_eq!(unwalked[0].label, HiddenLabel::Unwalked { changes: 1 });
        // Show puts hunk 2 back: nothing is hidden, and the document is
        // Code's.
        let shown = hidden_runs(&found, b.len(), |_| Owner::Shown);
        assert!(shown.is_empty());
        assert_eq!(
            build_hiding(&b, &folds, &shown, &[], None),
            doc::build(&b, &folds, &[], None)
        );
    }

    #[test]
    fn folds_and_reveals_in_the_hunks_shown_are_as_they_are_with_none_hidden() {
        let (base, head) = changes(&[30, 30, 30, 30]);
        let b = buffer(&base, &head);
        let found = hunks(&b, Some(&base));
        let hidden = hidden_runs(&found, b.len(), |n| {
            if n == 3 {
                Owner::Elsewhere(1)
            } else {
                Owner::Shown
            }
        });
        let folds = doc::runs(&b, &[]);
        // The fold between hunks 1 and 2 revealed whole.
        let between = folds[1];
        let mut reveals = Reveals::default();
        reveals.add(between.first_head, between.last_head());
        let revealed = reveals.apply(&folds);
        let doc = build_hiding(&b, &revealed, &hidden, &[], None);
        assert!(
            doc.folds
                .iter()
                .all(|f| f.default_heads != between.default_heads),
            "the revealed fold stays open"
        );
        assert!(doc.row_of_display(between.first).is_some());
        assert_eq!(
            doc.folds[0], folds[0],
            "the fold above the file's first hunk is as it was"
        );
        let rows: Vec<&DocRow> = doc
            .rows
            .iter()
            .filter(|r| !matches!(r, DocRow::Line { .. }))
            .collect();
        assert_eq!(rows.len(), 2, "the top fold and the run: {rows:?}");
    }
}
