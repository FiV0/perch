//! Walkthrough: an agent's walk through the branch, a step at a time, in
//! the order it is best read.
//!
//! Before there is one, the pane offers to have one written, and while
//! the first is written it shows the run. After that it is a step at a
//! time: a strip with the steps' menu, the way back and on, and Code's own
//! controls for the file; the step's summary on the left; and the step's
//! part of the diff on the right, in Code's editor, folded to the step's
//! hunks with the rest of the file's behind dividers that say where it
//! is. A push that changes a step's file leaves the step readable as it
//! was written, says so, and offers to write it again.

use std::rc::Rc;
use std::sync::Arc;

use floem::prelude::*;
use floem::reactive::{Effect, Memo, SignalGet, SignalUpdate, SignalWith};
use floem::style::CursorStyle;
use floem::views::{
    dyn_container, dyn_stack, Container, Decorators, Empty, Label, ScrollExt, Stack,
};
use perch_core::{Author, CommentThread, WalkStep, Walkthrough};
use perch_git::Scope;

use crate::backend::{Backend, Event};
use crate::icons::SidebarIcon;
use crate::review::cards::{tip, tip_with};
use crate::review::doc::{CardId, Hidden};
use crate::review::model::{AgentChoice, ItemTab, LoadedFile, ReviewState, WalkNote, WalkRun};
use crate::review::threads::{model_groups, nearest_effort};
use crate::review::OpenFile;
use crate::state::{AppState, ToastOpen, Tone};
use crate::theme;
use crate::ui::menu::{Menu, MenuExt};
use crate::ui::widgets::{action_button, centered_message, clickable, sidebar_glyph};
use crate::walkthrough::{self as walk, Owner, Stale};

// ---------------------------------------------------------------------------
// What the backend says
// ---------------------------------------------------------------------------

/// A walkthrough's events, for the window `review` is: the open item's
/// walkthrough as kept, its run's progress, and how the run ended. A run
/// that ends with a walkthrough while its item is not on Walkthrough here
/// says so in a toast, in the window that started it.
pub fn apply(app: AppState, review: ReviewState, event: Event) {
    match event {
        Event::Walkthrough {
            item_id,
            walkthrough,
        } => {
            if review.is_item(&item_id) {
                review.walkthrough.set(walkthrough);
            }
        }
        Event::WalkthroughProgress {
            item_id,
            run,
            rewriting,
        } => {
            if review.is_item(&item_id) {
                review.walk_note.set(None);
                review.walk_run.set(Some(WalkRun {
                    run: *run,
                    rewriting,
                }));
            }
        }
        Event::WalkthroughWritten {
            item_id,
            walkthrough,
        } => {
            let open = review.is_item(&item_id);
            let showing = open && review.tab.get_untracked() == ItemTab::Walkthrough;
            if open {
                land(review, walkthrough);
            }
            if ended_here(app, &item_id) && !showing {
                app.notify_with(
                    format!("Walkthrough ready for {}", title_of(app, &item_id)),
                    Tone::Success,
                    Some(ToastOpen::Walkthrough { item_id }),
                );
            }
        }
        Event::WalkthroughFailed { item_id, message } => {
            let open = review.is_item(&item_id);
            let showing = open && review.tab.get_untracked() == ItemTab::Walkthrough;
            if open {
                review.walk_run.set(None);
                review
                    .walk_note
                    .set(Some(WalkNote::Failed(message.clone())));
            }
            // Away from it, the reason would be gone by the time the
            // reader came back: a new open forgets it.
            if ended_here(app, &item_id) && !showing {
                app.notify(
                    format!(
                        "The walkthrough for {} wasn't written. {message}",
                        title_of(app, &item_id)
                    ),
                    Tone::Warning,
                );
            }
        }
        Event::WalkthroughStopped { item_id } => {
            if review.is_item(&item_id) {
                review.walk_run.set(None);
                review.walk_note.set(Some(WalkNote::Stopped));
            }
            ended_here(app, &item_id);
        }
        _ => {}
    }
}

/// Whether this window started the item's run, which has ended: it is
/// forgotten here.
fn ended_here(app: AppState, item_id: &str) -> bool {
    app.walk_started
        .try_update(|started| started.remove(item_id))
        .unwrap_or(false)
}

fn title_of(app: AppState, item_id: &str) -> String {
    app.item(item_id)
        .map(|item| item.title().to_string())
        .unwrap_or_default()
}

/// A walkthrough written for the open item takes the old one's place. A
/// Rewrite keeps the reader on the step they were on when it was kept,
/// and on a changed step goes to the step written in its place, or the
/// nearest before it; a new walkthrough starts at step 1.
fn land(state: ReviewState, new: Arc<Walkthrough>) {
    let old = state.walkthrough.get_untracked();
    let rewrite = state
        .walk_run
        .with_untracked(|run| run.as_ref().is_some_and(|run| run.rewriting.is_some()));
    let at = match old.as_deref() {
        Some(old) if rewrite => {
            let on = state
                .walk_step
                .get_untracked()
                .or_else(|| old.steps.first().map(|s| s.id.clone()));
            on.and_then(|on| walk::landing(old, &new.steps, &on))
        }
        _ => None,
    };
    Effect::batch(|| {
        state.walk_run.set(None);
        state.walk_note.set(None);
        if rewrite {
            state
                .walk_places
                .update(|places| places.retain(|id, _| new.step(id).is_some()));
        } else {
            state.walk_places.set(Default::default());
        }
        state.walkthrough.set(Some(new));
        state.go_to_step(at);
        if state.tab.get_untracked() == ItemTab::Walkthrough {
            state.editor_epoch.update(|e| *e += 1);
        }
    });
}

// ---------------------------------------------------------------------------
// Asking for one
// ---------------------------------------------------------------------------

/// The agent a walkthrough is written with: the one last sent, else
/// config's.
pub fn choice(app: AppState, state: ReviewState) -> AgentChoice {
    state
        .agent_last
        .get()
        .unwrap_or_else(|| crate::review::threads::defaults(app))
}

/// Whether any agent's CLI is there to write one. Tracked.
fn has_agent(app: AppState) -> bool {
    app.agent.with(|agent| !model_groups(agent).is_empty())
}

/// What a Rewrite runs: the walkthrough's own agent, model and effort,
/// or the picked agent when that CLI has gone.
fn rewrite_choice(app: AppState, state: ReviewState, walk: &Walkthrough) -> AgentChoice {
    let backend = perch_agent::Backend::parse(&walk.backend);
    let there = backend.is_some_and(|backend| {
        app.agent.with_untracked(|agent| {
            model_groups(agent)
                .iter()
                .flatten()
                .any(|(b, _)| *b == backend)
        })
    });
    match backend {
        Some(backend) if there => (
            backend,
            walk.model.clone(),
            perch_agent::Effort::parse(&walk.effort).unwrap_or_default(),
        ),
        _ => choice(app, state),
    }
}

/// Start a run: a new walkthrough, or with `rewrite` the changed steps of
/// the one there is. The pane shows it at once; the backend's progress
/// takes over.
fn write(app: AppState, state: ReviewState, backend: &Backend, chosen: AgentChoice, rewrite: bool) {
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    let rewriting = rewrite.then(|| stale(state).map_or(0, |s| s.changed.len()));
    let mut progress = walk::Progress::new(chosen.0.name(), &chosen.1, chosen.2.name());
    progress.run.status = perch_core::RunStatus::Starting;
    state.walk_note.set(None);
    state.walk_run.set(Some(WalkRun {
        run: progress.run,
        rewriting,
    }));
    app.walk_started.update(|started| {
        started.insert(item_id.clone());
    });
    backend.write_walkthrough(&item_id, chosen, rewrite);
}

/// Start over: the walkthrough there is goes, from the cache too, and a
/// new one is written from scratch with the picked agent. The pane shows
/// the run, as it does the first one's; a run stopped or failed leaves
/// the offer, with no walkthrough to go back to.
fn start_over(app: AppState, state: ReviewState, backend: &Backend) {
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    Effect::batch(|| {
        state.walkthrough.set(None);
        state.walk_step.set(None);
        state.walk_whole.set(false);
        state.walk_shown.set(Default::default());
        state.walk_places.set(Default::default());
        backend.discard_walkthrough(&item_id);
        write(app, state, backend, choice(app, state), false);
    });
}

fn stop(state: ReviewState, backend: &Backend) {
    if let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    {
        backend.stop_walkthrough(&item_id);
    }
}

/// The agent's name as the pane says it.
fn agent_word(backend: perch_agent::Backend) -> &'static str {
    walk::agent_name(backend)
}

// ---------------------------------------------------------------------------
// The steps and the code
// ---------------------------------------------------------------------------

/// What a push did to the open item's walkthrough, against Branch's
/// changed list as it is now. `None` while that list is another scope's,
/// or not here yet. Tracked.
pub fn stale(state: ReviewState) -> Option<Stale> {
    let walk = state.walkthrough.get()?;
    if state.scope.get() != Scope::Branch
        || state.files_pending.with(Option::is_some)
        || !state.ready.get()
    {
        return None;
    }
    Some(state.changed_files.with(|files| walk::stale(&walk, files)))
}

