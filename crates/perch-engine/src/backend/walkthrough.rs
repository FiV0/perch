//! Writing a walkthrough: the run, kept by item so Stop can reach it, its
//! progress sent as it goes, and its answer checked and kept.
//!
//! The run is Write with Claude's kind: Ask's rules, in the item's
//! worktree, and not in the run registry. Nothing about it is kept once
//! it ends but the walkthrough, and that only when the check passes.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use perch_git::Checkout;
use perch_github::Walkthrough;

use super::{Ctx, Event, MAX_FILE_BYTES};
use crate::walkthrough::{self as walk, ListedFile, Progress};

/// A walkthrough run under way, by item: the run, for Stop, and where it
/// has got to, for a window that opens the item while it goes.
struct Live {
    run: Arc<perch_agent::Run>,
    progress: perch_github::RunRecord,
    rewriting: Option<usize>,
}

static LIVE: LazyLock<Mutex<HashMap<String, Live>>> = LazyLock::new(Default::default);

/// Stop the item's walkthrough run, if it has one.
pub(super) fn stop(item_id: &str) {
    let run = LIVE
        .lock()
        .ok()
        .and_then(|live| live.get(item_id).map(|l| l.run.clone()));
    if let Some(run) = run {
        run.cancel();
    }
}

/// Forget the item's walkthrough, and tell the windows showing it that
/// it has none. A run under way goes on, and keeps what it writes.
pub(super) fn discard(ctx: &Ctx, item_id: &str) {
    if let Some(Err(e)) = ctx.with_cache(|c| c.delete_walkthrough(item_id)) {
        tracing::warn!(item_id, error = %e, "could not discard the walkthrough");
    }
    let _ = ctx.events.send(Event::Walkthrough {
        item_id: item_id.to_string(),
        walkthrough: None,
    });
}

/// What an item opening is told: its walkthrough, as kept, and the run
/// writing one, when there is one.
pub(super) fn send_kept(ctx: &Ctx, item_id: &str) {
    let walkthrough = ctx
        .with_cache(|c| c.walkthrough(item_id).ok().flatten())
        .flatten()
        .map(Arc::new);
    let _ = ctx.events.send(Event::Walkthrough {
        item_id: item_id.to_string(),
        walkthrough,
    });
    let live = LIVE
        .lock()
        .ok()
        .and_then(|live| live.get(item_id).map(|l| (l.progress.clone(), l.rewriting)));
    if let Some((run, rewriting)) = live {
        let _ = ctx.events.send(Event::WalkthroughProgress {
            item_id: item_id.to_string(),
            run: Box::new(run),
            rewriting,
        });
    }
}

/// Write the item's walkthrough with `choice`, or, with `rewrite`, write
/// again the steps a push changed of the one it has. One run per item at
/// a time. The answer, once it passes the check, replaces the item's
/// walkthrough and is sent; anything else is sent as why.
pub(super) async fn write(
    ctx: &Ctx,
    item_id: &str,
    (backend, model, effort): crate::review::model::AgentChoice,
    rewrite: bool,
) {
    let event = match write_inner(ctx, item_id, backend, &model, effort, rewrite).await {
        Ok(walkthrough) => Event::WalkthroughWritten {
            item_id: item_id.to_string(),
            walkthrough: Arc::new(walkthrough),
        },
        Err(Ended::Failed(message)) => Event::WalkthroughFailed {
            item_id: item_id.to_string(),
            message,
        },
        Err(Ended::Stopped) => Event::WalkthroughStopped {
            item_id: item_id.to_string(),
        },
    };
    let _ = ctx.events.send(event);
}

enum Ended {
    Failed(String),
    Stopped,
}

impl From<String> for Ended {
    fn from(message: String) -> Self {
        Ended::Failed(message)
    }
}

