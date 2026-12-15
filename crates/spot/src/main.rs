use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use anyhow::{Result, bail};
use chrono::Local;
use clap::{Parser, Subcommand};
use spotter_client::{Client, Snapshot};
use spotter_core::config::QuestionKind;
use spotter_core::protocol::{QuestionView, SessionView, TimerView};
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
    /// Open the settings window: session defaults and the AI judge
    Settings,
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
    /// Follow events as they happen
    Watch {
        /// Print raw updates as JSON lines
        #[arg(long)]
        json: bool,
    },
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
        Some(Cmd::Settings) => {
            return spotter_client::open_settings(cli.socket.as_deref()).map_err(anyhow::Error::msg);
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
        Cmd::Durations { work, break_ } => {
            if work.is_none() && break_.is_none() {
                bail!("give --work and/or --break");
            }
            let secs = |d: Option<std::time::Duration>| d.map(|d| d.as_secs());
            print_status(&client.set_durations(secs(work), secs(break_))?)
        }
        Cmd::Open | Cmd::Settings | Cmd::Bar { .. } | Cmd::Click { .. } => {
            unreachable!("handled before connecting")
        }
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

// ---------------------------------------------------------------------------- status

fn print_status(snap: &Snapshot) {
    let Some(s) = &snap.session else {
        println!("Idle. Start a session with `spot start [--cycles N]`.");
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

    let snap = client.status()?;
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