/// Whether the step on screen is one a push changed. Tracked.
fn step_changed(state: ReviewState, step: &WalkStep) -> bool {
    stale(state).is_some_and(|s| s.changed.contains(&step.id))
}

/// Whether a step's file is still one the branch changes. Tracked.
fn still_changed(state: ReviewState, step: &WalkStep) -> bool {
    state
        .changed_files
        .with(|files| files.iter().any(|f| f.path == step.path))
}

/// The runs of `file`'s hunks the step on screen hides: those another
/// step has, and those no step has that Show has not put back. None off
/// Walkthrough, for a file the step is not about, under Show whole, and
/// for a step a push changed, which shows its file's whole diff as it is
/// now. Tracked.
pub fn hidden_in(state: ReviewState, file: &LoadedFile) -> Vec<Hidden> {
    if state.tab.get() != ItemTab::Walkthrough || state.walk_whole.get() || file.status.is_none() {
        return Vec::new();
    }
    let Some(step) = state.shown_step() else {
        return Vec::new();
    };
    if step.path != file.path || step.hunks.is_empty() || step_changed(state, &step) {
        return Vec::new();
    }
    let Some(walkthrough) = state.walkthrough.get() else {
        return Vec::new();
    };
    let shown = state.walk_shown.get();
    let hunks = walk::hunks(&file.buffer, None);
    walk::hidden_runs(&hunks, file.buffer.len(), |n| {
        if step.hunks.contains(&n) || shown.contains(&n) {
            return Owner::Shown;
        }
        match walkthrough
            .steps
            .iter()
            .position(|s| s.path == step.path && s.hunks.contains(&n))
        {
            Some(index) => Owner::Elsewhere(index),
            None => Owner::Unwalked,
        }
    })
}

/// Whether the step on screen shows a head line of `path`: its file,
/// loaded, and the line not behind a divider of the step's own. A line in
/// a fold between the step's hunks counts: going there opens it, as on
/// Code.
pub fn shows_line(state: ReviewState, path: &str, line: usize) -> bool {
    Effect::untrack(|| {
        if state.shown_step().is_none_or(|s| s.path != path) {
            return false;
        }
        let Some(file) = state.file(path) else {
            return false;
        };
        let Some(display) = file
            .buffer
            .rows
            .iter()
            .position(|r| r.head_line() == Some(line))
        else {
            return false;
        };
        !hidden_in(state, &file).iter().any(|h| h.holds(display))
    })
}

/// `Ctrl-D` and `Ctrl-U`: the next step or the previous. Nothing at the
/// ends, or with no walkthrough. Whether it moved.
pub fn step_by(state: ReviewState, forward: bool) -> bool {
    let target = Effect::untrack(|| {
        let walk = state.walkthrough.get()?;
        let on = state.shown_step()?;
        let at = walk.index_of(&on.id)?;
        let next = if forward {
            at.checked_add(1)?
        } else {
            at.checked_sub(1)?
        };
        walk.steps.get(next).map(|s| s.id.clone())
    });
    match target {
        Some(id) => {
            state.go_to_step(Some(id));
            true
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// The pane
// ---------------------------------------------------------------------------

/// What the pane is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shows {
    /// No walkthrough and no run: the offer to write one.
    Offer,
    /// The first walkthrough being written.
    Run,
    /// A step.
    Step,
}

/// Walkthrough's pane.
pub fn pane(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
) -> impl IntoView {
    // Walkthrough reads Branch, whatever the scope menu says; the scope
    // remembered for the next item is the menu's, and stays.
    Effect::new(move |_| {
        if state.scope.get() != Scope::Branch && state.files_pending.with(Option::is_none) {
            state.pending_scope.set(Some(Scope::Branch));
        }
    });
    // The step's file is loaded as a tab's is, with no tab.
    {
        let backend = backend.clone();
        Effect::new(move |_| {
            if state.scope.get() != Scope::Branch {
                return;
            }
            let Some(step) = state.shown_step() else {
                return;
            };
            if still_changed(state, &step) && state.begin_load(&step.path) {
                crate::review::load_file(&backend, &step.path);
            }
        });
    }
    let shows = Memo::new(move |_| {
        if state.walkthrough.with(Option::is_some) {
            Shows::Step
        } else if state.walk_run.with(Option::is_some) {
            Shows::Run
        } else {
            Shows::Offer
        }
    });
    dyn_container(
        move || shows.get(),
        move |shows| match shows {
            Shows::Offer => offer(app, state, backend.clone()).into_any(),
            Shows::Run => first_run(app, state, backend.clone()).into_any(),
            Shows::Step => step_page(app, state, backend.clone(), open_file.clone()).into_any(),
        },
    )
    .debug_name("walkthrough")
    .style(|s| s.size_full().min_height(0.0))
}

/// The column at the pane's centre before there is a walkthrough: what
/// it is, the button that writes one with the picked agent, the pickers,
/// and whatever stands in the button's way.
fn offer(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let agent = move || agent_word(choice(app, state).0);
    // How many files Branch changes, once the list is Branch's.
    let count = move || {
        (state.scope.get() == Scope::Branch && state.ready.get())
            .then(|| state.changed_files.with(|f| f.len()))
    };
    let blocked = move || {
        if !has_agent(app) {
            return Some("Needs Claude Code or Codex.".to_string());
        }
        match count() {
            Some(n) if n > walk::WALKTHROUGH_MAX_FILES => Some(format!(
                "Too many files to walk through ({n}). Read them on Code."
            )),
            _ => None,
        }
    };
    let empty = move || count() == Some(0);
    let dirty_branch = move || {
        let mine = state
            .item
            .with(|i| i.as_ref().is_some_and(|i| i.subject.is_none()));
        let dirt = state.dirty.get();
        mine && (dirt.unstaged || dirt.staged)
    };
    let note = move || match state.walk_note.get() {
        Some(WalkNote::Stopped) => Some("Stopped.".to_string()),
        Some(WalkNote::Failed(message)) => Some(message),
        None => None,
    };
    let write_backend = backend.clone();
    let button = action_button(
        move || match state.walk_note.get() {
            Some(WalkNote::Failed(_)) => "Try again".to_string(),
            _ => format!("Write walkthrough with {}", agent()),
        },
        "walkthrough-write",
        true,
        move || blocked().is_none() && count().is_some_and(|n| n > 0),
        move || write(app, state, &write_backend, choice(app, state), false),
    );
    let line = |text: Box<dyn Fn() -> Option<String>>, color: fn() -> floem::peniko::Color| {
        let shown = Memo::new(move |_| text());
        Label::derived(move || shown.get().unwrap_or_default()).style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(color())
                .max_width(460.0)
                .margin_top(8.0)
                .apply_if(shown.get().is_none(), |s| s.hide())
        })
    };
    Container::new(
        Stack::vertical((
            Container::new(sidebar_glyph(SidebarIcon::Agents, theme::fg_subtle)).style(|s| {
                s.size(48.0, 48.0)
                    .border_radius(24.0)
                    .background(theme::canvas_subtle())
                    .items_center()
                    .justify_center()
                    .margin_bottom(14.0)
            }),
            Label::new("Walk through this change").style(|s| {
                s.font_size(theme::TEXT_SECTION_TITLE)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .margin_bottom(6.0)
            }),
            Label::derived(move || {
                format!(
                    "{} reads the branch and takes you through it a step at a time, in the \
                     order it's best read.",
                    agent()
                )
            })
            .style(|s| {
                s.font_size(theme::TEXT_BODY)
                    .color(theme::fg_muted())
                    .max_width(460.0)
                    .margin_bottom(18.0)
            }),
            Stack::horizontal((
                button.style(move |s| s.apply_if(empty(), |s| s.hide())),
                agent_picker(app, state).style(move |s| s.apply_if(empty(), |s| s.hide())),
                effort_picker(app, state).style(move |s| s.apply_if(empty(), |s| s.hide())),
            ))
            .style(|s| s.items_center().gap(8.0)),
            line(
                Box::new(move || empty().then(|| "The branch changes nothing.".to_string())),
                theme::fg_muted,
            ),
            line(Box::new(blocked), theme::fg_muted),
            line(
                Box::new(move || {
                    (dirty_branch() && !empty()).then(|| {
                        "Walks through the commits. Uncommitted changes aren't part of it."
                            .to_string()
                    })
                }),
                theme::fg_subtle,
            ),
            line(Box::new(note), theme::fg_muted).debug_name("walkthrough-note"),
        ))
        .style(|s| s.items_center()),
    )
    .debug_name("walkthrough offer")
    .style(|s| s.size_full().items_center().justify_center().padding(40.0))
}

/// The models of the agents that are there, picking which writes the
/// walkthrough; the pick is the one last sent for the next composer too.
fn agent_picker(app: AppState, state: ReviewState) -> impl IntoView {
    let label = move || {
        let (backend, model, _) = choice(app, state);
        crate::review::threads::model_name(backend.name(), &model)
    };
    crate::review::threads::tinted_menu_button(label, theme::fg, move || {
        let agent = app.agent.get_untracked();
        let (_, current, effort) = Effect::untrack(|| choice(app, state));
        let mut menu = Menu::new();
        for (i, group) in model_groups(&agent).into_iter().enumerate() {
            if i > 0 {
                menu = menu.separator();
            }
            for (backend, model) in group {
                let checked = model == current;
                let effort = nearest_effort(&agent, backend, &model, effort);
                let label = crate::review::threads::model_label(&model);
                menu = menu.item(label, move |item| {
                    let model = model.clone();
                    item.checked(checked).action(move || {
                        state.agent_last.set(Some((backend, model.clone(), effort)))
                    })
                });
            }
        }
        menu
    })
    .debug_name("walkthrough-agent")
}

