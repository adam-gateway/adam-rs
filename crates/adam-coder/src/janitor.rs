//! The sweep of the workspaces of finished runs.
//!
//! A run's workspace (slots of worktrees and scratch projects, ADR 0008)
//! lives as long as the run: a run is an A2A task, it lives while it is parked on a question, and it
//! ends at a pull request, a failure or a cancel. Nothing removed a worktree before; the janitor does.
//!
//! Every `WORKSPACE_SWEEP_SECS` ([`crate::config`]; 300 by default, and once at startup) it walks the
//! runs that have a workspace on this worker's volume ([`Workspaces::runs`]) and asks the store
//! about each one. What that read learned is reused by the passes over kept output and held runs;
//! the pass over image scopes still reads the run that noted a scope. A purged id is not remembered
//! as finished, because a retry can create the same run during the sweep. The record's `status` is
//! enough, so no state is decoded; the read still transfers the whole record, because a status
//! projection is not in this tree yet (P3 of the 2026-11-18 optimisation review). What the store
//! answers is:
//!
//! * the run is **open** (`runnable` or `parked`): its workspace stays, whatever it holds. A run
//!   that waits for the person's answer for a week keeps its workspace for a week;
//! * the run is **finished** (`done`, `failed`, which a cancel is) or the store **does not know it**
//!   (another database, a purged run): what its environment holds is released
//!   ([`Environment::release`](adam_workspace::Environment::release); nothing, for the coder's own
//!   container), **then** its workspace is removed, every slot of it, unless it holds unpushed work
//!   ([`RunWorkspace::remove_if_pushed`](adam_workspace::RunWorkspace::remove_if_pushed)):
//!   ADR 0065
//!   decision 7, "it never removes a workspace that holds unpushed work", whatever the budget says.
//!   A workspace with uncommitted changes, with commits no `origin` ref has, or with **any scratch
//!   project** (a project has no remote, so all of its work is unpushed) is kept whole, and the
//!   sweep says so in its log and in [`Sweep::kept_unpushed`]; it is looked at again at every
//!   sweep, so it goes once its work has reached a remote, or once a later task of its conversation
//!   has taken its scratch projects over
//!   ([`RunWorkspace::adopt_scratch`](adam_workspace::RunWorkspace::adopt_scratch)). A release that
//!   fails leaves the workspace for the next sweep: an environment that still holds the files is
//!   not left without them. The run's notes stay (`<root>/coder/<run>.json`) and so do its
//!   `agent/*` branches in the mirrors, the only copy of any unpushed commit;
//! * a directory whose name is not a run id is not the janitor's and is left alone.
//!
//! With [`Janitor::with_workspace_keep`] (`WORKSPACE_IDLE_DAYS`) the workspace of a finished run
//! **waits for the next task of its conversation** instead, which takes it over in its first step: for
//! that many days after the conversation's last task, or for as long as the conversation is there.
//! `WORKSPACE_IDLE_REMOVES=all` then removes it whatever it holds. A run the store no longer knows is
//! judged by when its directory last changed. While the disk is nearly full
//! ([`Janitor::with_min_free`], `WORKSPACE_MIN_FREE_PERCENT`) the longest waiting ones go early, but
//! never with work no remote has. Erasing a conversation removes everything of it at once: the janitor
//! is the coder's [`ConversationFiles`](adam_runtime::ConversationFiles).
//!
//! The kept output of a finished run (`<root>/outputs/<run>`, [`crate::kept`]) is removed with its
//! workspace, and a sweep removes the outputs of finished runs that have no workspace any more.
//!
//! The images of a conversation (`<root>/images/<scope>`, [`crate::images`]) have a sweep of their
//! own, after the workspaces, because a scope can outlive every workspace (a crash between the two
//! removals, a workspace removed by hand, a conversation that only chatted). The run that kept the
//! images noted itself in the scope, so the sweep asks the store about **that run's conversation**:
//! a scope whose conversation has an open run is never removed, whatever `SCRATCH_IDLE_DAYS` is
//! (`0` included); one whose conversation has had no task for the idle time scratch projects use
//! goes. A scope that cannot be placed (no note, a run the store does not know, a note that does not
//! lead to the scope) is removed when nothing in it was written for [`IMAGE_SCOPE_BACKSTOP`] (30
//! days). When the store cannot answer, the scope stays.
//!
//! With `MIRROR_IDLE_TTL` set (days; off by default) the sweep then removes the mirrors nothing has used for that
//! long ([`Workspaces::sweep_idle_mirrors`], issue 122): never one with a worktree on it, a lock held or a local
//! `agent/*` commit no `origin` ref has. The next run makes a removed mirror again from the remote.
//!
//! After that the sweep asks the environment what it still holds
//! ([`held_runs`](adam_workspace::Environment::held_runs)) and releases what belongs to a run that is
//! over or unknown, whether or not the run has a workspace on this volume: what a crash left behind.
//!
//! An error (the store is down, a volume refuses a removal) is logged and the sweep goes on; it never
//! stops the process. The janitor is a worker component of the host (`Agents::worker_component` of
//! `adam-service`), so it runs in the `all` and `worker` roles and stops with the workers.

