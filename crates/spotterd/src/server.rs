//! The daemon: one actor task owns the state and the store; connection tasks forward
//! requests to it and relay updates to subscribers.
//!
//! The actor also runs the AI judge. While working with the judge on, a sampler task sends
//! it the front window every few seconds; it folds those into spans (a [`Watch`] per cycle)
//! and, every `judge.interval` of working time, spawns a request to the judge's server.
//! The verdict comes back to the actor, which stores it, shows it in snapshots and, if
//! asked to, as a desktop notification.
//!
//! The browser extension (through `spotter-native-host`) reports the active tab, which
//! refines browser windows in those samples, and blocks the sites that snapshots list
//! while working (`[browser]`, read live like `[judge]`).
//!
//! At cycle prep, with the judge on, the target sharpener asks the same model whether the
//! cycle's target has a done-condition, each time the target is answered or revised.
//!
//! The distraction inbox (`notes`) lives here too: parked thoughts, in every snapshot,
//! stored outside the event log since they outlive sessions.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{TimeDelta, Utc};
use spotter_core::browser::{self, BrowserConfig, BrowserView, Tab};
use spotter_core::config::{Config, Settings};
use spotter_core::judge::{self as judging, Brief, JudgeConfig, JudgeView, Span, Verdict, VerdictView};
use spotter_core::protocol::{Note, Request, Response, Snapshot};
use spotter_core::sharpen::{TargetBrief, TargetCheckView, TargetVerdict};
use spotter_core::state::{self, Command, Event, EventKind, Phase, State, Timestamp};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;
use tracing::Instrument as _;

use crate::activity::{self, Sample};
use crate::store::Store;
use crate::{idle, judge, notify};

/// How often timers are checked. Wall-clock based, so sleep/suspend can't skew them.
const TICK: Duration = Duration::from_secs(1);

/// Rows in the judge's table; the rest are summed into one.
const TABLE_ROWS: usize = 12;

/// Samples further apart than this don't join into one span (a pause, a sleeping laptop).
fn max_gap() -> TimeDelta {
    TimeDelta::from_std(activity::SAMPLE * 3).expect("small")
}

/// The judge's view of the current cycle: what was in front, and what it said.
struct Watch {
    session: String,
    cycle: u32,
    spans: Vec<Span>,
    /// How many of `spans` are in the store. The last one is still growing while working.
    saved: usize,
    /// Working seconds and wall-clock time at the last check (or when watching began).
    checked_worked: i64,
    checked_at: Timestamp,
    verdicts: Vec<VerdictView>,
    checking: bool,
    /// Why the front window can't be seen, from the last sample.
    sample_error: Option<String>,
    /// Why the last check failed.
    judge_error: Option<String>,
}

impl Watch {
    fn new(store: &Store, session: &str, cycle: u32, worked: i64, now: Timestamp) -> Watch {
        fn load<T>(what: &str, r: Result<Vec<T>>) -> Vec<T> {
            r.unwrap_or_else(|e| {
                tracing::warn!("could not load this cycle's {what}: {e:#}");
                Vec::new()
            })
        }
        let spans = load("activity", store.spans(session, cycle));
        Watch {
            session: session.to_string(),
            cycle,
            saved: spans.len(),
            spans,
            checked_worked: worked,
            checked_at: now,
            verdicts: load("verdicts", store.verdicts(session, cycle)),
            checking: false,
            sample_error: None,
            judge_error: None,
        }
    }

    /// Fold one sample in. Time between two samples goes to the earlier window.
    fn record(&mut self, store: &Store, sample: Sample) {
        let window = match sample.window {
            Ok(window) => window,
            Err(e) => {
                if self.sample_error.as_deref() != Some(e.as_str()) {
                    tracing::warn!("{e}");
                }
                self.sample_error = Some(e);
                return;
            }
        };
        self.sample_error = None;
        let at = sample.at;
        let fresh = self.spans.last().is_some_and(|last| at - last.end <= max_gap() && self.saved < self.spans.len());
        if fresh {
            let last = self.spans.last_mut().expect("checked");
            last.end = at;
            if window.as_ref().is_some_and(|w| w.app == last.app && w.title == last.title) {
                return;
            }
        }
        self.save_open(store);
        if let Some(w) = window {
            tracing::info!(app = %w.app, title = %w.title, "front window");
            self.spans.push(Span { app: w.app, title: w.title, start: at, end: at });
        }
    }