/// The effort the walkthrough is written at.
fn effort_picker(app: AppState, state: ReviewState) -> impl IntoView {
    let label = move || choice(app, state).2.label().to_string();
    crate::review::threads::tinted_menu_button(label, theme::fg, move || {
        let agent = app.agent.get_untracked();
        let (backend, model, selected) = Effect::untrack(|| choice(app, state));
        let mut menu = Menu::new();
        for effort in perch_agent::Effort::ALL {
            let takes = agent.effort_supported(&model, effort.name());
            let model = model.clone();
            menu = menu.item(effort.label(), move |item| {
                item.checked(effort == selected)
                    .enabled(takes)
                    .action(move || state.agent_last.set(Some((backend, model.clone(), effort))))
            });
        }
        menu
    })
    .debug_name("walkthrough-effort")
}

/// The first walkthrough being written: who is writing it, what it is
/// doing and for how long, Stop, and the box of its calls as they come,
/// drawn with a thread's run's parts.
fn first_run(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let live = Memo::new(move |_| {
        state
            .walk_run
            .with(|run| run.as_ref().map(|r| r.run.clone()))
            .unwrap_or_default()
    });
    let who = move || crate::review::threads::run_agent_name(&live.get());
    let stop_backend = backend.clone();
    let header = crate::review::run_view::run_header_with(
        app,
        live,
        Rc::new(move || stop(state, &stop_backend)),
    );
    Container::new(
        Stack::vertical((
            Stack::horizontal((
                crate::review::threads::author_avatar(
                    app,
                    state,
                    &Author::Agent {
                        backend: String::new(),
                        model: String::new(),
                    },
                    state
                        .walk_run
                        .with_untracked(|run| run.as_ref().map(|r| r.run.clone()))
                        .as_ref(),
                    20.0,
                ),
                Label::derived(move || format!("{} is writing a walkthrough", who())).style(|s| {
                    s.font_size(theme::TEXT_META)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg())
                        .margin_left(8.0)
                }),
            ))
            .style(|s| s.items_center().margin_bottom(4.0)),
            header,
            crate::review::run_view::timeline(
                state,
                move || live.with(|run| run.steps.clone()),
                move || live.with(|run| !run.status.is_terminal()),
            ),
        ))
        .style(|s| s.flex_col().width_full().max_width(680.0).gap(6.0)),
    )
    .debug_name("walkthrough run")
    .scroll()
    .style(|s| s.size_full().padding(32.0).items_center())
}

// ---------------------------------------------------------------------------
// A step
// ---------------------------------------------------------------------------

/// A step: the strip over the summary and the diff, and the pill over
/// both when a push has changed what the walkthrough is about.
fn step_page(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
) -> impl IntoView {
    // The summary is built again for another step, or when a push
    // changes whether it is about the code as it is.
    let summary_key = Memo::new(move |_| {
        let step = state.shown_step();
        let changed = step.as_ref().is_some_and(|s| step_changed(state, s));
        let gone = step.as_ref().is_some_and(|s| !still_changed(state, s));
        (step, changed, gone)
    });
    let diff_key = Memo::new(move |_| {
        let step = state.shown_step();
        let gone = step.as_ref().is_some_and(|s| {
            state.scope.get() == Scope::Branch && state.ready.get() && !still_changed(state, s)
        });
        (
            step.map(|s| s.path),
            gone,
            state.scope.get() == Scope::Branch,
        )
    });
    let diff_backend = backend.clone();
    Stack::vertical((
        strip(app, state, backend.clone()),
        Stack::horizontal((
            dyn_container(
                move || summary_key.get(),
                move |(step, changed, gone)| match step {
                    Some(step) => summary(app, state, step, changed, gone).into_any(),
                    None => Empty::new().into_any(),
                },
            )
            .debug_name("walkthrough summary")
            .style(|s| {
                s.width_pct(theme::WALK_SUMMARY_FRACTION * 100.0)
                    .min_width(theme::WALK_SUMMARY_MIN)
                    .max_width(theme::WALK_SUMMARY_MAX)
                    .flex_shrink(0.0_f32)
                    .height_full()
                    .border_right(1.0)
                    .border_color(theme::border())
                    .background(theme::canvas())
            }),
            dyn_container(
                move || diff_key.get(),
                move |(path, gone, branch)| match path {
                    Some(path) if gone => centered_message(
                        SidebarIcon::Search,
                        || "Nothing to show".to_string(),
                        move || format!("{} is no longer changed by the branch.", name_of(&path)),
                    )
                    .into_any(),
                    Some(_) if branch => crate::review::editor::editor_pane(
                        app,
                        state,
                        diff_backend.clone(),
                        open_file.clone(),
                    )
                    .into_any(),
                    _ => centered_message(
                        SidebarIcon::Search,
                        || "Reading the branch".to_string(),
                        String::new,
                    )
                    .into_any(),
                },
            )
            .debug_name("walkthrough diff")
            .style(|s| {
                s.flex_grow(1.0_f32)
                    .flex_basis(0.0)
                    .min_width(0.0)
                    .height_full()
                    .background(theme::code_bg())
            }),
            pill(app, state, backend),
        ))
        .style(|s| {
            s.flex_grow(1.0_f32)
                .min_height(0.0)
                .width_full()
                .position(floem::style::Position::Relative)
        }),
    ))
    .style(|s| s.size_full().flex_col().min_height(0.0))
}

fn name_of(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/// The strip over a step: on its left, the steps' menu, the way back and
/// on, a dot for each step, and Start over; on its right, the item's notice and the
/// way back from a past review's files, then Code's controls for the file.
/// The menu has a room of its own, as wide whatever the step's file is
/// called, so the arrows after it don't move as the reader steps.
fn strip(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    Stack::horizontal((
        Stack::horizontal((
            Container::new(step_menu(app, state, backend.clone()))
                .debug_name("walkthrough step menu room")
                .style(|s| {
                    s.width(theme::WALK_STEP_MENU_WIDTH)
                        .min_width(0.0)
                        .items_center()
                }),
            arrow(state, false),
            arrow(state, true),
            dots(state).style(|s| s.margin_left(8.0)),
            start_over_button(app, state, backend.clone()).style(|s| s.margin_left(12.0)),
        ))
        .style(|s| {
            s.items_center()
                .gap(2.0)
                .padding_left(10.0)
                .flex_grow(1.0_f32)
                .flex_basis(0.0)
                .min_width(0.0)
                .height_full()
        }),
        Stack::horizontal((
            crate::review::summary::snapshot_banner(app, state, backend.clone())
                .style(|s| s.margin_left(8.0)),
            crate::review::summary::notice(app, state, backend.clone())
                .style(|s| s.margin_horiz(8.0)),
        ))
        .style(|s| s.items_center().min_width(0.0)),
        crate::review::tabs::change_nav(state),
        crate::review::tabs::tiles(app, state, backend),
    ))
    .debug_name("walkthrough strip")
    .style(|s| {
        s.height(theme::TAB_HEIGHT)
            .width_full()
            .flex_shrink(0.0_f32)
            .items_center()
            .background(theme::canvas_subtle())
            .border_bottom(1.0)
            .border_color(theme::border())
    })
}

/// **Start over**: discard the walkthrough and write a new one from
/// scratch with the picked agent. Greyed while a run is under way, or
/// with no agent to write it.
fn start_over_button(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    tip_with(
        action_button(
            || "Start over".to_string(),
            "walkthrough start over",
            false,
            move || has_agent(app) && state.walk_run.with(Option::is_none),
            move || start_over(app, state, &backend),
        ),
        move || {
            format!(
                "Discard this walkthrough and write a new one with {}",
                agent_word(choice(app, state).0)
            )
        },
    )
}

/// `Step 3 of 9 · scan.rs ⌄`, which drops the steps' menu.
fn step_menu(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let label = move || {
        let walk = state.walkthrough.get();
        let step = state.shown_step();
        match (walk, step) {
            (Some(walk), Some(step)) => format!(
                "Step {} of {} \u{00b7} {}",
                walk.index_of(&step.id).map_or(1, |i| i + 1),
                walk.steps.len(),
                name_of(&step.path)
            ),
            _ => String::new(),
        }
    };
    Stack::horizontal((
        Label::derived(label).style(|s| {
            s.font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .selectable(false)
                .pointer_events_none()
                .margin_right(6.0)
                .text_ellipsis()
                .min_width(0.0)
        }),
        sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_subtle).style(|s| {
            s.size(10.0, 10.0)
                .pointer_events_none()
                .flex_shrink(0.0_f32)
        }),
    ))
    .debug_name("walkthrough steps")
    .dropdown(move || steps_menu(app, state, backend.clone()))
    .style(|s| {
        s.items_center()
            .height(28.0)
            .padding_horiz(8.0)
            .min_width(0.0)
            .max_width_full()
            .border_radius(theme::RADIUS)
            .hover(|s| {
                s.background(theme::canvas_hover())
                    .cursor(CursorStyle::Pointer)
            })
    })
}