use adam_cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adam_core::{ConversationScope, RunId, RunQuery, RunRecord, Store, StoreError};
use adam_error::BoxError;
use adam_workspace::{DynEnvironment, FreeSpace, HostDisk, Local, Workspaces};
use tokio_util::sync::CancellationToken;

use crate::images::FileImages;
use crate::kept::FileKept;
use crate::redact::Redactor;
use crate::tools::{Commands, NotesStore};

/// How long a scope of images that the sweep cannot place stays after anything in it was last
/// written.
pub const IMAGE_SCOPE_BACKSTOP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// What one sweep learned about a run from its record's status: `Some(true)` over **and known**
/// (an id the store does not have is never inserted: it can be recreated by a retry), `Some(false)`
/// open, `None` not a run id. A later pass of the same sweep reuses it instead of asking the store
/// again; the state is never decoded (the record's `status` is enough).
type Verdicts = HashMap<String, Option<bool>>;

/// How long the workspace of a finished run stays for the next task of its conversation
/// (`WORKSPACE_IDLE_DAYS`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum KeepWorkspace {
    /// It goes with its run, once its work is pushed.
    #[default]
    NoLonger,
    /// Until the conversation has had no task for this long.
    Idle(Duration),
    /// As long as the conversation is there: only erasing it removes the files.
    Always,
}

/// What of a conversation's workspaces goes when it was idle for long enough
/// (`WORKSPACE_IDLE_REMOVES`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IdleRemoves {
    /// Only a workspace whose work is all on a remote.
    #[default]
    Pushed,
    /// Every workspace, with the scratch projects and the commits no remote has.
    All,
}

/// How long ago a conversation had its last task.
enum Activity {
    /// It has one now, or the store cannot say.
    Open,
    /// The newest was touched this long ago.
    Quiet(Duration),
}

/// What became of the workspace of a finished run.
enum Fate {
    Removed,
    /// It holds work no remote has.
    Unpushed,
    /// It waits for the next task of its conversation. With how long that has been quiet, when disk
    /// pressure may take it.
    Waits(Option<Duration>),
}

/// What one sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sweep {
    /// The finished runs whose workspace was removed.
    pub removed: Vec<String>,
    /// How many were left: runs that are open, and directories that are not runs.
    pub kept: usize,
    /// The runs the sweep could not decide, release or remove (the error is in the log).
    pub failed: Vec<String>,
    /// The finished runs whose workspace was **kept because it holds unpushed work** (ADR 0065
    /// decision 7): a worktree with uncommitted changes or unpushed commits, or a scratch project,
    /// which has no remote. (Not in `kept`, which counts runs the sweep left whole because they are
    /// open or are not runs.)
    pub kept_unpushed: Vec<String>,
    /// The finished runs whose workspace waits for the next task of their conversation
    /// ([`Janitor::with_workspace_keep`]).
    pub waiting: Vec<String>,
    /// The runs whose environment was released although the run has no workspace on this volume
    /// (what a crash left behind).
    pub orphans: Vec<String>,
    /// The scopes of images the sweep removed.
    pub images: Vec<String>,
    /// How many idle mirrors were removed ([`Janitor::with_mirror_idle`]).
    pub mirrors: usize,
}

/// Removes the workspaces of runs that are over. See the [module documentation](self).
#[derive(Clone)]
pub struct Janitor {
    workspaces: Workspaces,
    kept: FileKept,
    images: FileImages,
    every: Option<Duration>,
    environment: DynEnvironment,
    scratch_idle: Option<Duration>,
    keep: KeepWorkspace,
    idle_removes: IdleRemoves,
    /// `WORKSPACE_MIN_FREE_PERCENT`; `0` never removes a waiting workspace early.
    min_free_percent: u8,
    space: Arc<dyn FreeSpace>,
    /// `MIRROR_IDLE_TTL`: how long a mirror may go unused before it is removed; `None` never.
    mirror_idle: Option<Duration>,
    /// The commands that keep running, stopped before what holds them is released.
    commands: Commands,
    /// Runs whose environment was released and whose scratch projects stayed, so that the sweeps
    /// after the first do not ask the environment again. Lost with the process, which only costs
    /// one more (idempotent) release.
    released: Arc<Cell<HashSet<String>>>,
}

