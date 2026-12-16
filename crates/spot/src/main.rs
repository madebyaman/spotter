use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use anyhow::{Result, bail};
use chrono::Local;
use clap::{Parser, Subcommand};
use spotter_client::{Client, Snapshot};
use spotter_core::config::QuestionKind;
use spotter_core::protocol::{QuestionView, SessionView, TimerView};
use spotter_core::sharpen::TargetCheckView;
use spotter_core::state::{Event, EventKind, Phase, TimerKind};

/// Drive spotterd: Ultraworking-style work cycles.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// spotterd socket [env: SPOTTER_SOCKET]
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the current phase, timer and questions (default)
    Status {
        /// Print the raw snapshot as JSON (e.g. for a Waybar module)
        #[arg(long)]
        json: bool,
    },
    /// Start a session
    Start {
        /// Number of cycles to plan; omit for an open-ended session
        #[arg(long, short)]
        cycles: Option<u32>,
    },
    /// Answer the current questions interactively, or one with ID and VALUE
    Answer {
        id: Option<String>,
        value: Option<String>,
        /// Interactive mode: revisit questions that already have an answer
        #[arg(long)]
        all: bool,
        /// Interactive mode: don't offer to move on afterwards
        #[arg(long)]
        stay: bool,
    },
    /// Move to the next phase (finish prep, stop working, end the break...)
    Next,
    /// Pause the work or break timer
    Pause,
    /// Resume a paused timer
    Resume,
    /// Change the planned number of cycles ("none" for open-ended)
    Cycles { cycles: String },
    /// Change this session's work and/or break length, e.g. `--work 50m --break 10m`
    /// (applies from the next timer started)
    Durations {
        #[arg(long, value_parser = humantime::parse_duration)]
        work: Option<std::time::Duration>,
        #[arg(long = "break", value_parser = humantime::parse_duration)]
        break_: Option<std::time::Duration>,
    },
    /// End the session (after reviewing the current cycle, if working)
    End,
    /// Open the Spotter window (spotter-ui)
    Open,
    /// Park a thought in the distraction inbox, e.g. `spot note look up tokio-console`
    Note {
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// List the parked thoughts, or clear them with `--clear ID` / `--clear all`
    Inbox {
        #[arg(long, value_name = "ID|all")]
        clear: Option<String>,
    },
    /// Open the floating capturer (bind it to a key, e.g. in Hyprland)
    Capture,
    /// Open the settings window: session defaults and the AI judge
    Settings,
    /// Open the logs window: what spotterd and the browser extension are doing
    Logs {
        /// Print the log directory instead (JSON lines, one file a day)
        #[arg(long)]
        dir: bool,
    },
    /// Stream a status line for a bar: plain text, or Waybar JSON with --waybar
    Bar {
        /// Print Waybar custom-module JSON (`"return-type": "json"`)
        #[arg(long)]
        waybar: bool,
    },
    /// One-click control for bars: acts while working or on break, otherwise opens the
    /// window (where the next step is a form)
    Click {
        #[arg(value_enum)]
        action: ClickAction,
    },
    /// What got done: each session as Markdown, with totals
    Report {
        /// day (today), week (the last 7 days) or month (the last 30)
        #[arg(value_enum, default_value = "day")]
        range: ReportRange,
    },
    /// Follow events as they happen
    Watch {
        /// Print raw updates as JSON lines
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ReportRange {
    Day,
    Week,
    Month,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ClickAction {
    /// Move on (stop working / end the break)
    Next,
    /// Pause or resume the timer
    Pause,
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("spot: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    // The window connects (and reconnects) by itself, so it needs no daemon to open.
    let socket = cli.socket.clone().unwrap_or_else(spotter_core::paths::socket_file);
    match cli.command {
        Some(Cmd::Open) => return open(cli.socket.as_deref()),
        Some(Cmd::Capture) => return spotter_client::open_capture(cli.socket.as_deref()).map_err(anyhow::Error::msg),
        Some(Cmd::Settings) => {
            return spotter_client::open_settings(cli.socket.as_deref()).map_err(anyhow::Error::msg);
        }
        Some(Cmd::Logs { dir: true }) => {
            println!("{}", spotter_core::paths::log_dir().display());
            return Ok(());
        }
        Some(Cmd::Logs { dir: false }) => {
            return spotter_client::open_logs(cli.socket.as_deref()).map_err(anyhow::Error::msg);
        }
        Some(Cmd::Bar { waybar }) => return bar(socket, waybar),
        Some(Cmd::Click { action }) => return click(&socket, cli.socket.as_deref(), action),
        _ => {}
    }
    let connect = || -> Result<Client> {
        Ok(match &cli.socket {
            Some(path) => Client::connect_to(path)?,
            None => Client::connect()?,
        })
    };
    let mut client = connect()?;
    match cli.command.unwrap_or(Cmd::Status { json: false }) {
        Cmd::Status { json: true } => println!("{}", serde_json::to_string_pretty(&client.status()?)?),
        Cmd::Status { json: false } => print_status(&client.status()?),
        Cmd::Start { cycles } => print_status(&client.start(cycles)?),
        Cmd::Next => print_status(&client.next()?),
        Cmd::Pause => print_status(&client.pause()?),
        Cmd::Resume => print_status(&client.resume()?),
        Cmd::End => print_status(&client.end()?),
        Cmd::Cycles { cycles } => {
            let cycles = match cycles.as_str() {
                "none" | "open" => None,
                n => Some(n.parse().map_err(|_| anyhow::anyhow!("expected a number or \"none\""))?),
            };
            print_status(&client.set_cycles(cycles)?)
        }
        Cmd::Answer { id: Some(id), value: Some(value), .. } => print_status(&client.answer(&id, &value)?),
        Cmd::Answer { id: Some(_), value: None, .. } => bail!("give a VALUE, or no arguments to answer interactively"),
        Cmd::Answer { id: None, all, stay, .. } => answer_interactively(&mut client, all, stay)?,
        Cmd::Watch { json } => watch(client, json)?,
        Cmd::Report { range } => report(&mut client, range)?,
        Cmd::Durations { work, break_ } => {
            if work.is_none() && break_.is_none() {
                bail!("give --work and/or --break");
            }
            let secs = |d: Option<std::time::Duration>| d.map(|d| d.as_secs());
            print_status(&client.set_durations(secs(work), secs(break_))?)
        }
        Cmd::Note { text } => {
            let snap = client.note(&text.join(" "))?;
            println!("Parked. {} in the inbox.", thoughts(snap.notes.len()));
        }
        Cmd::Inbox { clear: None } => print_inbox(&client.status()?),
        Cmd::Inbox { clear: Some(which) } => {
            let id = match which.as_str() {
                "all" => None,
                n => Some(n.parse().map_err(|_| anyhow::anyhow!("expected a note ID or \"all\""))?),
            };
            print_inbox(&client.clear_notes(id)?)
        }
        Cmd::Open | Cmd::Settings | Cmd::Logs { .. } | Cmd::Bar { .. } | Cmd::Click { .. } | Cmd::Capture => {
            unreachable!("handled before connecting")
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------- report

fn report(client: &mut Client, range: ReportRange) -> Result<()> {
    use spotter_core::report;
    let days = match range {
        ReportRange::Day => 1,
        ReportRange::Week => 7,
        ReportRange::Month => 30,
    };
    let today = Local::now().date_naive();
    let midnight = |d: chrono::NaiveDate| {
        d.and_hms_opt(0, 0, 0).and_then(|t| t.and_local_timezone(Local).earliest()).map(|t| t.to_utc())
    };
    let (Some(from), Some(to)) = (midnight(today - chrono::Days::new(days - 1)), midnight(today.succ_opt().unwrap_or(today)))
    else {
        bail!("couldn't work out the dates");
    };
    let sessions: Vec<_> = client.history(from, to)?.into_iter().filter(|s| s.totals().cycles > 0).collect();
    if sessions.is_empty() {
        println!("Nothing done yet in this range.");
        return Ok(());
    }
    let t = report::totals(&sessions);
    let rate = t.hit_rate().map(|r| format!(" · {:.0}% of targets hit", r * 100.0)).unwrap_or_default();
    println!("# {} focused · {} cycles in {} sessions{rate}\n", report::duration(t.worked_secs), t.cycles, t.sessions);
    for s in &sessions {
        let day = s.started_at.with_timezone(&Local).format("%a %-d %b, %H:%M").to_string();
        println!("{}", s.markdown(&day));
    }
    Ok(())
}

// ---------------------------------------------------------------------------- open

fn open(socket: Option<&std::path::Path>) -> Result<()> {
    spotter_client::open_window(socket).map_err(anyhow::Error::msg)
}

// ---------------------------------------------------------------------------- bar

/// Print a line on every change and every second while a timer runs. Never exits on its
/// own: a bar keeps it running and it shows "offline" while the daemon is away.
fn bar(socket: PathBuf, waybar: bool) -> Result<()> {
    use std::sync::mpsc;
    use std::time::Duration;
    use spotter_client::{Followed, bar};

    let (tx, rx) = mpsc::channel();
    spotter_client::follow(socket, move |event| tx.send(event).is_ok());

    let mut latest: Option<Followed> = None;
    let mut last_line = String::new();
    let mut out = std::io::stdout().lock();
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(event) => latest = Some(event),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the daemon link stopped"),
        }
        let status = match &latest {
            None => continue,
            Some(Followed::Snapshot(live)) => bar::status(live),
            Some(Followed::Down(reason)) => bar::offline(reason),
        };
        let line = if waybar {
            serde_json::json!({
                "text": status.text,
                "tooltip": status.tooltip,
                "class": status.classes(),
                "alt": status.phase,
            })
            .to_string()
        } else {
            status.text
        };
        if line != last_line {
            // A closed pipe means the bar went away: stop quietly.
            if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                return Ok(());
            }
            last_line = line;
        }
    }
}

fn click(socket: &std::path::Path, socket_arg: Option<&std::path::Path>, action: ClickAction) -> Result<()> {
    // No daemon: the window explains that better than a bar can.
    let Ok(mut client) = Client::connect_to(socket) else { return open(socket_arg) };
    let snap = client.status()?;
    if spotter_client::bar::needs_window(snap.phase) {
        return open(socket_arg);
    }
    match action {
        ClickAction::Next => client.next()?,
        ClickAction::Pause if snap.session.as_ref().and_then(|s| s.timer.as_ref()).is_some_and(|t| t.paused) => {
            client.resume()?
        }
        ClickAction::Pause => client.pause()?,
    };
    Ok(())
}

// ---------------------------------------------------------------------------- inbox

fn thoughts(n: usize) -> String {
    if n == 1 { "1 thought".into() } else { format!("{n} thoughts") }
}

fn print_inbox(snap: &Snapshot) {
    if snap.notes.is_empty() {
        println!("The inbox is empty. Park a thought with `spot note ...`.");
        return;
    }
    for n in &snap.notes {
        let at = n.at.with_timezone(&Local).format("%a %H:%M");
        let cycle = n.cycle.map(|c| format!(", cycle {c}")).unwrap_or_default();
        println!("{:>4}  {}  ({at}{cycle})", n.id, n.text);
    }
    println!("\n`spot inbox --clear ID` · `spot inbox --clear all`");
}

// ---------------------------------------------------------------------------- status

fn print_status(snap: &Snapshot) {
    let Some(s) = &snap.session else {
        println!("Idle. Start a session with `spot start [--cycles N]`.");
        print_inbox_hint(snap);
        return;
    };
    println!("{}", headline(snap.phase, s));
    if let Some(t) = &s.timer {
        println!("  {}", timer_line(t));
    }
    if s.ending && snap.phase == Phase::CycleReview {
        println!("  Ending: the debrief comes after this review.");
    }
    if let Some(judge) = &snap.judge {
        match &judge.verdict {
            Some(v) => {
                let at = v.at.with_timezone(&Local).format("%H:%M");
                println!("  Judge ({at}): {}. {}", v.status, v.message);
            }
            None if judge.checking => println!("  Judge: checking in…"),
            None => {}
        }
        if let Some(error) = &judge.error {
            println!("  Judge: {error}");
        }
    }
    if let Some(check) = &snap.target_check {
        print_target_check(check);
    }
    if matches!(snap.phase, Phase::Break | Phase::SessionDebrief) {
        print_inbox_hint(snap);
    }
    if !s.questions.is_empty() {
        println!();
        for q in &s.questions {
            let mark = if q.answer.is_some() { "✓" } else { "·" };
            println!("  {mark} [{}] {}", q.id, q.prompt);
            if let Some(a) = &q.answer {
                println!("      {a}");
            }
        }
    }
    println!();
    println!("{}", hint(snap.phase, s));
}

fn print_inbox_hint(snap: &Snapshot) {
    if !snap.notes.is_empty() {
        println!("  {} parked: `spot inbox`", thoughts(snap.notes.len()));
    }
}

fn print_target_check(check: &TargetCheckView) {
    match &check.verdict {
        _ if check.checking => println!("  Target: checking…"),
        Some(v) if v.concrete => println!("  Target: concrete."),
        Some(v) => {
            println!("  Target: vague. {}", v.message);
            if !v.suggestion.is_empty() {
                println!("    Try: {}", v.suggestion);
            }
        }
        None => {}
    }
    if let Some(error) = &check.error {
        println!("  Target check: {error}");
    }
}

fn headline(phase: Phase, s: &SessionView) -> String {
    let of = s.planned_cycles.map(|p| format!(" of {p}")).unwrap_or_default();
    match phase {
        Phase::SessionPrep => "Session prep".to_string(),
        Phase::SessionDebrief => format!("Session debrief ({})", cycles(s.completed_cycles)),
        _ => format!("{} · cycle {}{of}", capitalize(phase.label()), s.cycle),
    }
}

fn timer_line(t: &TimerView) -> String {
    let what = match t.kind {
        TimerKind::Work => "work",
        TimerKind::Break => "break",
    };
    let clock = if t.remaining_secs >= 0 {
        format!("{} {what} left", hms(t.remaining_secs))
    } else {
        format!("+{} over {what} time", hms(-t.remaining_secs))
    };
    let ends = t.ends_at.with_timezone(&Local).format("%H:%M");
    if t.paused { format!("{clock} (paused)") } else { format!("{clock} (ends {ends})") }
}

fn hint(phase: Phase, s: &SessionView) -> String {
    let next = s.next_phase.label();
    match phase {
        Phase::Working | Phase::Break => {
            let pause = if s.timer.as_ref().is_some_and(|t| t.paused) { "spot resume" } else { "spot pause" };
            format!("`spot next` → {next} · `{pause}` · `spot end`")
        }
        _ if s.questions.iter().any(|q| q.answer.is_none()) => {
            format!("`spot answer` to answer · `spot next` → {next}")
        }
        _ => format!("`spot next` → {next}"),
    }
}

fn cycles(n: u32) -> String {
    if n == 1 { "1 cycle".into() } else { format!("{n} cycles") }
}

fn hms(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------------------- answer

fn answer_interactively(client: &mut Client, all: bool, stay: bool) -> Result<()> {
    let snap = client.status()?;
    let Some(session) = &snap.session else { bail!("no session is running; `spot start` one first") };
    if session.questions.is_empty() {
        bail!("there are no questions during {}; `spot next` → {}", snap.phase, session.next_phase);
    }
    let pending: Vec<QuestionView> =
        session.questions.iter().filter(|q| all || q.answer.is_none()).cloned().collect();
    println!("{} (enter to skip)\n", headline(snap.phase, session));

    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut read = |prompt: &str| -> Result<Option<String>> {
        print!("{prompt}");
        std::io::stdout().flush()?;
        Ok(lines.next().transpose()?)
    };

    for q in &pending {
        loop {
            println!("{}", q.prompt);
            if let Some(a) = &q.answer {
                println!("  (current: {a})");
            }
            let prompt = match q.kind {
                QuestionKind::Choice => format!("  [{}] > ", q.options.join("/")),
                QuestionKind::Text => "  > ".to_string(),
            };
            let Some(input) = read(&prompt)? else { return Ok(()) }; // EOF
            let input = input.trim();
            if input.is_empty() {
                break;
            }
            let value = resolve_choice(q, input);
            match client.answer(&q.id, &value) {
                Ok(_) => break,
                Err(spotter_client::ClientError::Daemon(msg)) => println!("  {msg}"),
                Err(e) => return Err(e.into()),
            }
        }
        println!();
    }

    let mut snap = client.status()?;
    if snap.phase == Phase::CyclePrep {
        snap = sharpen_target(client, snap, &mut read)?;
    }
    let Some(session) = &snap.session else { return Ok(()) };
    if !stay && std::io::stdin().is_terminal() {
        let answer = read(&format!("Move on to {}? [Y/n] ", session.next_phase))?.unwrap_or_default();
        if matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes") {
            println!();
            print_status(&client.next()?);
            return Ok(());
        }
    }
    println!();
    print_status(&snap);
    Ok(())
}

/// Wait briefly for the target check, then offer its suggestion for a vague target.
fn sharpen_target(
    client: &mut Client,
    mut snap: Snapshot,
    read: &mut impl FnMut(&str) -> Result<Option<String>>,
) -> Result<Snapshot> {
    let started = std::time::Instant::now();
    while snap.target_check.as_ref().is_some_and(|c| c.checking) && started.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(300));
        snap = client.status()?;
    }
    let Some(check) = snap.target_check.clone() else { return Ok(snap) };
    print_target_check(&check);
    let (Some(v), Some(target)) = (&check.verdict, snap.session.as_ref().and_then(|s| s.questions.first())) else {
        return Ok(snap);
    };
    if v.concrete || v.suggestion.is_empty() || !std::io::stdin().is_terminal() {
        return Ok(snap);
    }
    let answer = read("  Use the suggestion as the target? [y/N] ")?.unwrap_or_default();
    if matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        snap = client.answer(&target.id, &v.suggestion)?;
    }
    println!();
    Ok(snap)
}

/// Accept a 1-based option number or a unique prefix for choice questions.
fn resolve_choice(q: &QuestionView, input: &str) -> String {
    if q.kind != QuestionKind::Choice {
        return input.to_string();
    }
    if let Ok(n) = input.parse::<usize>()
        && let Some(o) = n.checked_sub(1).and_then(|i| q.options.get(i))
    {
        return o.clone();
    }
    let lower = input.to_lowercase();
    let matches: Vec<_> = q.options.iter().filter(|o| o.to_lowercase().starts_with(&lower)).collect();
    match matches.as_slice() {
        [only] => (*only).clone(),
        _ => input.to_string(), // let the daemon report the error
    }
}

// ---------------------------------------------------------------------------- watch

fn watch(client: Client, json: bool) -> Result<()> {
    let (snapshot, updates) = client.subscribe()?;
    if json {
        println!("{}", serde_json::to_string(&snapshot)?);
    } else {
        print_status(&snapshot);
        println!("\nWatching for changes (ctrl-c to stop)…");
    }
    for update in updates {
        let update = update?;
        if json {
            println!("{}", serde_json::to_string(&serde_json::json!({"events": update.events, "snapshot": update.snapshot}))?);
            continue;
        }
        for event in &update.events {
            if let Some(line) = describe(event) {
                let bell = if matches!(event.kind, EventKind::TimeUp { .. }) { "\x07" } else { "" };
                println!("{bell}[{}] {line}", event.at.with_timezone(&Local).format("%H:%M:%S"));
            }
        }
    }
    println!("spotterd went away.");
    Ok(())
}

fn describe(event: &Event) -> Option<String> {
    use EventKind as E;
    Some(match &event.kind {
        E::SessionStarted { planned_cycles, .. } => match planned_cycles {
            Some(n) => format!("session started ({n} cycles planned)"),
            None => "session started (open-ended)".into(),
        },
        E::PlannedCyclesSet { planned_cycles: Some(n) } => format!("planned cycles set to {n}"),
        E::PlannedCyclesSet { planned_cycles: None } => "session is now open-ended".into(),
        E::DurationsSet { work_secs, break_secs } => {
            format!("durations set: work {}, break {}", hms(*work_secs as i64), hms(*break_secs as i64))
        }
        E::AnswerRecorded { question_id, value, .. } => format!("answered {question_id}: {value}"),
        E::CyclePrepStarted { cycle } => format!("cycle {cycle}: prep"),
        E::WorkStarted { cycle, planned_secs } => format!("cycle {cycle}: working ({})", hms(*planned_secs as i64)),
        E::Paused { .. } => "paused".into(),
        E::Resumed { .. } => "resumed".into(),
        E::TimeUp { timer: TimerKind::Work } => {
            "work time's up. Keep going if you're in flow; `spot next` when you're done".into()
        }
        E::TimeUp { timer: TimerKind::Break } => "break's over. `spot next` to prep the next cycle".into(),
        E::WorkEnded { cycle, worked_secs, .. } => {
            format!("cycle {cycle}: worked {}; review", hms(*worked_secs as i64))
        }
        E::EndRequested => "ending after this review".into(),
        E::BreakStarted { planned_secs, .. } => format!("break ({})", hms(*planned_secs as i64)),
        E::BreakEnded { .. } => return None,
        E::CycleAbandoned { cycle } => format!("cycle {cycle} abandoned"),
        E::DebriefStarted => "session debrief".into(),
        E::SessionEnded { completed_cycles, abandoned: false } => {
            format!("session complete: {}", cycles(*completed_cycles))
        }
        E::SessionEnded { abandoned: true, .. } => "session abandoned".into(),
    })
}