    /// Store the growing span, if any; the next sample starts a new one.
    fn save_open(&mut self, store: &Store) {
        for span in &self.spans[self.saved..] {
            if let Err(e) = store.add_span(&self.session, self.cycle, span) {
                tracing::warn!("could not save activity: {e:#}");
            }
        }
        self.saved = self.spans.len();
    }

    fn view(&self) -> JudgeView {
        JudgeView {
            verdict: self.verdicts.last().cloned(),
            error: self.judge_error.clone().or_else(|| self.sample_error.clone()),
            checking: self.checking,
        }
    }
}

/// The sharpener on one cycle's target.
struct TargetCheck {
    session: String,
    cycle: u32,
    view: TargetCheckView,
}

/// Longest note kept, in characters.
const NOTE_MAX: usize = 2000;

/// Messages from the actor's own helpers.
enum Internal {
    Sample(Sample),
    Judged { session: String, cycle: u32, at: Timestamp, result: Result<Verdict, String> },
    Sharpened { session: String, cycle: u32, target: String, result: Result<TargetVerdict, String> },
}

pub struct Daemon {
    state: State,
    store: Store,
    config_path: PathBuf,
    judge: JudgeConfig,
    browser: BrowserConfig,
    /// The browser extension's latest report.
    tab: Option<Tab>,
    watch: Option<Watch>,
    target_check: Option<TargetCheck>,
    notes: Vec<Note>,
    updates: broadcast::Sender<Response>,
    tracking: watch::Sender<bool>,
    internal: mpsc::UnboundedSender<Internal>,
    internal_rx: Option<mpsc::UnboundedReceiver<Internal>>,
}

type Job = (Request, oneshot::Sender<Response>);

impl Daemon {
    /// Restores any open session from the store.
    pub fn new(store: Store, config_path: PathBuf) -> Result<Daemon> {
        let events = store.open_session_events().context("loading the open session")?;
        let state = State::replay(&events);
        if let Some(s) = &state.session {
            tracing::info!(session = %s.id, phase = %s.phase, cycle = s.cycle, "restored session");
        }
        let judge = JudgeConfig::load(&config_path).unwrap_or_else(|e| {
            tracing::warn!("judge settings: {e}; the judge is off");
            JudgeConfig::default()
        });
        let browser = BrowserConfig::load(&config_path).unwrap_or_else(|e| {
            tracing::warn!("browser settings: {e}; blocking the default sites");
            BrowserConfig::default()
        });
        let notes = store.notes().context("loading the inbox")?;
        let (updates, _) = broadcast::channel(256);
        let (internal, internal_rx) = mpsc::unbounded_channel();
        let mut daemon = Daemon {
            state,
            store,
            config_path,
            judge,
            browser,
            tab: None,
            watch: None,
            target_check: None,
            notes,
            updates,
            tracking: watch::Sender::new(false),
            internal,
            internal_rx: Some(internal_rx),
        };
        daemon.follow_cycle(Utc::now());
        Ok(daemon)
    }