impl std::fmt::Debug for Janitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Janitor")
            .field("workspaces", &self.workspaces)
            .field("every", &self.every)
            .field("scratch_idle", &self.scratch_idle)
            .field("keep", &self.keep)
            .field("idle_removes", &self.idle_removes)
            .field("min_free_percent", &self.min_free_percent)
            .field("mirror_idle", &self.mirror_idle)
            .finish_non_exhaustive()
    }
}

impl Janitor {
    /// A janitor of `workspaces` that sweeps every `every`; `None` never sweeps (it still runs as a
    /// component, and waits to be stopped).
    pub fn new(workspaces: Workspaces, every: Option<Duration>) -> Self {
        Self {
            kept: FileKept::new(workspaces.root(), Redactor::default()),
            images: FileImages::new(workspaces.root()),
            workspaces,
            every,
            environment: Arc::new(Local),
            scratch_idle: None,
            keep: KeepWorkspace::default(),
            idle_removes: IdleRemoves::default(),
            min_free_percent: 0,
            space: Arc::new(HostDisk),
            mirror_idle: None,
            commands: Commands::new(),
            released: Arc::default(),
        }
    }

    /// The idle time of a conversation (`SCRATCH_IDLE_DAYS`): the images of a conversation that has
    /// had no task for this long go. `None` (the default) and `0` both mean "as soon as it has no
    /// open run".
    ///
    /// A scratch project does **not** go with it: a project has no remote, so it holds unpushed work
    /// and the sweep keeps its workspace ([`Sweep::kept_unpushed`], ADR 0065 decision 7). The idle
    /// time names the conversation whose images follow it.
    #[must_use]
    pub fn with_scratch_idle(mut self, idle: Option<Duration>) -> Self {
        self.scratch_idle = idle;
        self
    }

    /// Keep the workspace of a finished run for the next task of its conversation, which takes it
    /// over ([`RunWorkspace::adopt_repositories`](adam_workspace::RunWorkspace::adopt_repositories)),
    /// and what goes when the time is over. A run with no conversation, and a helper's session,
    /// follow the old rule: nothing comes after them.
    #[must_use]
    pub fn with_workspace_keep(mut self, keep: KeepWorkspace, removes: IdleRemoves) -> Self {
        self.keep = keep;
        self.idle_removes = removes;
        self
    }

    /// While less than `percent` of the disk is free, remove waiting workspaces whose work is all
    /// pushed, the longest quiet conversation first. Never one of a conversation that is kept for
    /// good ([`KeepWorkspace::Always`]) or has an open run. `space` says what is free.
    #[must_use]
    pub fn with_min_free(mut self, percent: u8, space: Arc<dyn FreeSpace>) -> Self {
        self.min_free_percent = percent;
        self.space = space;
        self
    }

    /// The idle time of a mirror (`MIRROR_IDLE_TTL`): a mirror nothing has locked for this long,
    /// with no worktree on it, no lock held and no unpushed commit, is removed after the workspaces
    /// ([`Workspaces::sweep_idle_mirrors`]). `None` (the default) removes none.
    #[must_use]
    pub fn with_mirror_idle(mut self, idle: Option<Duration>) -> Self {
        self.mirror_idle = idle;
        self
    }

    /// Release what `environment` holds for a run before its workspace is removed, and sweep what
    /// it holds for runs that are over. It must be the environment the tools run the processes of
    /// runs in ([`ToolEnv::with_environment`](crate::tools::ToolEnv::with_environment)); the default is
    /// [`Local`], which holds nothing.
    #[must_use]
    pub fn with_environment(mut self, environment: DynEnvironment) -> Self {
        self.environment = environment;
        self
    }

    /// Stop the commands that keep running of the runs this janitor releases, before the environment
    /// that holds them is released (`ToolEnv::commands`): the backstop for a process whose run ended
    /// and was not seen to.
    #[must_use]
    pub fn with_commands(mut self, commands: Commands) -> Self {
        self.commands = commands;
        self
    }

    /// The registry of commands this janitor stops what runs for the runs it releases.
    pub fn commands(&self) -> &Commands {
        &self.commands
    }