/// The steps' menu, built fresh on each open: what the walkthrough is, a
/// row for each step, and Write it again.
pub(crate) fn steps_menu(app: AppState, state: ReviewState, backend: Rc<Backend>) -> Menu {
    let Some(walk) = state.walkthrough.get_untracked() else {
        return Menu::new();
    };
    let (on, changed, running) = Effect::untrack(|| {
        (
            state.shown_step().map(|s| s.id),
            stale(state).map(|s| s.changed).unwrap_or_default(),
            state.walk_run.with(Option::is_some),
        )
    });
    let who = crate::review::threads::agent_name(&walk.backend, &walk.model, &walk.effort);
    let written = format!(
        "Written by {who} for {}, {}",
        &walk.head[..walk.head.len().min(7)],
        crate::timefmt::relative(walk.written_at, jiff::Timestamp::now())
    );
    let mut menu = Menu::new()
        .item(written, |item| item.enabled(false))
        .separator();
    for (i, step) in walk.steps.iter().enumerate() {
        let mark = if changed.contains(&step.id) {
            " (changed)"
        } else {
            ""
        };
        let id = step.id.clone();
        let checked = on.as_deref() == Some(step.id.as_str());
        let file = name_of(&step.path);
        menu = menu.item(format!("{}. {}{mark}", i + 1, step.title), move |item| {
            item.detail(file)
                .checked(checked)
                .action(move || state.go_to_step(Some(id.clone())))
        });
    }
    let chosen = Effect::untrack(|| choice(app, state));
    let available = Effect::untrack(|| has_agent(app)) && !running;
    menu.separator().item(
        format!("Write it again with {}", agent_word(chosen.0)),
        move |item| {
            item.enabled(available)
                .action(move || write(app, state, &backend, chosen.clone(), false))
        },
    )
}

/// ‹ or ›, with its key in the tip, greyed at its end.
fn arrow(state: ReviewState, forward: bool) -> impl IntoView {
    let can = move || {
        let walk = state.walkthrough.get();
        let at = state
            .shown_step()
            .and_then(|s| walk.as_ref().and_then(|w| w.index_of(&s.id)));
        match (walk, at) {
            (Some(walk), Some(at)) if forward => at + 1 < walk.steps.len(),
            (Some(_), Some(at)) => at > 0,
            _ => false,
        }
    };
    let glyph = if forward { "\u{203a}" } else { "\u{2039}" };
    let color = move || {
        if can() {
            theme::fg_muted()
        } else {
            theme::fg_muted().with_alpha(0.35)
        }
    };
    tip(
        Container::new(Label::new(glyph).style(move |s| {
            s.font_size(theme::TEXT_SECTION_TITLE)
                .color(color())
                .selectable(false)
                .pointer_events_none()
        }))
        .debug_name(if forward {
            "walkthrough next"
        } else {
            "walkthrough previous"
        })
        .on_event_stop(el::Click, move |_, _| {
            step_by(state, forward);
        })
        .style(move |s| {
            s.size(24.0, 24.0)
                .items_center()
                .justify_center()
                .border_radius(4.0)
                .flex_shrink(0.0_f32)
                .apply_if(can(), |s| {
                    s.hover(|s| s.background(theme::badge_bg()).cursor(CursorStyle::Pointer))
                })
        }),
        if forward {
            "Next step (Ctrl-D)".to_string()
        } else {
            "Previous step (Ctrl-U)".to_string()
        },
    )
}

/// A dot for each step: the one on screen filled with the accent, one a
/// push changed in the notice's colour, the rest hollow; its tip is its
/// step's title, and a click goes there. Past `WALK_MAX_DOTS` steps, a
/// bar as wide as that many dots, filled to where the reader is.
fn dots(state: ReviewState) -> impl IntoView {
    let steps = Memo::new(move |_| {
        state
            .walkthrough
            .with(|w| w.as_ref().map(|w| w.steps.clone()))
            .unwrap_or_default()
    });
    let dot = theme::WALK_DOT;
    let gap = theme::WALK_DOT_GAP;
    dyn_container(
        move || steps.with(|s| s.len() > theme::WALK_MAX_DOTS),
        move |bar| {
            if bar {
                let width = theme::WALK_MAX_DOTS as f64 * (dot + gap) - gap;
                let fraction = move || {
                    let walk = state.walkthrough.get();
                    let at = state
                        .shown_step()
                        .and_then(|s| walk.as_ref().and_then(|w| w.index_of(&s.id)))
                        .unwrap_or(0);
                    let count = steps.with(Vec::len).max(1);
                    (at + 1) as f64 / count as f64
                };
                return Container::new(Empty::new().style(move |s| {
                    s.height_full()
                        .width(width * fraction())
                        .background(theme::accent())
                        .border_radius(dot / 2.0)
                }))
                .debug_name("walkthrough bar")
                .style(move |s| {
                    s.width(width)
                        .height(dot)
                        .border_radius(dot / 2.0)
                        .background(theme::border_muted())
                })
                .into_any();
            }
            dyn_stack(
                move || steps.get(),
                |step| step.id.clone(),
                move |step| {
                    let (id, on_id) = (step.id.clone(), step.id.clone());
                    let changed_id = step.id.clone();
                    let on = move || state.shown_step().is_some_and(|s| s.id == on_id);
                    let changed =
                        move || stale(state).is_some_and(|s| s.changed.contains(&changed_id));
                    tip(
                        Empty::new()
                            .debug_name(format!("walkthrough dot {}", step.id))
                            .on_event_stop(el::Click, move |_, _| {
                                state.go_to_step(Some(id.clone()))
                            })
                            .style(move |s| {
                                let (fill, ring) = if on() {
                                    (Some(theme::accent()), theme::accent())
                                } else if changed() {
                                    (Some(theme::notice_fg()), theme::notice_fg())
                                } else {
                                    (None, theme::fg_subtle())
                                };
                                clickable(s)
                                    .size(dot, dot)
                                    .border_radius(dot / 2.0)
                                    .border(1.0)
                                    .border_color(ring)
                                    .apply_opt(fill, |s, fill| s.background(fill))
                            }),
                        step.title.clone(),
                    )
                },
            )
            .style(move |s| s.items_center().gap(gap))
            .into_any()
        },
    )
    .style(|s| s.items_center().flex_shrink(0.0_f32))
}

/// The step's summary: the notice when its file changed since, the
/// title, the file, the body as Conversation draws an agent's answer,
/// the threads in its hunks, and the way on.
fn summary(
    app: AppState,
    state: ReviewState,
    step: WalkStep,
    changed: bool,
    gone: bool,
) -> impl IntoView {
    let name = name_of(&step.path);
    let notice = if gone {
        Some(format!("{name} is no longer changed by the branch"))
    } else if changed {
        Some(format!("{name} changed since this step was written"))
    } else {
        None
    };
    let notice = match notice {
        Some(text) => Label::new(text)
            .debug_name("walkthrough step notice")
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::notice_fg())
                    .background(theme::notice_bg())
                    .border(1.0)
                    .border_color(theme::notice_border())
                    .border_radius(theme::RADIUS)
                    .padding_horiz(10.0)
                    .padding_vert(6.0)
                    .width_full()
            })
            .into_any(),
        None => Empty::new().into_any(),
    };
    let title = step.title.clone();
    Stack::vertical((
        notice,
        Label::derived(move || title.clone()).style(|s| {
            s.font_size(theme::TEXT_SECTION_TITLE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .width_full()
        }),
        file_row(state, &step),
        Container::new(crate::review::markdown::render_linked(&step.body, state))
            .debug_name("walkthrough body")
            .style(|s| s.width_full().min_width(0.0)),
        discussion_here(app, state, step.clone(), changed),
        next_line(state, &step),
    ))
    .style(|s| {
        s.flex_col()
            .width_full()
            .min_width(0.0)
            .gap(12.0)
            .padding(20.0)
    })
    .scroll()
    .style(|s| s.size_full())
}

/// The step's file as the rail draws it: its status, its path with the
/// directory muted, and its counts. A click opens it on Code.
fn file_row(state: ReviewState, step: &WalkStep) -> impl IntoView {
    let path = step.path.clone();
    let file = state
        .changed_files
        .with_untracked(|files| files.iter().find(|f| f.path == path).cloned());
    let (dir, name) = match path.rfind('/') {
        Some(i) => (path[..=i].to_string(), path[i + 1..].to_string()),
        None => (String::new(), path.clone()),
    };
    let (letter, counts) = match &file {
        Some(f) => (
            f.status.letter().to_string(),
            if f.binary {
                "binary".to_string()
            } else {
                format!("+{} \u{2212}{}", f.additions, f.deletions)
            },
        ),
        None => (String::new(), String::new()),
    };
    let go = path.clone();
    Stack::horizontal((
        Label::new(letter).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg_muted())
                .margin_right(6.0)
                .selectable(false)
        }),
        Label::new(dir).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_subtle())
                .selectable(false)
                .text_ellipsis()
                .min_width(0.0)
        }),
        Label::new(name).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg())
                .selectable(false)
                .flex_shrink(0.0_f32)
        }),
        Label::new(counts).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .margin_left(8.0)
                .selectable(false)
                .flex_shrink(0.0_f32)
        }),
    ))
    .debug_name("walkthrough file")
    .on_event_stop(el::Click, move |_, _| state.go_to_file(&go, None))
    .style(|s| {
        clickable(s)
            .items_center()
            .min_width(0.0)
            .padding_vert(2.0)
            .hover(|s| s.background(theme::canvas_hover()))
    })
}