    fn snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot::of(&self.state, Utc::now());
        snapshot.judge = self.judge_view(snapshot.phase);
        snapshot.browser = self.browser_view(snapshot.phase).map(Box::new);
        snapshot.target_check = self
            .target_check
            .as_ref()
            .filter(|_| snapshot.phase == Phase::CyclePrep)
            .map(|c| Box::new(c.view.clone()));
        snapshot.notes = self.notes.clone();
        snapshot
    }

    fn browser_view(&self, phase: Phase) -> Option<BrowserView> {
        let target = self.state.session.as_ref().and_then(|s| s.target()).map(str::to_string);
        self.browser.view(phase, target)
    }

    fn judge_view(&self, phase: Phase) -> Option<Box<JudgeView>> {
        let watch = self.watch.as_ref()?;
        let shown = match phase {
            Phase::Working => self.judge.enabled || !watch.verdicts.is_empty(),
            Phase::CycleReview => !watch.verdicts.is_empty(),
            _ => false,
        };
        shown.then(|| Box::new(watch.view()))
    }

    fn handle(&mut self, request: Request) -> Response {
        match request {
            Request::GetSettings => self.settings_response(self.read_settings()),
            Request::SetSettings { settings } => {
                let saved = self.save_settings(&settings);
                self.settings_response(saved)
            }
            Request::History { from, to } => match self.store.history(from, to) {
                Ok(sessions) => Response::History { sessions },
                Err(e) => Response::Error { message: format!("{e:#}") },
            },
            request => match self.try_handle(request) {
                Ok(snapshot) => Response::Ok { snapshot },
                Err(e) => Response::Error { message: format!("{e:#}") },
            },
        }
    }

    fn settings_response(&self, settings: Result<Settings>) -> Response {
        match settings {
            Ok(settings) => {
                Response::Settings { settings, config_path: self.config_path.display().to_string() }
            }
            Err(e) => Response::Error { message: format!("{e:#}") },
        }
    }

    fn config_text(&self) -> Result<String> {
        match std::fs::read_to_string(&self.config_path) {
            Ok(text) => Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.config_path.display())),
        }
    }

    fn read_settings(&self) -> Result<Settings> {
        Ok(Settings::parse(&self.config_text()?)?)
    }

    /// Write `settings` into the config file (keeping the rest of it) and start using the
    /// judge's at once.
    fn save_settings(&mut self, settings: &Settings) -> Result<Settings> {
        settings.judge.validate()?;
        let text = settings.write_into(&self.config_text()?)?;
        write_private(&self.config_path, &text, settings.judge.api_key().is_some())?;
        let saved = Settings::parse(&text)?;
        tracing::info!(path = %self.config_path.display(), judge = saved.judge.enabled, "settings saved");
        self.judge = saved.judge.clone();
        self.reload_browser();
        self.follow_cycle(Utc::now());
        self.maybe_sharpen();
        self.broadcast(vec![]);
        Ok(saved)
    }

    fn try_handle(&mut self, request: Request) -> Result<Snapshot> {
        let command = match request {
            Request::Status | Request::Subscribe => return Ok(self.snapshot()),
            Request::BrowserTab { url, title } => {
                if self.tab.as_ref().is_none_or(|t| t.url != url) {
                    tracing::info!(url = %url, title = %title, "browser tab");
                }
                self.tab = Some(Tab { url, title, at: Utc::now() });
                return Ok(self.snapshot());
            }
            Request::Note { text } => {
                self.add_note(&text)?;
                return Ok(self.snapshot());
            }
            Request::ClearNotes { id } => {
                self.store.clear_notes(id).context("clearing the inbox")?;
                self.notes = self.store.notes()?;
                self.broadcast(vec![]);
                return Ok(self.snapshot());
            }
            Request::DeleteSession { id } => {
                if self.state.session.as_ref().is_some_and(|s| s.id == id) {
                    anyhow::bail!("this session is still running; end it first");
                }
                self.store.delete_session(&id).context("deleting the session")?;
                tracing::info!(session = %id, "session deleted");
                return Ok(self.snapshot());
            }
            Request::Start { cycles } => {
                // Read the config fresh so edits apply to the next session.
                let config = Config::load(&self.config_path)?;
                Command::Start {
                    session_id: uuid::Uuid::now_v7().to_string(),
                    planned_cycles: cycles.or(config.default_cycles),
                    config,
                }
            }
            Request::Answer { question_id, value } => Command::Answer { question_id, value },
            Request::Next => Command::Next,
            Request::Pause => Command::Pause,
            Request::Resume => Command::Resume,
            Request::SetCycles { cycles } => Command::SetPlannedCycles(cycles),
            Request::SetDurations { work_secs, break_secs } => Command::SetDurations { work_secs, break_secs },
            Request::End => Command::End,
            Request::GetSettings | Request::SetSettings { .. } | Request::History { .. } => {
                unreachable!("handled in `handle`")
            }
            Request::CheckJudge { .. } => anyhow::bail!("check_judge is answered by the connection"),
        };
        let events = state::handle(&self.state, &command, Utc::now())?;
        self.commit(events)?;
        Ok(self.snapshot())
    }

    fn tick(&mut self) {
        let now = Utc::now();
        let events = state::tick(&self.state, now);
        if !events.is_empty()
            && let Err(e) = self.commit(events)
        {
            tracing::error!("failed to record timer event: {e:#}");
        }
        self.maybe_judge(now);
    }

    /// Persist, then apply, then notify. If persisting fails the state is untouched.
    fn commit(&mut self, events: Vec<Event>) -> Result<()> {
        let session_id = match (&self.state.session, events.first().map(|e| &e.kind)) {
            (Some(s), _) => s.id.clone(),
            (None, Some(EventKind::SessionStarted { session_id, .. })) => session_id.clone(),
            (None, _) => anyhow::bail!("events without a session"),
        };
        self.store.append(&session_id, &events).context("saving to the database")?;
        for event in &events {
            tracing::info!(detail = %serde_json::to_string(&event.kind)?, "{}", event.kind.name());
            state::apply(&mut self.state, event);
            if let (EventKind::TimeUp { timer }, Some(session)) = (&event.kind, &self.state.session) {
                let (title, body) = notify::time_up(session, *timer);
                notify::spawn(title, body);
            }
            if matches!(event.kind, EventKind::WorkStarted { .. }) {
                // Pick up hand edits to `[judge]` at the start of each cycle.
                match JudgeConfig::load(&self.config_path) {
                    Ok(judge) => self.judge = judge,
                    Err(e) => tracing::warn!("judge settings: {e}; keeping the previous ones"),
                }
                if !self.judge.enabled {
                    tracing::info!("the AI judge is off: windows aren't watched this cycle");
                }
                self.reload_browser();
            }
        }
        self.follow_cycle(Utc::now());
        self.maybe_sharpen();
        self.broadcast(events);
        Ok(())
    }

    fn add_note(&mut self, text: &str) -> Result<()> {
        let text = text.trim();
        anyhow::ensure!(!text.is_empty(), "the note is empty");
        let text: String = text.chars().take(NOTE_MAX).collect();
        let session = self.state.session.as_ref();
        let cycle = session.map(|s| s.cycle).filter(|c| *c > 0);
        self.store.add_note(&text, Utc::now(), session.map(|s| s.id.as_str()), cycle).context("saving the note")?;
        self.notes = self.store.notes()?;
        tracing::info!(notes = self.notes.len(), "note parked");
        self.broadcast(vec![]);
        Ok(())
    }

    /// Check the cycle's target if it's new or changed (during cycle prep, judge on).
    fn maybe_sharpen(&mut self) {
        let current = self.state.session.as_ref().filter(|s| s.phase == Phase::CyclePrep && self.judge.sharpens());
        let Some((session, target)) = current.and_then(|s| Some((s, s.target()?))) else {
            self.target_check = None;
            return;
        };
        let same = self.target_check.as_ref().is_some_and(|c| {
            c.session == session.id && c.cycle == session.cycle && c.view.target == target
        });
        if same {
            return;
        }
        let brief = TargetBrief::of(session, target);
        let (session_id, cycle, target) = (session.id.clone(), session.cycle, target.to_string());
        self.target_check = Some(TargetCheck {
            session: session_id.clone(),
            cycle,
            view: TargetCheckView { target: target.clone(), checking: true, verdict: None, error: None },
        });
        tracing::info!("checking the cycle target");
        let (judge, reply) = (self.judge.clone(), self.internal.clone());
        tokio::spawn(
            async move {
                let result = judge::sharpen(&judge, &brief).await;
                let _ = reply.send(Internal::Sharpened { session: session_id, cycle, target, result });
            }
            .in_current_span(),
        );
    }

    fn on_sharpened(&mut self, session: String, cycle: u32, target: String, result: Result<TargetVerdict, String>) {
        let Some(check) = self
            .target_check
            .as_mut()
            .filter(|c| c.session == session && c.cycle == cycle && c.view.target == target)
        else {
            return; // The target changed or prep is over.
        };
        check.view.checking = false;
        match result {
            Ok(v) => {
                tracing::info!(concrete = v.concrete, reason = %v.reason, "target check");
                check.view.verdict = Some(v);
            }
            Err(e) => {
                tracing::warn!("target check: {e}");
                check.view.error = Some(e);
            }
        }
        self.broadcast(vec![]);
    }

    /// Pick up edits to `[browser]` (each cycle, and when settings are saved).
    fn reload_browser(&mut self) {
        match BrowserConfig::load(&self.config_path) {
            Ok(browser) => self.browser = browser,
            Err(e) => tracing::warn!("browser settings: {e}; keeping the previous ones"),
        }
    }

    fn broadcast(&self, events: Vec<Event>) {
        // No subscribers is fine.
        let _ = self.updates.send(Response::Update { events, snapshot: self.snapshot() });
    }

    /// Keep the watch on the current cycle (working or in its review), and sample only
    /// while working, unpaused, with the judge on.
    fn follow_cycle(&mut self, now: Timestamp) {
        let current = self.state.session.as_ref().and_then(|s| {
            matches!(s.phase, Phase::Working | Phase::CycleReview).then_some((s.id.as_str(), s.cycle))
        });
        let same = matches!((&self.watch, current), (Some(w), Some((id, cycle))) if w.session == id && w.cycle == cycle);
        if !same {
            if let Some(mut old) = self.watch.take() {
                old.save_open(&self.store);
            }
            if let Some((id, cycle)) = current {
                self.watch = Some(Watch::new(&self.store, id, cycle, self.worked_secs(now).unwrap_or(0), now));
            }
        }
        let timer = self.state.session.as_ref().and_then(|s| s.timer.as_ref());
        let working = self.state.phase() == Phase::Working && timer.is_some_and(|t| !t.is_paused());
        let tracking = working && self.judge.enabled;
        if !tracking && let Some(watch) = &mut self.watch {
            // Close the growing span: the next sample (after a resume) starts a new one.
            watch.save_open(&self.store);
        }
        if self.tracking.send_if_modified(|on| std::mem::replace(on, tracking) != tracking) {
            let what = if tracking { "watching the front window" } else { "stopped watching the front window" };
            tracing::info!(every = ?activity::SAMPLE, "{what}");
        }
    }

    fn worked_secs(&self, now: Timestamp) -> Option<i64> {
        let session = self.state.session.as_ref()?;
        let timer = session.timer.as_ref().filter(|_| session.phase == Phase::Working)?;
        Some(timer.elapsed(now).num_seconds())
    }

    fn on_internal(&mut self, message: Internal) {
        match message {
            Internal::Sample(mut sample) => {
                if let Ok(Some(window)) = sample.window {
                    sample.window = Ok(Some(browser::refine(window.normalized(), self.tab.as_ref(), sample.at)));
                }
                if *self.tracking.borrow()
                    && let Some(watch) = &mut self.watch
                {
                    let had_error = watch.sample_error.clone();
                    watch.record(&self.store, sample);
                    if watch.sample_error != had_error {
                        self.broadcast(vec![]);
                    }
                }
            }
            Internal::Judged { session, cycle, at, result } => self.on_verdict(session, cycle, at, result),
            Internal::Sharpened { session, cycle, target, result } => {
                self.on_sharpened(session, cycle, target, result)
            }
        }
    }

    /// Ask the judge if a check is due: every `judge.interval` of working time.
    fn maybe_judge(&mut self, now: Timestamp) {
        if !*self.tracking.borrow() {
            return;
        }
        let (Some(worked), Some(session)) = (self.worked_secs(now), self.state.session.as_ref()) else { return };
        let Some(watch) = self.watch.as_mut() else { return };
        let interval = self.judge.interval.as_secs() as i64;
        if watch.checking || worked - watch.checked_worked < interval {
            return;
        }
        let since = watch.checked_at;
        let started = session.timer.as_ref().map_or(since, |t| t.started_at);
        let brief = Brief {
            session: Brief::answers(session, spotter_core::QuestionSet::SessionPrep),
            cycle: Brief::answers(session, spotter_core::QuestionSet::CyclePrep),
            cycle_no: session.cycle,
            planned_cycles: session.planned_cycles,
            worked_secs: worked,
            planned_secs: session.timer.as_ref().map_or(0, |t| t.planned.num_seconds()),
            window_secs: worked - watch.checked_worked,
            recent: judging::summarize(&watch.spans, since, now, TABLE_ROWS),
            earlier: judging::by_app(&watch.spans, started, since),
            previous: watch.verdicts.clone(),
        };
        watch.checked_worked = worked;
        watch.checked_at = now;
        if brief.recent.is_empty() && watch.sample_error.is_some() {
            // Nothing to judge on, and the reason is already on show.
            return;
        }
        watch.checking = true;
        tracing::info!(rows = brief.recent.len(), "asking the judge");

        let (judge, reply) = (self.judge.clone(), self.internal.clone());
        let (session, cycle) = (watch.session.clone(), watch.cycle);
        tokio::spawn(
            async move {
                let result = judge::ask(&judge, &brief).await;
                let _ = reply.send(Internal::Judged { session, cycle, at: Utc::now(), result });
            }
            .in_current_span(),
        );
        self.broadcast(vec![]);
    }

    fn on_verdict(&mut self, session: String, cycle: u32, at: Timestamp, result: Result<Verdict, String>) {
        let Some(watch) = self.watch.as_mut().filter(|w| w.session == session && w.cycle == cycle) else {
            tracing::info!("the judge answered after its cycle ended; dropped");
            return;
        };
        watch.checking = false;
        match result {
            Ok(v) => {
                tracing::info!(status = ?v.status, reason = %v.reason, "judge: {}", v.message);
                let verdict = VerdictView { at, status: v.status, message: v.message, reason: v.reason };
                if let Err(e) = self.store.add_verdict(&session, cycle, &verdict) {
                    tracing::warn!("could not save the verdict: {e:#}");
                }
                if self.judge.notify && self.state.phase() == Phase::Working {
                    notify::spawn(format!("Spotter · {}", verdict.status), verdict.message.clone());
                }
                watch.verdicts.push(verdict);
                watch.judge_error = None;
            }
            Err(e) => {
                tracing::warn!("judge: {e}");
                watch.judge_error = Some(e);
            }
        }
        self.broadcast(vec![]);
    }

    /// Tags every log line with the current cycle, like a request id.
    fn cycle_span(&self) -> tracing::Span {
        match &self.state.session {
            Some(s) if s.cycle > 0 => tracing::info_span!("cycle", n = s.cycle),
            _ => tracing::Span::none(),
        }
    }

    async fn run(mut self, mut jobs: mpsc::Receiver<Job>) {
        let mut internal = self.internal_rx.take().expect("run once");
        let (samples_tx, mut samples) = mpsc::unbounded_channel();
        activity::spawn_sampler(self.tracking.subscribe(), idle::spawn(), samples_tx);
        // A restart during cycle prep checks the target again.
        self.maybe_sharpen();
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                job = jobs.recv() => match job {
                    Some((request, reply)) => { let _ = reply.send(self.cycle_span().in_scope(|| self.handle(request))); }
                    None => break,
                },
                Some(sample) = samples.recv() => self.cycle_span().in_scope(|| self.on_internal(Internal::Sample(sample))),
                Some(message) = internal.recv() => self.cycle_span().in_scope(|| self.on_internal(message)),
                _ = ticker.tick() => self.cycle_span().in_scope(|| self.tick()),
            }
        }
        if let Some(watch) = &mut self.watch {
            watch.save_open(&self.store);
        }
    }
}