    /// One sweep: the workspaces of finished and unknown runs are removed. Stops early, between
    /// two runs, when `stop` is cancelled.
    pub async fn sweep(&self, store: &dyn Store, stop: &CancellationToken) -> Sweep {
        let mut report = Sweep::default();
        let runs = match self.workspaces.runs().await {
            Ok(runs) => runs,
            Err(e) => {
                tracing::warn!(error = %adam_error::report(&e), "cannot list the workspaces to sweep");
                return report;
            }
        };
        let mut released = HashSet::new();
        // The waiting workspaces disk pressure may take, with how long each has been quiet.
        let mut waiting: Vec<(Duration, String)> = Vec::new();
        // One read per run for the whole sweep: the passes over kept output and held runs reuse
        // what the loop over workspaces learned.
        let mut seen: Verdicts = Verdicts::new();
        for run in runs {
            if stop.is_cancelled() {
                break;
            }
            match standing(store, &run).await {
                // A directory that is not a run id is not ours.
                Ok(Standing::NotARun) => {
                    report.kept += 1;
                    seen.insert(run, None);
                }
                Ok(Standing::Open) => {
                    report.kept += 1;
                    seen.insert(run, Some(false));
                }
                Err(e) => {
                    tracing::warn!(%run, error = %adam_error::report(&e), "cannot ask the store about a run; its workspace stays");
                    report.failed.push(run);
                }
                Ok(Standing::Over(record)) => {
                    // A purged id is not over for good: `task_id_for` derives it from the caller,
                    // the context and the message id, so a retry can create the same run during
                    // this sweep. Only a record the store still knows is remembered as finished;
                    // the passes below re-read an unknown one.
                    if record.is_some() {
                        seen.insert(run.clone(), Some(true));
                    }
                    // What runs in the environment goes first: the commands that keep running, and
                    // what a worker that is gone left in the records.
                    self.commands.stop_run(&run, "the run ended").await;
                    self.commands.settle_over_run(&self.kept, &run).await;
                    // What the environment holds goes next, and a workspace it could not let go of
                    // stays for the next sweep.
                    if !self.was_released(&run)
                        && let Err(e) = self.environment.release(&run).await
                    {
                        tracing::warn!(%run, error = %adam_error::report(&e), "cannot release the environment of a finished run; its workspace stays");
                        report.failed.push(run);
                        continue;
                    }
                    released.insert(run.clone());
                    self.commands.forget_run(&run);
                    let removed = self.settle_workspace(store, &run, record.as_deref()).await;
                    // Its kept command output goes with it, whether or not the workspace stays.
                    if removed.is_ok()
                        && let Err(e) = self.kept.remove_run(&run).await
                    {
                        tracing::warn!(%run, error = %adam_error::report(&e), "cannot remove the kept output of a finished run");
                    }
                    // The images of its conversation go when the conversation has no open run and has
                    // had no task for as long as a scratch project is kept (never kept, at 0).
                    if removed.is_ok() {
                        let wanted = match &record {
                            Some(record) => self.images_are_wanted(store, record).await,
                            None => false,
                        };
                        if !wanted {
                            let scope = adam_llm_agent::image_scope(
                                record.as_ref().and_then(|r| r.conversation_id.as_deref()),
                                &run,
                            );
                            if let Err(e) = self.images.remove_scope(&scope).await {
                                tracing::warn!(%run, error = %adam_error::report(&e), "cannot remove the images of a finished run");
                            }
                        }
                    }
                    match removed {
                        Ok(Fate::Waits(quiet)) => {
                            self.remember_released(&run);
                            if let Some(quiet) = quiet {
                                waiting.push((quiet, run.clone()));
                            }
                            report.waiting.push(run);
                        }
                        Ok(Fate::Removed) => {
                            tracing::info!(%run, "removed the workspace of a finished run");
                            self.forget_released(&run);
                            report.removed.push(run);
                        }
                        Ok(Fate::Unpushed) => {
                            tracing::info!(
                                %run,
                                "kept the workspace of a finished run: it holds work no remote has"
                            );
                            self.remember_released(&run);
                            report.kept_unpushed.push(run);
                        }
                        Err(e) => {
                            tracing::warn!(%run, error = %adam_error::report(&e), "cannot remove the workspace of a finished run");
                            report.failed.push(run);
                        }
                    }
                }
            }
        }
        self.make_room(waiting, stop, &mut report).await;
        self.release_orphans(store, stop, &released, &seen, &mut report)
            .await;
        self.sweep_outputs(store, stop, &seen).await;
        self.sweep_images(store, stop, &mut report).await;
        self.sweep_mirrors(stop, &mut report).await;
        report
    }