/// The threads in the step's part of the file, as they are now, findings
/// the filter hides left out: one row each, the face and name of who
/// started it, the first line of what they said, the replies, and
/// Resolved. A click shows Conversation with the thread's card brought
/// into view, and Back comes back to the step. A step a push changed
/// shows its file's whole diff, and so all of the file's threads.
fn discussion_here(
    app: AppState,
    state: ReviewState,
    step: WalkStep,
    whole: bool,
) -> impl IntoView {
    let rows = Memo::new(move |_| {
        let Some(file) = state.file(&step.path) else {
            return Vec::new();
        };
        let hunks = if whole || step.hunks.is_empty() {
            Vec::new()
        } else {
            let all = walk::hunks(&file.buffer, None);
            all.into_iter()
                .filter(|h| step.hunks.contains(&h.number))
                .collect()
        };
        state.comment_threads.with(|threads| {
            threads
                .iter()
                .filter(|t| !t.outdated && state.thread_visible(t))
                .filter(|t| {
                    let Some(anchor) = t.anchor.as_ref().filter(|a| a.path == step.path) else {
                        return false;
                    };
                    if whole || step.hunks.is_empty() {
                        return true;
                    }
                    crate::review::model::card_line(&file, anchor).is_some_and(|line| {
                        hunks.iter().any(|h| (h.first..=h.last).contains(&line))
                    })
                })
                .cloned()
                .collect::<Vec<CommentThread>>()
        })
    });
    dyn_container(
        move || rows.get(),
        move |threads| {
            if threads.is_empty() {
                return Empty::new().into_any();
            }
            Stack::vertical((
                Label::new("Discussion here").style(|s| {
                    s.font_size(theme::TEXT_SECTION)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg_muted())
                        .margin_bottom(4.0)
                        .selectable(false)
                }),
                Stack::vertical_from_iter(
                    threads
                        .into_iter()
                        .map(|thread| discussion_row(app, state, thread)),
                )
                .style(|s| s.flex_col().width_full()),
            ))
            .debug_name("walkthrough discussion")
            .style(|s| s.flex_col().width_full().margin_top(8.0))
            .into_any()
        },
    )
    .style(|s| s.width_full())
}

fn discussion_row(app: AppState, state: ReviewState, thread: CommentThread) -> impl IntoView {
    let Some(first) = thread.messages.first().cloned() else {
        return Empty::new().into_any();
    };
    let name = crate::review::threads::author_name(app, &first.author, first.run.as_ref())
        .text()
        .to_string();
    let line = first
        .body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .to_string();
    let replies = thread.messages.len().saturating_sub(1);
    let meta = {
        let mut parts = Vec::new();
        if replies > 0 {
            parts.push(crate::review::timeline::count_of(
                replies, "reply", "replies",
            ));
        }
        if thread.resolved {
            parts.push("Resolved".to_string());
        }
        parts.join(" \u{00b7} ")
    };
    let id = thread.id.clone();
    Stack::horizontal((
        crate::review::threads::author_avatar(app, state, &first.author, first.run.as_ref(), 18.0)
            .style(|s| s.flex_shrink(0.0_f32)),
        Label::new(name).style(|s| {
            s.font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .margin_left(6.0)
                .selectable(false)
                .flex_shrink(0.0_f32)
        }),
        Label::new(line).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .margin_left(6.0)
                .selectable(false)
                .text_ellipsis()
                .min_width(0.0)
                .flex_grow(1.0_f32)
        }),
        Label::new(meta).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_subtle())
                .margin_left(6.0)
                .selectable(false)
                .flex_shrink(0.0_f32)
        }),
    ))
    .debug_name(format!("walkthrough thread {}", thread.id))
    .on_event_stop(el::Click, move |_, _| {
        state.show_tab(ItemTab::Conversation);
        state
            .pending_focus_card
            .set(Some(CardId::Thread(id.clone())));
    })
    .style(|s| {
        clickable(s)
            .items_center()
            .width_full()
            .height(30.0)
            .padding_horiz(6.0)
            .border_radius(theme::RADIUS)
            .hover(|s| s.background(theme::canvas_hover()))
    })
    .into_any()
}

/// `Next: <title> ›`, or the end.
fn next_line(state: ReviewState, step: &WalkStep) -> impl IntoView {
    let next = state.walkthrough.with_untracked(|walk| {
        let walk = walk.as_ref()?;
        let at = walk.index_of(&step.id)?;
        walk.steps.get(at + 1).cloned()
    });
    match next {
        Some(next) => {
            let id = next.id.clone();
            Label::new(format!("Next: {} \u{203a}", next.title))
                .debug_name("walkthrough next line")
                .on_event_stop(el::Click, move |_, _| state.go_to_step(Some(id.clone())))
                .style(|s| {
                    clickable(s)
                        .font_size(theme::TEXT_META)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::accent())
                        .margin_top(12.0)
                        .selectable(false)
                })
                .into_any()
        }
        None => Label::new("End of the walkthrough.")
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_subtle())
                    .margin_top(12.0)
                    .selectable(false)
            })
            .into_any(),
    }
}

// ---------------------------------------------------------------------------
// When the code moves on
// ---------------------------------------------------------------------------

/// The pill over a step: how many steps a push changed and how many files
/// it made new, with Rewrite; a Rewrite or a Write it again while it
/// runs, with Stop; and why the last of those left nothing, until the
/// next press. Not while the item's own pill is up: the checkout moves
/// first, and then the walkthrough says what that changed.
fn pill(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    #[derive(Clone, PartialEq)]
    enum Says {
        Running(String),
        Stale(String),
        Note(String, bool),
    }
    let says = Memo::new(move |_| {
        if crate::review::item_pill_up(state) {
            return None;
        }
        let stale = stale(state).filter(|s| !s.is_empty());
        if let Some(run) = state.walk_run.get() {
            return Some(Says::Running(match run.rewriting {
                Some(1) => "Rewriting 1 step\u{2026}".to_string(),
                Some(n) => format!("Rewriting {n} steps\u{2026}"),
                None => "Writing the walkthrough again\u{2026}".to_string(),
            }));
        }
        if let Some(note) = state.walk_note.get() {
            let why = match note {
                WalkNote::Stopped => "Stopped.".to_string(),
                WalkNote::Failed(message) => message,
            };
            return Some(match &stale {
                Some(stale) => Says::Note(format!("{why} {}", stale.message()), true),
                None => Says::Note(why, false),
            });
        }
        stale.map(|stale| Says::Stale(stale.message()))
    });
    let label = move || match says.get() {
        Some(Says::Running(text) | Says::Stale(text) | Says::Note(text, _)) => text,
        None => String::new(),
    };
    let button = move || match says.get() {
        Some(Says::Running(_)) => "Stop".to_string(),
        Some(Says::Stale(_) | Says::Note(_, true)) => "Rewrite".to_string(),
        Some(Says::Note(_, false)) | None => "Dismiss".to_string(),
    };
    crate::ui::widgets::news_pill_with(
        label,
        button,
        move || says.with(Option::is_some),
        move || match says.get_untracked() {
            Some(Says::Running(_)) => stop(state, &backend),
            Some(Says::Stale(_) | Says::Note(_, true)) => {
                let Some(walk) = state.walkthrough.get_untracked() else {
                    return;
                };
                let chosen = rewrite_choice(app, state, &walk);
                write(app, state, &backend, chosen, true);
            }
            Some(Says::Note(_, false)) => state.walk_note.set(None),
            None => {}
        },
    )
    .debug_name("walkthrough pill")
}

#[cfg(test)]
mod tests {
    use super::*;

    use floem::headless::{HeadlessHarness, TestRoot};
    use perch_core::{Item, ItemCheckout};
    use perch_git::ChangedFile;

    use crate::backend::Command;
    use crate::review::doc::DocRow;
    use crate::review::header::tests::{named, rect};

    /// `n` lines numbered from `from`.
    fn context(from: usize, n: usize) -> String {
        (from..from + n).map(|i| format!("line {i}\n")).collect()
    }

    /// A base and head with a line rewritten after each of `gaps` but the
    /// last, as the walkthrough's pure tests make them.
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

    fn changed(path: &str) -> ChangedFile {
        ChangedFile {
            path: path.into(),
            old_path: None,
            status: perch_git::ChangeStatus::Modified,
            additions: 3,
            deletions: 3,
            binary: false,
            head_blob: Some(format!("h-{path}")),
            base_blob: Some(format!("b-{path}")),
        }
    }