/// Replace `path` with `text` through a temporary file, so a crash never leaves half a
/// config. `private`: the file holds a secret (the API key), so only the user may read it.
fn write_private(path: &Path, text: &str, private: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    let mode = match std::fs::metadata(path) {
        Ok(meta) if !private => meta.permissions().mode() & 0o777,
        _ if private => 0o600,
        _ => 0o644,
    };
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// A cheap, cloneable handle for talking to the actor.
#[derive(Clone)]
pub struct Handle {
    jobs: mpsc::Sender<Job>,
    updates: broadcast::Sender<Response>,
}

impl Handle {
    pub async fn request(&self, request: Request) -> Response {
        let (tx, rx) = oneshot::channel();
        if self.jobs.send((request, tx)).await.is_err() {
            return Response::Error { message: "daemon is shutting down".into() };
        }
        rx.await.unwrap_or(Response::Error { message: "daemon is shutting down".into() })
    }
}

/// Start the actor task.
pub fn spawn(daemon: Daemon) -> Handle {
    let (jobs, rx) = mpsc::channel(64);
    let handle = Handle { jobs, updates: daemon.updates.clone() };
    tokio::spawn(daemon.run(rx));
    handle
}

/// Bind the socket, refusing to start if another daemon is already listening on it.
pub fn bind(path: &Path) -> Result<UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        set_mode(dir, 0o700)?;
    }
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            anyhow::bail!("spotterd is already running (socket {})", path.display());
        }
        std::fs::remove_file(path).with_context(|| format!("removing stale socket {}", path.display()))?;
    }
    let listener = UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    set_mode(path, 0o600)?;
    Ok(listener)
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("setting permissions on {}", path.display()))
}