    /// Decide about the workspace of a finished run, and remove it if it goes. Unless the
    /// conversation keeps it, what it holds decides: a worktree with uncommitted changes or
    /// unpushed commits, or a scratch project (no remote), is never removed (ADR 0065 decision 7),
    /// but when a conversation was idle for long enough and the deployment said everything goes.
    async fn settle_workspace(
        &self,
        store: &dyn Store,
        run: &str,
        record: Option<&RunRecord>,
    ) -> adam_workspace::WorkspaceResult<Fate> {
        let workspace = self.workspaces.run(run)?;
        let mut everything = false;
        // A workspace whose slots a later task took over is an empty directory: nothing waits in it.
        if self.keep != KeepWorkspace::NoLonger && !workspace.slots().await?.is_empty() {
            let conversation = record
                .and_then(|record| Some((record, record.conversation_id.as_deref()?)))
                .filter(|(_, id)| adam_runtime::parse_session_conversation_id(id).is_none());
            match (self.keep, conversation) {
                (KeepWorkspace::Always, Some(_)) => return Ok(Fate::Waits(None)),
                // The store forgets a run after `RUN_RETENTION_DAYS`, and the conversation goes on:
                // an erase removes the files itself.
                (KeepWorkspace::Always, None) if record.is_none() => return Ok(Fate::Waits(None)),
                (KeepWorkspace::Idle(idle), Some((record, conversation))) => {
                    match self.activity(store, record, conversation).await {
                        Activity::Open => return Ok(Fate::Waits(None)),
                        Activity::Quiet(quiet) if quiet < idle => {
                            return Ok(Fate::Waits(Some(quiet)));
                        }
                        Activity::Quiet(_) => everything = self.idle_removes == IdleRemoves::All,
                    }
                }
                // The store forgot the run (its retention is shorter than the idle time, or the
                // worker slept past both), and its conversation with it. A later task would have
                // taken the files over, so they are as quiet as their directory.
                (KeepWorkspace::Idle(idle), None) if record.is_none() => {
                    match untouched_for(workspace.path()).await {
                        Some(quiet) if quiet >= idle => {
                            everything = self.idle_removes == IdleRemoves::All;
                        }
                        quiet => return Ok(Fate::Waits(quiet)),
                    }
                }
                _ => {}
            }
        }
        if everything {
            self.workspaces.erase(&[run.to_owned()]).await?;
            return Ok(Fate::Removed);
        }
        Ok(if workspace.remove_if_pushed().await? {
            Fate::Removed
        } else {
            Fate::Unpushed
        })
    }