    fn step(id: &str, title: &str, path: &str, hunks: &[usize], body: &str) -> WalkStep {
        WalkStep {
            id: id.into(),
            title: title.into(),
            path: path.into(),
            hunks: hunks.to_vec(),
            body: body.into(),
        }
    }

    /// Three steps over two files: the store's first and last hunks, the
    /// scan's one, and the store's middle hunk.
    fn walkthrough(files: &[ChangedFile]) -> Walkthrough {
        Walkthrough {
            item_id: "pr".into(),
            base: "base000000".into(),
            head: "head000000".into(),
            backend: "claude-code".into(),
            model: "sonnet".into(),
            effort: "medium".into(),
            written_at: "2026-10-26T09:00:00Z".parse().unwrap(),
            files: walk::record(files),
            steps: vec![
                step(
                    "s1",
                    "The store remembers a root",
                    "src/store.rs",
                    &[1, 3],
                    "It keeps the root, at `src/store.rs:31`, and drops it at `src/scan.rs:31`.",
                ),
                step(
                    "s2",
                    "The scan skips it",
                    "src/scan.rs",
                    &[1],
                    "The scan reads it.",
                ),
                step(
                    "s3",
                    "The store forgets it",
                    "src/store.rs",
                    &[2],
                    "The middle of the store.",
                ),
            ],
        }
    }

    struct Window {
        harness: HeadlessHarness,
        app: AppState,
        state: ReviewState,
        commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
    }

    impl Window {
        fn redraw(&mut self) {
            self.harness.rebuild();
            self.harness.paint();
        }

        fn has(&self, name: &str) -> bool {
            named(self.harness.root_id(), name).is_some()
        }

        fn click(&mut self, name: &str) {
            let id =
                named(self.harness.root_id(), name).unwrap_or_else(|| panic!("{name} is there"));
            let center = id.get_visual_rect_no_clip().center();
            self.harness.click(center.x, center.y);
            self.redraw();
        }

        fn key(&mut self, code: Code, key: &str, modifiers: Modifiers) {
            self.harness
                .dispatch_event(floem::event::Event::Key(KeyboardEvent {
                    state: KeyState::Down,
                    key: Key::Character(key.into()),
                    code,
                    location: Default::default(),
                    modifiers,
                    repeat: false,
                    is_composing: false,
                }));
            self.redraw();
        }

        fn commands(&mut self) -> Vec<Command> {
            std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
        }

        fn on(&self) -> Option<String> {
            self.state.shown_step().map(|s| s.id)
        }

        /// The head side's document of the diff on screen.
        fn doc(&self) -> Arc<crate::review::doc::Doc> {
            self.state
                .docs
                .with_untracked(|d| d.as_ref().map(|d| d.layout.head().doc.get_untracked()))
                .expect("the diff has an editor")
        }
    }

    /// The whole window, on an open pull request's Walkthrough, with the
    /// store's and the scan's files loaded under Branch and `walk` as its
    /// walkthrough.
    fn window(walk: Option<Walkthrough>, tab: ItemTab) -> Window {
        let app = AppState::new();
        app.agent.set(perch_core::AgentConfig {
            models: vec!["sonnet".into()],
            model: "sonnet".into(),
            ..perch_core::AgentConfig::default()
        });
        let state = ReviewState::new();
        let now = "2026-10-26T12:00:00Z".parse().unwrap();
        let mut item = Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.id = "pr".into();
        item.checkout = Some(ItemCheckout {
            branch: "perch/pr-812".into(),
            base_ref: "main".into(),
            head_sha: "head000000".into(),
            path: "/tmp/slatedb__slatedb__perch-pr-812".into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        app.items.set(vec![item.clone()]);
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.set_phase(crate::review::model::Phase::Ready);
        state.composer_autofocus.set(false);
        state.code_seen.set(true);

        let files = vec![changed("src/scan.rs"), changed("src/store.rs")];
        state.set_changed_files(Arc::new(files.clone()));
        for (path, (base, head)) in [
            ("src/store.rs", changes(&[30, 30, 30, 30])),
            ("src/scan.rs", changes(&[30, 30])),
        ] {
            let file = crate::backend::build_loaded_file(
                path.into(),
                head,
                base,
                Some(perch_git::ChangeStatus::Modified),
                false,
                Scope::Branch,
                format!("h-{path}"),
            );
            state.finish_load(path, Arc::new(file));
        }
        state.walkthrough.set(walk.map(Arc::new));
        state.tab.set(tab);

        let (backend, commands) = Backend::recording();
        let root = TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        Window {
            harness,
            app,
            state,
            commands,
        }
    }

    fn walking() -> Window {
        let files = vec![changed("src/scan.rs"), changed("src/store.rs")];
        window(Some(walkthrough(&files)), ItemTab::Walkthrough)
    }

    // The switch.

    #[test]
    fn the_switch_reads_conversation_walkthrough_code_in_order() {
        let w = walking();
        let x = |name: &str| {
            named(w.harness.root_id(), name)
                .unwrap_or_else(|| panic!("{name} is there"))
                .get_visual_rect_no_clip()
                .x0
        };
        assert!(x("Conversation pill") < x("Walkthrough pill"));
        assert!(x("Walkthrough pill") < x("Code pill"));
    }

    #[test]
    fn walkthrough_is_not_offered_without_a_checkout() {
        let (harness, _, _) = crate::review::header::tests::issue_harness();
        let switch = named(harness.root_id(), "item switch").expect("the switch is built");
        assert!(
            switch.get_visual_rect_no_clip().is_zero_area(),
            "an issue with no checkout has no switch"
        );
    }

    #[test]
    fn cmd_1_and_2_still_go_to_conversation_and_code() {
        let mut w = walking();
        w.key(Code::Digit2, "2", crate::ui::OS_MOD);
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Code);
        w.key(Code::Digit1, "1", crate::ui::OS_MOD);
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Conversation);
    }

