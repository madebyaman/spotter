//! The logs window: what spotterd and the browser extension's native host have been doing.
//!
//! Both write JSON lines to daily files in [`spotter_core::paths::log_dir`] (a week of
//! them); this reads the last two days', merges them in time order and follows new lines
//! while scrolled to the bottom. Each line is tagged with its work cycle. Click one to see
//! all of it: the judge's lines carry the whole prompt and reply.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local, Utc};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use native_theme_gpui::widgets::Separator;
use native_theme_gpui::{ActiveNativeTheme as _, geometry};
use serde_json::Value;

use crate::widgets;

pub const TITLE: &str = "Logs";

const POLL: Duration = Duration::from_secs(1);
/// Lines kept in memory; older ones drop off the top.
const KEEP: usize = 10_000;
/// How much of a file is read when the window opens.
const TAIL_BYTES: u64 = 4 * 1024 * 1024;
/// Files last written longer ago than this aren't read.
const RECENT: Duration = Duration::from_secs(48 * 3600);
const ROW_HEIGHT: f32 = 24.;

/// The level menu, and the least severe level each choice shows.
const LEVELS: [(&str, Level); 4] = [
    ("All levels", Level::Trace),
    ("Info and up", Level::Info),
    ("Warnings and errors", Level::Warn),
    ("Errors only", Level::Error),
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Level {
    fn parse(s: &str) -> Level {
        match s {
            "ERROR" => Level::Error,
            "WARN" => Level::Warn,
            "INFO" => Level::Info,
            "DEBUG" => Level::Debug,
            _ => Level::Trace,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Info => "info",
            Level::Debug => "debug",
            Level::Trace => "trace",
        }
    }
}

struct Entry {
    seq: u64,
    at: DateTime<Utc>,
    level: Level,
    /// From the native host (the browser extension's side) rather than spotterd.
    browser: bool,
    cycle: Option<u64>,
    message: String,
    fields: Vec<(String, String)>,
    /// The fields on one line, for the list.
    summary: String,
    /// Lowercased message and fields, for the filter.
    haystack: String,
    raw: String,
}

/// Keys every line has, shown in the columns rather than as fields.
const SKIP: [&str; 5] = ["timestamp", "level", "message", "spans", "span"];

fn parse(line: &str, browser: bool) -> Option<Entry> {
    let Value::Object(map) = serde_json::from_str::<Value>(line).ok()? else { return None };
    let at = DateTime::parse_from_rfc3339(map.get("timestamp")?.as_str()?).ok()?.with_timezone(&Utc);
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    let message = map.get("message").map(text).unwrap_or_default();
    let cycle = map.get("spans").and_then(Value::as_array).and_then(|spans| {
        spans.iter().rev().find(|s| s["name"] == "cycle").and_then(|s| s["n"].as_u64())
    });
    let fields: Vec<(String, String)> =
        map.iter().filter(|(k, _)| !SKIP.contains(&k.as_str())).map(|(k, v)| (k.clone(), text(v))).collect();
    let summary = fields
        .iter()
        .map(|(k, v)| {
            let flat: String = v.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = flat.chars().take(80).collect();
            let more = if short.len() < flat.len() { "…" } else { "" };
            format!("{k}={short}{more}")
        })
        .collect::<Vec<_>>()
        .join("  ");
    let haystack = format!("{message} {}", fields.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(" "))
        .to_lowercase();
    Some(Entry {
        seq: 0,
        at,
        level: Level::parse(map.get("level").and_then(Value::as_str).unwrap_or_default()),
        browser,
        cycle,
        message,
        fields,
        summary,
        haystack,
        raw: line.to_string(),
    })
}

/// Reads what's new in the log files since the last call.
#[derive(Default)]
struct Tail {
    /// Bytes read so far, per file.
    offsets: HashMap<PathBuf, u64>,
}

impl Tail {
    fn poll(&mut self, dir: &Path) -> Vec<Entry> {
        let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
        let files: Vec<PathBuf> =
            read.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|e| e == "log")).collect();
        self.offsets.retain(|p, _| files.contains(p));
        let mut out = Vec::new();
        for path in files {
            self.read(&path, &mut out);
        }
        out
    }

    fn read(&mut self, path: &Path, out: &mut Vec<Entry>) {
        let Ok(mut file) = File::open(path) else { return };
        let Ok(meta) = file.metadata() else { return };
        let len = meta.len();
        let first = !self.offsets.contains_key(path);
        let old = meta.modified().ok().and_then(|m| SystemTime::now().duration_since(m).ok()).is_some_and(|d| d > RECENT);
        if first && old {
            self.offsets.insert(path.to_path_buf(), len);
            return;
        }
        let mut from = self.offsets.get(path).copied().unwrap_or(len.saturating_sub(TAIL_BYTES));
        if from > len {
            from = 0; // Replaced by a shorter file.
        }
        if from == len || file.seek(SeekFrom::Start(from)).is_err() {
            self.offsets.insert(path.to_path_buf(), from);
            return;
        }
        let mut buf = Vec::new();
        if file.take(len - from).read_to_end(&mut buf).is_err() {
            return;
        }
        // Opened partway through: skip to the first whole line.
        let start = if first && from > 0 { buf.iter().position(|b| *b == b'\n').map_or(buf.len(), |i| i + 1) } else { 0 };
        // A line still being written waits for the next poll.
        let end = buf.iter().rposition(|b| *b == b'\n').map_or(start, |i| i + 1).max(start);
        let browser = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("native-host"));
        for line in buf[start..end].split(|b| *b == b'\n') {
            if let Ok(line) = std::str::from_utf8(line)
                && let Some(entry) = parse(line, browser)
            {
                out.push(entry);
            }
        }
        self.offsets.insert(path.to_path_buf(), from + end as u64);
    }
}