    /// Remove waiting workspaces while the disk is short ([`with_min_free`](Self::with_min_free)).
    async fn make_room(
        &self,
        mut waiting: Vec<(Duration, String)>,
        stop: &CancellationToken,
        report: &mut Sweep,
    ) {
        if self.min_free_percent == 0 {
            return;
        }
        waiting.sort_by(|a, b| b.cmp(a));
        for (_, run) in waiting {
            if stop.is_cancelled() || !self.is_short_of_disk().await {
                return;
            }
            let removed = match self.workspaces.run(&run) {
                Ok(workspace) => workspace.remove_if_pushed().await,
                Err(e) => Err(e),
            };
            match removed {
                Ok(true) => {
                    tracing::info!(%run, "removed a waiting workspace early: the disk is nearly full");
                    self.forget_released(&run);
                    report.waiting.retain(|waits| *waits != run);
                    report.removed.push(run);
                }
                // Work no remote has: it is not traded for space.
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(%run, error = %adam_error::report(&e), "cannot remove a waiting workspace");
                }
            }
        }
    }

    /// Whether less than `min_free_percent` of the disk is free. One that cannot be read is not
    /// short: nothing is removed on a guess.
    async fn is_short_of_disk(&self) -> bool {
        let (space, root) = (
            Arc::clone(&self.space),
            self.workspaces.root().to_path_buf(),
        );
        match tokio::task::spawn_blocking(move || space.probe(&root)).await {
            Ok(Ok(disk)) => {
                u128::from(disk.free) * 100
                    < u128::from(disk.total) * u128::from(self.min_free_percent)
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %adam_error::report(&e), "cannot read the free space of the workspaces' disk");
                false
            }
            Err(_) => false,
        }
    }

    /// Remove the mirrors nothing has used for `MIRROR_IDLE_TTL`, after the workspaces, so that the
    /// mirror of a run that just ended is judged by its use and not kept by that run's worktree.
    /// Off when the idle time is `None`. See `Workspaces::sweep_idle_mirrors` for what is in use.
    async fn sweep_mirrors(&self, stop: &CancellationToken, report: &mut Sweep) {
        let Some(idle) = self.mirror_idle else {
            return;
        };
        if stop.is_cancelled() {
            return;
        }
        match self.workspaces.sweep_idle_mirrors(idle).await {
            Ok(done) => {
                if !done.removed.is_empty() || done.failed > 0 {
                    tracing::info!(
                        removed = done.removed.len(),
                        in_use = done.in_use,
                        fresh = done.fresh,
                        failed = done.failed,
                        "swept the idle mirrors"
                    );
                }
                report.mirrors = done.removed.len();
            }
            Err(e) => {
                tracing::warn!(error = %adam_error::report(&e), "cannot list the mirrors to sweep");
            }
        }
    }

    /// Remove the scopes of images that no conversation wants any more, whatever became of their
    /// workspaces: see the [module documentation](self).
    async fn sweep_images(&self, store: &dyn Store, stop: &CancellationToken, report: &mut Sweep) {
        let scopes = match self.images.scopes().await {
            Ok(scopes) => scopes,
            Err(e) => {
                tracing::warn!(error = %adam_error::report(&e), "cannot list the images to sweep");
                return;
            }
        };
        for scope in scopes {
            if stop.is_cancelled() {
                break;
            }
            match self.scope_is_wanted(store, &scope).await {
                Ok(true) => {}
                Ok(false) => match self.images.remove_scope(&scope).await {
                    Ok(()) => {
                        tracing::info!(%scope, "removed the images of a conversation nobody wants");
                        report.images.push(scope);
                    }
                    Err(e) => {
                        tracing::warn!(%scope, error = %adam_error::report(&e), "cannot remove the images of a conversation");
                    }
                },
                Err(e) => {
                    tracing::warn!(%scope, error = %adam_error::report(&*e), "cannot decide about the images of a conversation; they stay");
                }
            }
        }
    }

    /// Whether the images under `scope` are still wanted: the run that noted itself in the scope is
    /// asked about. `Err` leaves them.
    async fn scope_is_wanted(&self, store: &dyn Store, scope: &str) -> Result<bool, BoxError> {
        use adam_llm_agent::image_scope;
        let owner = self.images.owner_of(scope).await?;
        let record = match owner.as_deref().and_then(|run| run.parse().ok().map(RunId)) {
            Some(id) => store.load_run(id).await?,
            None => None,
        };
        let run = owner.unwrap_or_default();
        let wanted = match &record {
            // The scope of the run's conversation: wanted while the conversation is.
            Some(record)
                if record
                    .conversation_id
                    .as_deref()
                    .is_some_and(|c| image_scope(Some(c), &run) == scope) =>
            {
                self.images_are_wanted(store, record).await
            }
            // The scope of a run with no conversation: wanted while the run is open.
            Some(record) if image_scope(None, &run) == scope => !record.status.is_terminal(),
            // A run the store does not know, and a scope that is its own: nothing wants it.
            None if !run.is_empty() && image_scope(None, &run) == scope => false,
            // Nobody can say whose it is: it goes when nothing was written in it for a long time.
            _ => match self.images.last_touched(scope).await? {
                Some(at) => SystemTime::now()
                    .duration_since(at)
                    .is_ok_and(|age| age < IMAGE_SCOPE_BACKSTOP),
                None => false,
            },
        };
        Ok(wanted)
    }

    /// Whether the images of the conversation of the finished run `record` are still wanted: a task
    /// of it is open, or the newest one was last touched within the idle time of a scratch project
    /// (none when `SCRATCH_IDLE_DAYS` is `0`). When the store cannot say, they are wanted.
    async fn images_are_wanted(&self, store: &dyn Store, record: &RunRecord) -> bool {
        let Some(conversation) = record.conversation_id.as_deref() else {
            return false;
        };
        let idle = self.scratch_idle.unwrap_or(Duration::ZERO);
        match self.activity(store, record, conversation).await {
            Activity::Open => true,
            Activity::Quiet(quiet) => quiet < idle,
        }
    }

    /// Remove the kept output of runs that are over and have no workspace here any more (a crash
    /// between the two removals, a workspace removed by hand). An open run's stays. A run this
    /// sweep already judged is not read again.
    async fn sweep_outputs(&self, store: &dyn Store, stop: &CancellationToken, seen: &Verdicts) {
        let runs = match self.kept.runs().await {
            Ok(runs) => runs,
            Err(e) => {
                tracing::warn!(error = %adam_error::report(&e), "cannot list the kept output to sweep");
                return;
            }
        };
        for run in runs {
            if stop.is_cancelled() {
                break;
            }
            let over = match seen.get(&run) {
                Some(over) => Ok(*over),
                None => is_over(store, &run).await,
            };
            match over {
                Ok(Some(true)) => {
                    self.commands.settle_over_run(&self.kept, &run).await;
                    if let Err(e) = self.kept.remove_run(&run).await {
                        tracing::warn!(%run, error = %adam_error::report(&e), "cannot remove the kept output of a finished run");
                    }
                }
                Ok(Some(false) | None) => {}
                Err(e) => {
                    tracing::warn!(%run, error = %adam_error::report(&e), "cannot ask the store about a run; its kept output stays");
                }
            }
        }
    }

    /// When `conversation` last had a task. A store that cannot say makes it open, so that nothing
    /// goes.
    async fn activity(
        &self,
        store: &dyn Store,
        record: &RunRecord,
        conversation: &str,
    ) -> Activity {
        let newest = async {
            if store
                .open_run_for_conversation(&record.agent, conversation)
                .await?
                .is_some()
            {
                return Ok::<_, StoreError>(None);
            }
            let query = RunQuery::new(
                record.agent.clone(),
                ConversationScope::Exact(conversation.to_owned()),
                1,
            );
            let latest = store.list_runs(&query).await?;
            Ok(Some(
                latest
                    .first()
                    .map_or(record.updated_at, |run| {
                        run.updated_at.max(record.updated_at)
                    })
                    .as_millisecond(),
            ))
        }
        .await;
        match newest {
            // An open task: the conversation goes on.
            Ok(None) => Activity::Open,
            Ok(Some(last_ms)) => Activity::Quiet(Duration::from_millis(
                u64::try_from(now_ms().saturating_sub(last_ms)).unwrap_or(0),
            )),
            Err(e) => {
                tracing::warn!(run = %record.id, error = %adam_error::report(&e), "cannot ask the store about the conversation of a finished run; what it holds stays");
                Activity::Open
            }
        }
    }

    fn was_released(&self, run: &str) -> bool {
        self.released.read(|state| state.contains(run))
    }

    fn remember_released(&self, run: &str) {
        self.released.with(|state| state.insert(run.to_owned()));
    }

    fn forget_released(&self, run: &str) {
        self.released.with(|state| state.remove(run));
    }

    /// The commands that keep running of `run` are stopped, and then what the environment holds for
    /// it is released.
    async fn release_after_commands(&self, run: &str) -> Result<(), adam_workspace::EnvError> {
        self.commands.stop_run(run, "the run ended").await;
        self.commands.settle_over_run(&self.kept, run).await;
        self.environment.release(run).await
    }

    /// Release what the environment holds for runs that are over and that the loop above did not
    /// see: the run has no workspace on this volume (it was removed, or the crash was in between).
    /// A run this sweep already judged is not read again.
    async fn release_orphans(
        &self,
        store: &dyn Store,
        stop: &CancellationToken,
        released: &HashSet<String>,
        seen: &Verdicts,
        report: &mut Sweep,
    ) {
        let held = match self.environment.held_runs().await {
            Ok(held) => held,
            Err(e) => {
                tracing::warn!(error = %adam_error::report(&e), "cannot list what the environment holds");
                return;
            }
        };
        // The runs the sweep already failed, by id: `report.failed` is a list, and a sweep can
        // hold many runs.
        let mut failed: HashSet<String> = report.failed.iter().cloned().collect();
        for run in held {
            if stop.is_cancelled() {
                break;
            }
            if released.contains(&run) || failed.contains(&run) {
                continue;
            }
            let over = match seen.get(&run) {
                Some(over) => Ok(*over),
                None => is_over(store, &run).await,
            };
            match over {
                Ok(Some(true)) => match self.release_after_commands(&run).await {
                    Ok(()) => {
                        tracing::info!(%run, "released the environment of a finished run that has no workspace here");
                        report.orphans.push(run);
                    }
                    Err(e) => {
                        tracing::warn!(%run, error = %adam_error::report(&e), "cannot release the environment of a finished run");
                        failed.insert(run.clone());
                        report.failed.push(run);
                    }
                },
                Ok(Some(false) | None) => {}
                Err(e) => {
                    tracing::warn!(%run, error = %adam_error::report(&e), "cannot ask the store about a run; its environment stays");
                    failed.insert(run.clone());
                    report.failed.push(run);
                }
            }
        }
    }

    /// The host component: a sweep at startup and then one every interval, until `stop` is
    /// cancelled. Never fails: what goes wrong is logged. Without an interval it only waits for
    /// `stop`.
    ///
    /// # Errors
    ///
    /// Never; the type is the component's.
    pub async fn run(
        self,
        store: adam_core::DynStore,
        stop: CancellationToken,
    ) -> Result<(), BoxError> {
        let Some(every) = self.every else {
            tracing::info!("the sweep of finished workspaces is off (WORKSPACE_SWEEP_SECS=0)");
            stop.cancelled().await;
            return Ok(());
        };
        loop {
            let report = self.sweep(store.as_ref(), &stop).await;
            if !report.removed.is_empty()
                || !report.kept_unpushed.is_empty()
                || !report.failed.is_empty()
                || report.mirrors > 0
            {
                tracing::info!(
                    removed = report.removed.len(),
                    kept = report.kept,
                    kept_unpushed = report.kept_unpushed.len(),
                    waiting = report.waiting.len(),
                    failed = report.failed.len(),
                    mirrors = report.mirrors,
                    "swept the workspaces of finished runs"
                );
            }
            tokio::select! {
                () = stop.cancelled() => return Ok(()),
                () = tokio::time::sleep(every) => {}
            }
        }
    }
}