async fn write_inner(
    ctx: &Ctx,
    item_id: &str,
    backend: perch_agent::Backend,
    model: &str,
    effort: perch_agent::Effort,
    rewrite: bool,
) -> Result<Walkthrough, Ended> {
    let agent = walk::agent_name(backend);
    let open = ctx.slot.lock().ok().and_then(|slot| {
        slot.as_ref()
            .filter(|open| open.item_id == item_id)
            .map(|open| {
                (
                    open.checkout.clone(),
                    open.pull_request.clone(),
                    open.body.clone(),
                )
            })
    });
    let Some((checkout, pull_request, body)) = open else {
        return Err(Ended::Failed("The item isn't open".into()));
    };
    let (base, head) = (checkout.merge_base.clone(), checkout.head_sha.clone());
    let files = list(ctx, &checkout).await?;

    let input = walk::PromptInput {
        base: &base,
        head: &head,
        pull_request: pull_request
            .as_deref()
            .map(|pr| (pr.title.as_str(), body.as_deref().unwrap_or_default())),
        files: &files,
    };
    let kept = if rewrite {
        ctx.with_cache(|c| c.walkthrough(item_id).ok().flatten())
            .flatten()
    } else {
        None
    };
    let changed: Vec<perch_git::ChangedFile> = files.iter().map(|f| f.file.clone()).collect();
    let stale = kept.as_ref().map(|kept| walk::stale(kept, &changed));
    let prompt = match (&kept, &stale) {
        (Some(kept), Some(stale)) => walk::rewrite_prompt(&input, kept, stale),
        _ if rewrite => return Err("There is no walkthrough to rewrite".to_string().into()),
        _ => walk::prompt(&input),
    };
    let rewriting = stale.as_ref().map(|s| s.changed.len());

    let answer = run(
        ctx, item_id, &checkout, &prompt, backend, model, effort, rewriting,
    )
    .await?;

    let taken = match (&kept, &stale) {
        (Some(kept), Some(stale)) => walk::kept_hunks(kept, stale),
        _ => HashMap::new(),
    };
    let checked = walk::check(&answer, &files, rewrite, &taken, agent)?;
    if checked.dropped_steps + checked.dropped_hunks > 0 {
        tracing::info!(
            item_id,
            steps = checked.dropped_steps,
            hunks = checked.dropped_hunks,
            "walkthrough check dropped"
        );
    }
    let steps = match (&kept, &stale) {
        (Some(kept), Some(stale)) => walk::merge(kept, stale, checked.entries),
        _ => walk::number(checked.entries),
    };
    if steps.is_empty() {
        return Err(walk::nothing_to_walk(agent).into());
    }
    let walkthrough = Walkthrough {
        item_id: item_id.to_string(),
        base,
        head,
        backend: backend.name().to_string(),
        model: model.to_string(),
        effort: effort.name().to_string(),
        written_at: jiff::Timestamp::now(),
        files: walk::record(&changed),
        steps,
    };
    ctx.with_cache(|c| c.put_walkthrough(&walkthrough))
        .transpose()
        .map_err(|e| format!("Could not keep the walkthrough: {e}"))?;
    Ok(walkthrough)
}

/// The files Branch changes, each with its hunks as Code folds them. A
/// binary file, and one too large to load, is listed with none.
async fn list(ctx: &Ctx, checkout: &Checkout) -> Result<Vec<ListedFile>, String> {
    let git = ctx.preparer.git();
    let files = perch_git::changed_files(
        git,
        &checkout.worktree,
        &perch_git::Scope::Branch,
        &checkout.merge_base,
        &checkout.head_sha,
    )
    .await
    .map_err(|e| format!("Could not read the branch: {e}"))?;
    if files.is_empty() {
        return Err("The branch changes nothing.".into());
    }
    if files.len() > walk::WALKTHROUGH_MAX_FILES {
        return Err(format!(
            "Too many files to walk through ({}). Read them on Code.",
            files.len()
        ));
    }
    let base_rev = perch_git::Rev::Sha(checkout.merge_base.clone());
    let head_rev = perch_git::Rev::Sha(checkout.head_sha.clone());
    let mut out = Vec::with_capacity(files.len());
    for file in files {
        let hunks = if file.binary {
            None
        } else {
            let head = match file.status {
                perch_git::ChangeStatus::Deleted => Some(String::new()),
                _ => perch_git::read_side(git, &checkout.worktree, &head_rev, &file.path)
                    .await
                    .ok()
                    .flatten(),
            };
            let base = match file.status {
                perch_git::ChangeStatus::Added => Some(String::new()),
                _ => {
                    let source = file.old_path.as_deref().unwrap_or(&file.path);
                    perch_git::read_side(git, &checkout.worktree, &base_rev, source)
                        .await
                        .ok()
                        .flatten()
                }
            };
            match (head, base) {
                (Some(head), Some(base))
                    if head.len() <= MAX_FILE_BYTES && base.len() <= MAX_FILE_BYTES =>
                {
                    tokio::task::spawn_blocking(move || {
                        let diff = perch_git::file_diff(&base, &head);
                        let buffer = perch_git::DisplayBuffer::unified(&head, &base, &diff);
                        walk::hunks(&buffer, (!base.is_empty()).then_some(base.as_str()))
                    })
                    .await
                    .ok()
                }
                _ => None,
            }
        };
        out.push(ListedFile { file, hunks });
    }
    Ok(out)
}