/// The open logs window, so a second "Logs" brings it forward.
struct OpenWindow(AnyWindowHandle);
impl Global for OpenWindow {}

/// Show the logs window, opening it if needed.
pub fn open(cx: &mut App) {
    if let Some(OpenWindow(handle)) = cx.try_global::<OpenWindow>()
        && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return;
    }
    let options = WindowOptions {
        app_id: Some(crate::APP_ID.into()),
        titlebar: Some(TitlebarOptions { title: Some(TITLE.into()), ..Default::default() }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(960.), px(640.)), cx))),
        window_min_size: Some(size(px(520.), px(360.))),
        ..Default::default()
    };
    let opening = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| LogsWindow::new(window, cx)));
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, _)) => cx.update(|cx| {
            cx.set_global(OpenWindow(handle));
            cx.activate(true);
        }),
        Err(e) => cx.update(|_| eprintln!("spotter-ui: could not open {TITLE}: {e:#}")),
    })
    .detach();
}

pub struct LogsWindow {
    dir: PathBuf,
    /// In time order.
    entries: Vec<Entry>,
    next_seq: u64,
    /// Indices into `entries` that pass the filter.
    shown: Vec<usize>,
    selected: Option<u64>,
    max_level: Level,
    loaded: bool,
    search: Entity<InputState>,
    level: Entity<SelectState<SearchableVec<SharedString>>>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
    _theme_watch: Option<native_theme_gpui::ThemeSubscription>,
}