/// The files of a conversation somebody asked to erase (`context-erase/v1`, ADR 0118): everything
/// this volume holds of its runs, whatever was pushed.
#[async_trait::async_trait]
impl adam_runtime::ConversationFiles for Janitor {
    async fn erase(&self, conversation: &str, runs: &[RunId]) -> Result<(), BoxError> {
        let ids: Vec<String> = runs.iter().map(ToString::to_string).collect();
        for run in &ids {
            if !self.was_released(run) {
                self.release_after_commands(run).await?;
            }
            self.commands.forget_run(run);
        }
        self.workspaces.erase(&ids).await?;
        let notes = NotesStore::new(self.workspaces.root());
        for run in &ids {
            self.kept.remove_run(run).await?;
            notes.remove(run).await?;
            self.forget_released(run);
            for of in [Some(conversation), None] {
                let scope = adam_llm_agent::image_scope(of, run);
                self.images.remove_scope(&scope).await?;
            }
        }
        // A helper's session keeps its images under its own conversation.
        for scope in self.images.scopes().await? {
            if let Some(owner) = self.images.owner_of(&scope).await?
                && ids.contains(&owner)
            {
                self.images.remove_scope(&scope).await?;
            }
        }
        Ok(())
    }
}

/// How long ago something was last added to or removed from the directory `dir`; `None` when its
/// time cannot be read or lies ahead, so that nothing goes on a guess.
async fn untouched_for(dir: &std::path::Path) -> Option<Duration> {
    let changed = tokio::fs::symlink_metadata(dir)
        .await
        .and_then(|meta| meta.modified());
    match changed {
        Ok(at) => SystemTime::now().duration_since(at).ok(),
        Err(e) => {
            tracing::warn!(error = %adam_error::report(&e), "cannot read when a waiting workspace last changed; it stays");
            None
        }
    }
}