/// Accept connections forever.
pub async fn serve(listener: UnixListener, handle: Handle) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let handle = handle.clone();
        tokio::spawn(async move {
            if let Err(e) = connection(stream, handle).await {
                tracing::debug!("connection closed: {e:#}");
            }
        });
    }
}

async fn connection(stream: UnixStream, handle: Handle) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let request = match serde_json::from_str::<Request>(&line) {
            Ok(r) => r,
            Err(e) => {
                send(&mut write, &Response::Error { message: format!("bad request: {e}") }).await?;
                continue;
            }
        };
        if let Request::CheckJudge { judge: config } = &request {
            let (ok, message) = judge::check(config).await;
            send(&mut write, &Response::JudgeCheck { ok, message }).await?;
            continue;
        }
        if request == Request::Subscribe {
            // Subscribe before taking the snapshot so no update is missed in between.
            let mut updates = handle.updates.subscribe();
            send(&mut write, &handle.request(Request::Status).await).await?;
            loop {
                let update = match updates.recv().await {
                    Ok(update) => update,
                    // Too slow to keep up: skip ahead to the current state.
                    Err(broadcast::error::RecvError::Lagged(_)) => match handle.request(Request::Status).await {
                        Response::Ok { snapshot } => Response::Update { events: vec![], snapshot },
                        other => other,
                    },
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                };
                send(&mut write, &update).await?;
            }
        }
        send(&mut write, &handle.request(request).await).await?;
    }
    Ok(())
}