impl LogsWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dir = spotter_core::paths::log_dir();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        let level = cx.new(|cx| {
            let names: Vec<SharedString> = LEVELS.iter().map(|(name, _)| (*name).into()).collect();
            SelectState::new(SearchableVec::new(names), Some(IndexPath::new(0)), window, cx)
        });
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this: &mut Self, _, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.refilter(cx);
                }
            }),
            cx.subscribe_in(&level, window, |this: &mut Self, _, event: &SelectEvent<_>, _, cx| {
                let SelectEvent::Confirm(Some(name)) = event else { return };
                if let Some((_, level)) = LEVELS.iter().find(|(n, _)| *n == name.as_ref()) {
                    this.max_level = *level;
                    this.refilter(cx);
                }
            }),
        ];
        let poll = cx.spawn({
            let dir = dir.clone();
            async move |this, cx| {
                let mut tail = Tail::default();
                loop {
                    let dir = dir.clone();
                    let (back, new) = cx
                        .background_spawn(async move {
                            let new = tail.poll(&dir);
                            (tail, new)
                        })
                        .await;
                    tail = back;
                    if this.update(cx, |this, cx| this.add(new, cx)).is_err() {
                        break;
                    }
                    cx.background_executor().timer(POLL).await;
                }
            }
        });
        let theme_watch = native_theme_gpui::on_theme_change(window, cx, |_, window, cx| {
            crate::theme::install(cx);
            window.refresh();
        })
        .ok();
        LogsWindow {
            dir,
            entries: Vec::new(),
            next_seq: 0,
            shown: Vec::new(),
            selected: None,
            max_level: Level::Trace,
            loaded: false,
            search,
            level,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
            _tasks: vec![poll],
            _theme_watch: theme_watch,
        }
    }

    fn add(&mut self, new: Vec<Entry>, cx: &mut Context<Self>) {
        let first = !self.loaded;
        self.loaded = true;
        if new.is_empty() {
            if first {
                cx.notify();
            }
            return;
        }
        let at_end = first || self.scroll.is_scrolled_to_end().unwrap_or(true);
        for mut entry in new {
            entry.seq = self.next_seq;
            self.next_seq += 1;
            self.entries.push(entry);
        }
        // Files are read one after another: put the two programs' lines in time order.
        if !self.entries.is_sorted_by_key(|e| e.at) {
            self.entries.sort_by_key(|e| e.at);
        }
        if self.entries.len() > KEEP {
            self.entries.drain(..self.entries.len() - KEEP);
        }
        self.refilter(cx);
        if at_end && let Some(last) = self.shown.len().checked_sub(1) {
            self.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
        }
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.shown = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.level <= self.max_level && (query.is_empty() || e.haystack.contains(&query)))
            .map(|(ix, _)| ix)
            .collect();
        cx.notify();
    }

    fn selected(&self) -> Option<&Entry> {
        let seq = self.selected?;
        self.entries.iter().find(|e| e.seq == seq)
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.shown.get(ix).and_then(|i| self.entries.get(*i)) else {
            return div().h(px(ROW_HEIGHT)).into_any_element();
        };
        let theme = cx.theme();
        let (muted, mono) = (theme.muted_foreground, theme.mono_font_family.clone());
        let (active, hover) = (theme.list_active, theme.list_hover);
        let level_color = level_color(e.level, cx);
        let seq = e.seq;
        let tag = match (e.cycle, e.browser) {
            (Some(n), _) => format!("cycle {n}"),
            (None, true) => "browser".to_string(),
            (None, false) => String::new(),
        };
        h_flex()
            .id(("log", seq))
            .w_full()
            .h(px(ROW_HEIGHT))
            .px_3()
            .gap_3()
            .text_sm()
            .map(|row| if self.selected == Some(seq) { row.bg(active) } else { row.hover(|s| s.bg(hover)) })
            .child(
                div()
                    .flex_none()
                    .w(px(64.))
                    .font_family(mono)
                    .text_color(muted)
                    .child(e.at.with_timezone(&Local).format("%H:%M:%S").to_string()),
            )
            .child(div().flex_none().w(px(40.)).text_color(level_color).child(e.level.label()))
            .child(div().flex_none().w(px(56.)).text_color(muted).truncate().child(tag))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    .overflow_hidden()
                    // The message keeps its width; the fields get what's left.
                    .child(div().min_w_0().truncate().child(e.message.clone()))
                    .child(div().flex_1().min_w_0().truncate().text_color(muted).child(e.summary.clone())),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = if this.selected == Some(seq) { None } else { Some(seq) };
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_detail(&self, e: &Entry, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (muted, mono, border) = (theme.muted_foreground, theme.mono_font_family.clone(), theme.border);
        let mut heading = format!("{} · {}", e.at.with_timezone(&Local).format("%a %H:%M:%S%.3f"), e.level.label());
        if let Some(n) = e.cycle {
            heading.push_str(&format!(" · cycle {n}"));
        }
        if e.browser {
            heading.push_str(" · browser extension");
        }
        let raw = e.raw.clone();
        let mut body = v_flex().gap_3().child(div().child(e.message.clone()));
        for (key, value) in &e.fields {
            body = body.child(
                v_flex()
                    .gap_0p5()
                    .child(Label::new(key.clone()).text_sm().text_color(muted))
                    .child(div().text_sm().font_family(mono.clone()).child(value.clone())),
            );
        }
        v_flex()
            .h(relative(0.45))
            .flex_none()
            .border_t_1()
            .border_color(border)
            .child(
                h_flex()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .child(Label::new(heading).font_semibold())
                    .child(div().flex_1())
                    .child(widgets::button("copy-line", "Copy", false, false, cx).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()))
                    }))
                    .child(widgets::button("close-line", "Close", false, false, cx).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.selected = None;
                            cx.notify();
                        },
                    ))),
            )
            .child(div().id("log-detail").flex_1().min_h_0().overflow_y_scroll().px_3().pb_3().child(body))
    }
}