/// What the store says of a directory of the workspace volume.
enum Standing {
    /// The name is not a run id.
    NotARun,
    /// The run is `runnable` or `parked`.
    Open,
    /// The run is finished, or the store does not know it (`None`). Boxed: the record is much
    /// larger than the other variants, and the sweep allocates one per directory.
    Over(Option<Box<RunRecord>>),
}

/// What the store says of `run`.
async fn standing(store: &dyn Store, run: &str) -> Result<Standing, StoreError> {
    let Some(id) = run.parse().ok().map(RunId) else {
        return Ok(Standing::NotARun);
    };
    Ok(match store.load_run(id).await? {
        Some(record) if record.status.is_terminal() => Standing::Over(Some(Box::new(record))),
        Some(_) => Standing::Open,
        None => Standing::Over(None),
    })
}

/// Whether `run` is no longer open: finished (a cancel is a failure), or not known to the store.
/// A name that is not a run id is not a run at all, and is over for no one: `false`.
pub(crate) async fn run_is_over(store: &dyn Store, run: &str) -> Result<bool, StoreError> {
    Ok(is_over(store, run).await?.unwrap_or(false))
}

/// Whether `run` is over: `Some(true)` when it is finished or the store does not know it,
/// `Some(false)` when it is open (`runnable` or `parked`), `None` when `run` is not a run id.
async fn is_over(store: &dyn Store, run: &str) -> Result<Option<bool>, StoreError> {
    Ok(match standing(store, run).await? {
        Standing::NotARun => None,
        Standing::Open => Some(false),
        Standing::Over(_) => Some(true),
    })
}

/// Now, in milliseconds since the Unix epoch.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