    #[test]
    fn an_item_comes_back_on_walkthrough_at_its_step() {
        let mut w = walking();
        w.state.go_to_step(Some("s2".into()));
        w.redraw();
        // Another item opens, and this one comes back.
        w.state.begin("Reading the pull request");
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Conversation);
        let item = w.app.items.get_untracked()[0].clone();
        w.state.item.set(Some(Arc::new(item)));
        w.state.restore_pane();
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Walkthrough);
        assert_eq!(w.state.walk_step.get_untracked().as_deref(), Some("s2"));
    }

    // Before there is one.

    #[test]
    fn the_offer_names_the_picked_agent_and_writes_with_it() {
        let mut w = window(None, ItemTab::Walkthrough);
        assert!(w.has("Write walkthrough with Claude"));
        assert!(w.has("Claude reads the branch and takes you through it"));
        w.commands();
        w.click("walkthrough-write");
        let sent = w.commands();
        assert!(
            sent.iter().any(|c| matches!(
                c,
                Command::WriteWalkthrough { item_id, choice, rewrite: false }
                    if item_id == "pr" && choice.1 == "sonnet"
            )),
            "{sent:?}"
        );
        assert!(w.app.walk_started.with_untracked(|s| s.contains("pr")));
        assert!(w.has("walkthrough run"), "the run shows at once");
    }

    #[test]
    fn with_no_agent_or_too_many_files_the_button_says_why_and_does_nothing() {
        let mut w = window(None, ItemTab::Walkthrough);
        w.app.agent.update(|agent| agent.models.clear());
        w.redraw();
        assert!(w.has("Needs Claude Code or Codex."));
        w.commands();
        w.click("walkthrough-write");
        assert!(w.commands().is_empty());

        let mut w = window(None, ItemTab::Walkthrough);
        let many: Vec<ChangedFile> = (0..=walk::WALKTHROUGH_MAX_FILES)
            .map(|i| changed(&format!("src/f{i}.rs")))
            .collect();
        w.state.set_changed_files(Arc::new(many));
        w.redraw();
        assert!(w.has("Too many files to walk through (151). Read them on Code."));
        w.commands();
        w.click("walkthrough-write");
        assert!(w.commands().is_empty());
    }

    #[test]
    fn an_empty_branch_has_no_button_and_a_dirty_one_says_what_is_left_out() {
        let mut w = window(None, ItemTab::Walkthrough);
        w.state.set_changed_files(Arc::new(Vec::new()));
        w.redraw();
        assert!(w.has("The branch changes nothing."));
        let button = named(w.harness.root_id(), "walkthrough-write").unwrap();
        assert!(button.get_visual_rect_no_clip().is_zero_area());

        let mut w = window(None, ItemTab::Walkthrough);
        w.state.dirty.set(perch_git::Dirt {
            unstaged: true,
            staged: false,
        });
        w.redraw();
        assert!(w.has("Walks through the commits. Uncommitted changes aren't part of it."));
    }

    // The run.

    fn progress(steps: &[&str]) -> Event {
        let mut run = walk::Progress::new("claude-code", "sonnet", "medium");
        run.apply(&perch_agent::RunEvent::Started {
            session_id: "s".into(),
            model: "sonnet".into(),
        });
        for (i, summary) in steps.iter().enumerate() {
            run.apply(&perch_agent::RunEvent::ToolCall {
                id: format!("t{i}"),
                name: "Read".into(),
                summary: summary.to_string(),
                parent_id: None,
            });
        }
        Event::WalkthroughProgress {
            item_id: "pr".into(),
            run: Box::new(run.run),
            rewriting: None,
        }
    }

    #[test]
    fn progress_draws_what_the_run_is_doing_and_stop_stops_it() {
        let mut w = window(None, ItemTab::Walkthrough);
        w.click("walkthrough-write");
        w.app
            .apply_with_review(progress(&["Read perch-git/src/scan.rs"]), w.state);
        w.redraw();
        assert!(w.has("Reading"));
        assert!(w.has("perch-git/src/scan.rs"));
        w.commands();
        w.click("run-stop");
        assert!(w
            .commands()
            .iter()
            .any(|c| matches!(c, Command::StopWalkthrough { item_id } if item_id == "pr")));
        w.app.apply_with_review(
            Event::WalkthroughStopped {
                item_id: "pr".into(),
            },
            w.state,
        );
        w.redraw();
        assert!(w.has("Stopped."));
        assert!(w.has("Write walkthrough with Claude"));
    }

    #[test]
    fn start_over_discards_the_walkthrough_and_writes_one_from_scratch() {
        let mut w = walking();
        w.state.go_to_step(Some("s2".into()));
        w.redraw();
        w.commands();
        w.click("walkthrough start over");
        let sent = w.commands();
        let discard = sent
            .iter()
            .position(|c| matches!(c, Command::DiscardWalkthrough { item_id } if item_id == "pr"));
        let write = sent.iter().position(|c| {
            matches!(
                c,
                Command::WriteWalkthrough { item_id, rewrite: false, choice }
                    if item_id == "pr" && choice.1 == "sonnet"
            )
        });
        assert!(
            matches!((discard, write), (Some(d), Some(w)) if d < w),
            "discarded, then written: {sent:?}"
        );
        assert_eq!(
            w.state.walkthrough.get_untracked(),
            None,
            "the old one is gone"
        );
        assert_eq!(w.state.walk_step.get_untracked(), None);
        assert!(w.has("walkthrough run"), "the pane shows the run");

        // Stopped, there is nothing to go back to: the offer.
        w.app.apply_with_review(
            Event::WalkthroughStopped {
                item_id: "pr".into(),
            },
            w.state,
        );
        w.redraw();
        assert!(w.has("Stopped."));
        assert!(w.has("Write walkthrough with Claude"));
        assert_eq!(w.state.walkthrough.get_untracked(), None);
    }

    #[test]
    fn start_over_does_nothing_while_a_run_is_under_way() {
        let mut w = walking();
        w.state.walk_run.set(Some(WalkRun {
            run: Default::default(),
            rewriting: Some(1),
        }));
        w.redraw();
        w.commands();
        w.click("walkthrough start over");
        assert!(w.commands().is_empty());
        assert!(w.state.walkthrough.get_untracked().is_some());
    }

    #[test]
    fn a_failure_offers_try_again_and_keeps_an_old_walkthrough() {
        let mut w = window(None, ItemTab::Walkthrough);
        w.click("walkthrough-write");
        w.app.apply_with_review(
            Event::WalkthroughFailed {
                item_id: "pr".into(),
                message: "Claude's answer wasn't a walkthrough.".into(),
            },
            w.state,
        );
        w.redraw();
        assert!(w.has("Claude's answer wasn't a walkthrough."));
        assert!(w.has("Try again"));

        let mut w = walking();
        let old = w.state.walkthrough.get_untracked();
        let menu = steps_menu(w.app, w.state, Rc::new(Backend::detached()));
        assert!(menu
            .outline()
            .contains(&"Write it again with Claude".to_string()));
        w.state.walk_run.set(Some(WalkRun {
            run: Default::default(),
            rewriting: None,
        }));
        w.app.apply_with_review(
            Event::WalkthroughFailed {
                item_id: "pr".into(),
                message: "Claude found nothing to walk through.".into(),
            },
            w.state,
        );
        w.redraw();
        assert_eq!(
            w.state.walkthrough.get_untracked(),
            old,
            "the old one stays"
        );
        assert!(
            w.has("Claude found nothing to walk through."),
            "the pill says why"
        );
    }

    #[test]
    fn a_walkthrough_landing_away_from_it_toasts_and_the_toast_opens_step_one() {
        let mut w = window(None, ItemTab::Walkthrough);
        w.click("walkthrough-write");
        w.state.show_tab(ItemTab::Conversation);
        w.redraw();
        let files = vec![changed("src/scan.rs"), changed("src/store.rs")];
        w.app.apply_with_review(
            Event::WalkthroughWritten {
                item_id: "pr".into(),
                walkthrough: Arc::new(walkthrough(&files)),
            },
            w.state,
        );
        w.redraw();
        let toast = w.app.current_toast().expect("a toast");
        assert!(
            matches!(
                &toast.kind,
                crate::state::ToastKind::Message { text, open: Some(ToastOpen::Walkthrough { item_id }), .. }
                    if text.starts_with("Walkthrough ready for") && item_id == "pr"
            ),
            "{toast:?}"
        );
        assert!(!w.app.walk_started.with_untracked(|s| s.contains("pr")));
        w.click("toast");
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Walkthrough);
        assert_eq!(w.on().as_deref(), Some("s1"));
    }

    #[test]
    fn a_walkthrough_landing_on_walkthrough_shows_step_one_and_says_nothing() {
        let mut w = window(None, ItemTab::Walkthrough);
        w.click("walkthrough-write");
        let files = vec![changed("src/scan.rs"), changed("src/store.rs")];
        w.app.apply_with_review(
            Event::WalkthroughWritten {
                item_id: "pr".into(),
                walkthrough: Arc::new(walkthrough(&files)),
            },
            w.state,
        );
        w.redraw();
        assert!(w.app.current_toast().is_none());
        assert!(w.has("Step 1 of 3 \u{00b7} store.rs"));
    }

    // A step.

    #[test]
    fn the_strip_says_where_the_reader_is_and_the_dots_go() {
        let mut w = walking();
        assert!(w.has("Step 1 of 3 \u{00b7} store.rs"));
        assert!(w.has("walkthrough dot s3"));
        w.click("walkthrough dot s2");
        assert_eq!(w.on().as_deref(), Some("s2"));
        assert!(w.has("Step 2 of 3 \u{00b7} scan.rs"));
        w.click("walkthrough next");
        assert_eq!(w.on().as_deref(), Some("s3"));
        w.click("walkthrough previous");
        assert_eq!(w.on().as_deref(), Some("s2"));
    }

    #[test]
    fn the_arrows_stay_put_from_step_to_step_and_a_long_name_is_cut_short() {
        let files = vec![changed("src/scan.rs"), changed("src/store.rs")];
        let mut walk = walkthrough(&files);
        walk.steps[2].path =
            "src/a_file_whose_name_runs_well_past_the_room_the_strip_keeps.rs".into();
        let mut w = window(Some(walk), ItemTab::Walkthrough);
        let mut arrows = Vec::new();
        for on in ["s1", "s2", "s3"] {
            assert_eq!(w.on().as_deref(), Some(on));
            let room = rect(&w.harness, "walkthrough step menu room");
            let menu = rect(&w.harness, "walkthrough steps");
            let previous = rect(&w.harness, "walkthrough previous");
            assert!(menu.x1 <= room.x1 + 0.5, "{on}: {menu:?} past {room:?}");
            assert!(room.x1 <= previous.x0, "{on}: {room:?} over {previous:?}");
            if on == "s3" {
                assert!(menu.x1 >= room.x1 - 0.5, "the long name fills the room");
            }
            arrows.push((previous.x0, rect(&w.harness, "walkthrough next").x0));
            w.click("walkthrough next");
        }
        assert!(arrows.windows(2).all(|a| a[0] == a[1]), "{arrows:?}");
    }

    #[test]
    fn the_menu_lists_the_steps_and_who_wrote_them_and_goes() {
        let w = walking();
        let menu = steps_menu(w.app, w.state, Rc::new(Backend::detached()));
        let outline = menu.outline();
        assert!(
            outline[0].starts_with("(Written by Claude") && outline[0].contains("for head000"),
            "{outline:?}"
        );
        assert!(outline.contains(&"✓ 1. The store remembers a root".to_string()));
        assert!(outline.contains(&"2. The scan skips it".to_string()));
        menu.choose("2. The scan skips it");
        assert_eq!(w.on().as_deref(), Some("s2"));
    }

    #[test]
    fn past_twenty_four_steps_a_bar_stands_for_the_dots() {
        let files = vec![changed("src/scan.rs"), changed("src/store.rs")];
        let mut walk = walkthrough(&files);
        walk.steps = (1..=30)
            .map(|i| step(&format!("s{i}"), "A step", "src/scan.rs", &[1], ""))
            .collect();
        let w = window(Some(walk), ItemTab::Walkthrough);
        assert!(w.has("walkthrough bar"));
        assert!(!w.has("walkthrough dot"));
    }

    #[test]
    fn the_summary_draws_the_body_with_its_code_linked() {
        let w = walking();
        assert!(w.has("The store remembers a root"));
        assert!(w.has("walkthrough body"));
        assert!(w.has("Next: The scan skips it"));
    }

    #[test]
    fn the_diff_shows_the_steps_hunks_and_show_whole_the_rest() {
        let mut w = walking();
        let doc = w.doc();
        assert!(doc.text.contains("new 0") && doc.text.contains("new 2"));
        assert!(!doc.text.contains("new 1"), "the middle hunk is step 3's");
        assert!(doc.rows.iter().any(|r| matches!(r, DocRow::Hidden { .. })));
        assert!(w.has("2 changes in step 3") || w.has("1 change in step 3"));

        w.state.walk_whole.set(true);
        w.redraw();
        assert!(w.doc().text.contains("new 1"), "Show whole shows the rest");

        // Go goes to the step that has the hunk.
        w.state.walk_whole.set(false);
        w.redraw();
        w.click("hidden go");
        assert_eq!(w.on().as_deref(), Some("s3"));
        assert!(
            !w.state.walk_whole.get_untracked(),
            "Show whole was the step's"
        );
    }

    #[test]
    fn walkthrough_leaves_codes_tabs_and_active_file_as_they_were() {
        let mut w = walking();
        assert!(w.state.tabs.with_untracked(|t| t.is_empty()));
        assert_eq!(w.state.active.get_untracked(), None);
        w.state.go_to_step(Some("s2".into()));
        w.redraw();
        assert!(w.state.tabs.with_untracked(|t| t.is_empty()));
        assert_eq!(w.state.active.get_untracked(), None);
        assert_eq!(w.state.shown_path().as_deref(), Some("src/scan.rs"));
    }

    // Keys.

    #[test]
    fn ctrl_d_and_ctrl_u_step_and_do_nothing_at_the_ends() {
        let mut w = walking();
        w.key(Code::KeyU, "u", Modifiers::CONTROL);
        assert_eq!(w.on().as_deref(), Some("s1"), "nothing before the first");
        w.key(Code::KeyD, "d", Modifiers::CONTROL);
        assert_eq!(w.on().as_deref(), Some("s2"));
        w.key(Code::KeyD, "d", Modifiers::CONTROL);
        w.key(Code::KeyD, "d", Modifiers::CONTROL);
        assert_eq!(w.on().as_deref(), Some("s3"), "nothing after the last");
        w.key(Code::KeyU, "u", Modifiers::CONTROL);
        assert_eq!(w.on().as_deref(), Some("s2"));
    }

    #[test]
    fn a_box_being_typed_in_keeps_ctrl_d() {
        let mut w = walking();
        w.state.composer_focused.set(true);
        w.key(Code::KeyD, "d", Modifiers::CONTROL);
        assert_eq!(w.state.walk_step.get_untracked(), None);
    }

    #[test]
    fn a_step_goes_dark_with_the_system() {
        let mut w = walking();
        let left = crate::theme::dark_check::light_left(&mut w.harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    #[test]
    fn ctrl_d_moves_nothing_off_walkthrough() {
        let mut w = walking();
        w.state.show_tab(ItemTab::Code);
        w.redraw();
        w.key(Code::KeyD, "d", Modifiers::CONTROL);
        assert_eq!(w.state.walk_step.get_untracked(), None);
        w.state.show_tab(ItemTab::Conversation);
        w.redraw();
        w.key(Code::KeyD, "d", Modifiers::CONTROL);
        assert_eq!(w.state.walk_step.get_untracked(), None);
    }

    // Links.

    #[test]
    fn a_line_the_step_shows_stays_and_flashes_and_one_elsewhere_goes_to_code() {
        let mut w = walking();
        // Line 31 of the store, zero based 30: the first change.
        w.state.go_to_file("src/store.rs", Some((30, 0)));
        w.redraw();
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Walkthrough);
        assert_eq!(w.state.flash_line.get_untracked(), Some(30));

        // The middle hunk is step 3's.
        w.state.go_to_file("src/store.rs", Some((61, 0)));
        w.redraw();
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Code);
        assert_eq!(
            w.state.active.get_untracked().as_deref(),
            Some("src/store.rs")
        );

        // Back comes back to the step.
        w.key(Code::BracketLeft, "[", crate::ui::OS_MOD);
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Walkthrough);
        assert_eq!(w.on().as_deref(), Some("s1"));
    }

    // Comments.

    fn thread(id: &str, line: u32) -> CommentThread {
        let now: jiff::Timestamp = "2026-10-26T10:00:00Z".parse().unwrap();
        CommentThread {
            id: id.into(),
            worktree_id: "pr".into(),
            origin: perch_core::ThreadOrigin::Remote,
            remote: Some(perch_core::RemoteThread {
                id: perch_core::RemoteId::new("gh:rc:1"),
                root_comment_id: perch_core::RemoteId::new("gh:rc:1"),
                reply_handle: None,
                remote_state: None,
            }),
            anchor: Some(perch_core::Anchor {
                path: "src/store.rs".into(),
                start_line: line,
                line,
                side: perch_core::Side::Right,
                commit_sha: "head000000".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: now,
            messages: vec![perch_core::CommentMessage {
                id: format!("{id}-1"),
                thread_id: id.into(),
                origin: perch_core::ThreadOrigin::Remote,
                author: Author::RemoteUser("alice".into()),
                body: format!("A word about line {line}."),
                created_at: now,
                run: None,
                remote_id: Some(perch_core::RemoteId::new("gh:rc:1")),
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        }
    }

    #[test]
    fn a_thread_in_the_steps_hunks_is_listed_and_opens_conversation() {
        let mut w = walking();
        w.state.comment_threads.set(Arc::new(vec![
            thread("gh-1", 31),
            // In the middle hunk, step 3's.
            thread("gh-2", 62),
        ]));
        w.redraw();
        assert!(w.has("walkthrough thread gh-1"));
        assert!(!w.has("walkthrough thread gh-2"));
        w.click("walkthrough thread gh-1");
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Conversation);
        // Conversation takes the card to bring into view as it is built.
        let card = Some(CardId::Thread("gh-1".into()));
        assert!(
            w.state.pending_focus_card.get_untracked() == card
                || w.state.focus_card.get_untracked() == card
        );
        w.key(Code::BracketLeft, "[", crate::ui::OS_MOD);
        assert_eq!(w.state.tab.get_untracked(), ItemTab::Walkthrough);
    }

    // The scope.

    #[test]
    fn showing_walkthrough_on_another_scope_asks_for_branch() {
        let mut w = walking();
        w.state.show_tab(ItemTab::Conversation);
        w.redraw();
        w.state.scope.set(Scope::Uncommitted);
        w.commands();
        w.state.show_tab(ItemTab::Walkthrough);
        w.redraw();
        assert!(w.commands().iter().any(|c| matches!(
            c,
            Command::SetScope {
                scope: Scope::Branch,
                ..
            }
        )));
        assert!(
            !w.commands()
                .iter()
                .any(|c| matches!(c, Command::SetMeta { .. })),
            "the remembered scope is the menu's"
        );
    }

    // When the code moves on.

    #[test]
    fn a_push_brings_the_pill_and_a_changed_step_shows_the_whole_diff() {
        let mut w = walking();
        assert!(!w.has("Rewrite"));
        let mut store = changed("src/store.rs");
        store.head_blob = Some("pushed".into());
        let mut files = vec![changed("src/scan.rs"), store, changed("src/new.rs")];
        files.sort_by(|a, b| a.path.cmp(&b.path));
        w.state.set_changed_files(Arc::new(files));
        w.redraw();
        assert!(w.has("2 steps changed and 1 file is new"));
        assert!(w.has("store.rs changed since this step was written"));
        assert!(
            w.doc().text.contains("new 1"),
            "the whole diff as it is now"
        );
        assert!(w.has("walkthrough dot s3"));

        // Not while the item's own pill is up.
        w.state.upstream_changed.set(true);
        w.redraw();
        let pill = named(w.harness.root_id(), "walkthrough pill").unwrap();
        assert!(pill.get_visual_rect_no_clip().is_zero_area());
        w.state.upstream_changed.set(false);
        w.redraw();

        w.commands();
        w.click("walkthrough pill");
        let sent = w.commands();
        assert!(
            sent.iter().any(|c| matches!(
                c,
                Command::WriteWalkthrough { rewrite: true, choice, .. } if choice.1 == "sonnet"
            )),
            "{sent:?}"
        );
        assert!(w.has("Rewriting 2 steps"));
    }

    #[test]
    fn a_rewrite_landing_keeps_the_reader_on_their_step() {
        let mut w = walking();
        w.state.go_to_step(Some("s2".into()));
        w.state.walk_run.set(Some(WalkRun {
            run: Default::default(),
            rewriting: Some(1),
        }));
        let files = vec![changed("src/scan.rs"), changed("src/store.rs")];
        let mut new = walkthrough(&files);
        new.steps[0].id = "s4".into();
        w.app.apply_with_review(
            Event::WalkthroughWritten {
                item_id: "pr".into(),
                walkthrough: Arc::new(new),
            },
            w.state,
        );
        w.redraw();
        assert_eq!(w.on().as_deref(), Some("s2"));
        assert_eq!(w.state.walk_run.get_untracked(), None);
    }
}