/// Run `prompt` under Ask's rules in the worktree, sending where it has
/// got to as it goes, and answer what it said last. The run is kept by
/// item for Stop until it ends; one item has one at a time. Past
/// `WALK_RUN_LIMIT` it is stopped, and fails.
#[allow(clippy::too_many_arguments)]
async fn run(
    ctx: &Ctx,
    item_id: &str,
    checkout: &Checkout,
    prompt: &crate::ask::Prompt,
    backend: perch_agent::Backend,
    model: &str,
    effort: perch_agent::Effort,
    rewriting: Option<usize>,
) -> Result<String, Ended> {
    let agent = walk::agent_name(backend);
    let spec = crate::ask::run_spec(
        &ctx.config().agent,
        backend,
        model,
        effort,
        checkout.worktree.clone(),
        prompt,
        None,
        perch_agent::Mode::Ask,
    );
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let run = match perch_agent::Run::spawn(spec, events) {
        Ok(run) => Arc::new(run),
        Err(e) => {
            return Err(format!("{e}. {}", crate::ask::binary_hint(backend)).into());
        }
    };
    let mut progress = Progress::new(backend.name(), model, effort.name());
    let taken = LIVE.lock().is_ok_and(|mut live| {
        if live.contains_key(item_id) {
            return false;
        }
        live.insert(
            item_id.to_string(),
            Live {
                run: run.clone(),
                progress: progress.run.clone(),
                rewriting,
            },
        );
        true
    });
    if !taken {
        run.cancel_and_wait().await;
        return Err(format!("{agent} is writing a walkthrough here already").into());
    }

    let deadline = tokio::time::Instant::now() + walk::WALK_RUN_LIMIT;
    let mut timed_out = false;
    loop {
        let event = tokio::select! {
            event = received.recv() => event,
            _ = tokio::time::sleep_until(deadline), if !timed_out => {
                timed_out = true;
                run.cancel();
                continue;
            }
        };
        let Some(event) = event else { break };
        progress.apply(&event);
        if let Ok(mut live) = LIVE.lock() {
            if let Some(live) = live.get_mut(item_id) {
                live.progress = progress.run.clone();
            }
        }
        let _ = ctx.events.send(Event::WalkthroughProgress {
            item_id: item_id.to_string(),
            run: Box::new(progress.run.clone()),
            rewriting,
        });
    }
    let outcome = run.wait().await;
    if let Ok(mut live) = LIVE.lock() {
        live.remove(item_id);
    }
    match outcome {
        _ if timed_out => Err(format!(
            "{agent} took longer than {} minutes, and was stopped.",
            walk::WALK_RUN_LIMIT.as_secs() / 60
        )
        .into()),
        perch_agent::RunOutcome::Finished { .. } => Ok(progress.answer),
        perch_agent::RunOutcome::Failed { message, .. } => Err(message.into()),
        perch_agent::RunOutcome::Stopped { .. } => Err(Ended::Stopped),
    }
}