fn level_color(level: Level, cx: &App) -> Hsla {
    let theme = cx.theme();
    match level {
        Level::Error => theme.danger,
        Level::Warn => theme.warning,
        Level::Info => theme.muted_foreground,
        Level::Debug | Level::Trace => theme.muted_foreground.opacity(0.6),
    }
}

/// `/home/me/.local/...` as `~/.local/...`.
fn tilde(path: &Path) -> String {
    let path = path.display().to_string();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&home) => format!("~{}", &path[home.len()..]),
        _ => path,
    }
}

impl Render for LogsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let margin = widgets::window_margin(cx);
        let muted = cx.theme().muted_foreground;
        let native = cx.native_theme().and_then(|t| t.resolved(cx));
        let dir = self.dir.clone();
        let toolbar = h_flex()
            .gap_2()
            .px(margin)
            .py_3()
            .child(widgets::input(&self.search, cx).flex_1())
            .child(
                div().w(px(200.)).child(
                    Select::new(&self.level)
                        .when_some(native.and_then(|r| geometry::select(r).ok()), |s, r| s.refine_style(&r)),
                ),
            )
            .child(
                widgets::button("open-folder", "Open Folder", false, false, cx)
                    .tooltip(tilde(&dir))
                    .on_click(move |_, _, cx| cx.open_with_system(&dir)),
            );

        let list = if !self.loaded {
            centered(Label::new("Loading…").text_color(muted))
        } else if self.entries.is_empty() {
            centered(
                v_flex()
                    .items_center()
                    .gap_1()
                    .child(Label::new("No logs yet").font_semibold())
                    .child(
                        Label::new(format!("spotterd writes them to {} while it runs.", tilde(&self.dir)))
                            .text_color(muted),
                    ),
            )
        } else if self.shown.is_empty() {
            centered(Label::new("No lines match").text_color(muted))
        } else {
            uniform_list(
                "log-lines",
                self.shown.len(),
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range.map(|ix| this.render_row(ix, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };

        let status = match self.shown.len() {
            n if n == self.entries.len() => format!("{n} lines from the last two days"),
            n => format!("{n} of {} lines", self.entries.len()),
        };
        let detail = self.selected().is_some();
        v_flex()
            .size_full()
            .child(toolbar)
            .child(Separator::horizontal())
            .child(div().flex_1().min_h_0().child(list))
            .when(detail, |this| {
                let e = self.selected().expect("checked");
                let detail = self.render_detail(e, cx);
                this.child(detail)
            })
            .when(!detail, |this| {
                this.child(Separator::horizontal())
                    .child(div().px(margin).py_1p5().child(Label::new(status).text_sm().text_color(muted)))
            })
    }
}

fn centered(content: impl IntoElement) -> AnyElement {
    div().size_full().flex().items_center().justify_center().child(content).into_any_element()
}