async fn send(write: &mut tokio::net::unix::OwnedWriteHalf, response: &Response) -> Result<()> {
    let mut line = serde_json::to_string(response)?;
    line.push('\n');
    write.write_all(line.as_bytes()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use spotter_core::judge::ActiveWindow;

    use super::*;

    fn sample(secs: i64, app: Option<&str>) -> Sample {
        let at = Utc.with_ymd_and_hms(2026, 12, 15, 10, 0, 0).unwrap() + TimeDelta::seconds(secs);
        Sample { at, window: Ok(app.map(|a| ActiveWindow { app: a.into(), title: format!("{a} window") })) }
    }

    #[test]
    fn samples_fold_into_spans() {
        let mut store = Store::open_in_memory().unwrap();
        let t0 = sample(0, None).at;
        store
            .append("s", &state::handle(&State::default(), &Command::Start {
                session_id: "s".into(),
                config: Config::default(),
                planned_cycles: None,
            }, t0)
            .unwrap())
            .unwrap();
        let mut w = Watch::new(&store, "s", 1, 0, t0);
        for (secs, app) in [(0, "Code"), (5, "Code"), (10, "firefox"), (15, "Code")] {
            w.record(&store, sample(secs, Some(app)));
        }
        // A long gap (paused, asleep): Code doesn't stretch across it.
        w.record(&store, sample(120, Some("Code")));
        w.record(&store, sample(125, None));
        w.record(&store, Sample { at: sample(130, None).at, window: Err("can't see".into()) });
        assert_eq!(w.sample_error.as_deref(), Some("can't see"));

        let got: Vec<(&str, i64, i64)> = w
            .spans
            .iter()
            .map(|s| (s.app.as_str(), (s.start - t0).num_seconds(), (s.end - t0).num_seconds()))
            .collect();
        assert_eq!(got, vec![("Code", 0, 10), ("firefox", 10, 15), ("Code", 15, 15), ("Code", 120, 125)]);
        assert_eq!(w.saved, 4, "all closed spans are stored");
        assert_eq!(store.spans("s", 1).unwrap(), w.spans);
    }
}
