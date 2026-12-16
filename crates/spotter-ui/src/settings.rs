//! The settings window: session defaults and the AI judge.
//!
//! Laid out the way both macOS (System Settings) and GNOME (Adwaita preferences) lay out
//! theirs: titled groups of rows in the platform's grouped box, a label on the left and
//! its control on the right. Like both, there's no Save or OK button: a change is saved as
//! soon as it's valid (text after a short pause, switches at once). Named for the platform:
//! "Settings" on macOS, "Preferences" elsewhere.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use native_theme_gpui::widgets::{Separator, Switch};
use spotter_client::{JudgeConfig, Settings};

use crate::{link, widgets};

#[cfg(target_os = "macos")]
pub const TITLE: &str = "Settings";
#[cfg(not(target_os = "macos"))]
pub const TITLE: &str = "Preferences";

/// Text edits are saved after this pause in typing.
const SAVE_AFTER: Duration = Duration::from_millis(600);
const FIELD_WIDTH: f32 = 240.;
const NUMBER_WIDTH: f32 = 64.;

/// The open settings window, so a second "Settings…" brings it forward.
struct OpenWindow(AnyWindowHandle);
impl Global for OpenWindow {}

/// Show the settings window, opening it if needed.
pub fn open(socket: PathBuf, cx: &mut App) {
    if let Some(OpenWindow(handle)) = cx.try_global::<OpenWindow>()
        && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return;
    }
    let options = WindowOptions {
        app_id: Some(crate::APP_ID.into()),
        titlebar: Some(TitlebarOptions { title: Some(TITLE.into()), ..Default::default() }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(560.), px(680.)), cx))),
        window_min_size: Some(size(px(440.), px(360.))),
        ..Default::default()
    };
    let opening =
        gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| SettingsWindow::new(socket, window, cx)));
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, _)) => cx.update(|cx| {
            cx.set_global(OpenWindow(handle));
            cx.activate(true);
        }),
        Err(e) => cx.update(|_| eprintln!("spotter-ui: could not open {TITLE}: {e:#}")),
    })
    .detach();
}

/// The fields, once the settings have loaded.
struct Form {
    cycles: Entity<InputState>,
    work: Entity<InputState>,
    break_: Entity<InputState>,
    enabled: bool,
    endpoint: Entity<InputState>,
    model: Entity<InputState>,
    api_key: Entity<InputState>,
    interval: Entity<InputState>,
    notify: bool,
    think: bool,
    sharpen: bool,
    _edits: Vec<Subscription>,
}

impl Form {
    fn new(s: &Settings, window: &mut Window, cx: &mut Context<SettingsWindow>) -> Form {
        let mut field = |value: String, placeholder: &'static str, masked: bool, cx: &mut Context<SettingsWindow>| {
            cx.new(|cx| InputState::new(window, cx).masked(masked).placeholder(placeholder).default_value(value))
        };
        let j = &s.judge;
        let cycles = field(s.default_cycles.map(|n| n.to_string()).unwrap_or_default(), "Open-ended", false, cx);
        let work = field(minutes(s.work_secs), "", false, cx);
        let break_ = field(minutes(s.break_secs), "", false, cx);
        let endpoint = field(j.endpoint.clone(), "http://localhost:11434/v1", false, cx);
        let model = field(j.model.clone(), "llama3.2", false, cx);
        let api_key = field(j.api_key.clone().unwrap_or_default(), "Not needed for Ollama", true, cx);
        let interval = field(minutes(j.interval.as_secs()), "", false, cx);

        let edits = [&cycles, &work, &break_, &endpoint, &model, &api_key, &interval]
            .into_iter()
            .map(|state| {
                cx.subscribe_in(state, window, |this: &mut SettingsWindow, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.save_soon(cx),
                    InputEvent::Blur | InputEvent::PressEnter { .. } => this.save(cx),
                    InputEvent::Focus => {}
                })
            })
            .collect();
        Form {
            cycles,
            work,
            break_,
            enabled: j.enabled,
            endpoint,
            model,
            api_key,
            interval,
            notify: j.notify,
            think: j.think,
            sharpen: j.sharpen,
            _edits: edits,
        }
    }

    /// The settings as typed, or what's wrong with them.
    fn read(&self, cx: &App) -> Result<Settings, String> {
        let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_string();
        let default_cycles = match text(&self.cycles).as_str() {
            "" => None,
            n => Some(
                n.parse::<u32>()
                    .ok()
                    .filter(|n| *n >= 1)
                    .ok_or("Cycles per session must be a whole number of at least 1, or empty.")?,
            ),
        };
        let mins = |state: &Entity<InputState>, what: &str| -> Result<u64, String> {
            text(state)
                .parse::<u64>()
                .ok()
                .filter(|m| (1..=24 * 60).contains(m))
                .map(|m| m * 60)
                .ok_or_else(|| format!("{what} must be a whole number of minutes, at least 1."))
        };
        let api_key = text(&self.api_key);
        let judge = JudgeConfig {
            enabled: self.enabled,
            endpoint: text(&self.endpoint),
            model: text(&self.model),
            api_key: (!api_key.is_empty()).then_some(api_key),
            interval: Duration::from_secs(mins(&self.interval, "Check every")?),
            notify: self.notify,
            think: self.think,
            sharpen: self.sharpen,
        };
        if judge.enabled {
            judge.validate().map_err(|e| match e.to_string() {
                m if m.contains("endpoint") => "The server URL must start with http:// or https://.".to_string(),
                m if m.contains("model") => "Enter the model to use, e.g. llama3.2.".to_string(),
                m => m,
            })?;
        }
        Ok(Settings {
            default_cycles,
            work_secs: mins(&self.work, "Work")?,
            break_secs: mins(&self.break_, "Break")?,
            judge,
        })
    }
}

fn minutes(secs: u64) -> String {
    ((secs + 30) / 60).max(1).to_string()
}

enum Load {
    Loading,
    Failed(String),
    Ready(Box<Form>),
}

enum Check {
    Idle,
    Running,
    Done { ok: bool, message: String },
}

pub struct SettingsWindow {
    socket: Arc<PathBuf>,
    load: Load,
    config_path: Option<String>,
    /// What the daemon has, as of the last load or save.
    saved: Option<Settings>,
    /// Why the form can't be saved, or why saving failed.
    error: Option<String>,
    check: Check,
    /// A save waiting for typing to pause, and what it would save (if valid).
    pending_save: Option<Task<()>>,
    unsaved: Option<Settings>,
    _tasks: Vec<Task<()>>,
    _theme_watch: Option<native_theme_gpui::ThemeSubscription>,
}

impl SettingsWindow {
    fn new(socket: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let theme_watch = native_theme_gpui::on_theme_change(window, cx, |_, window, cx| {
            crate::theme::install(cx);
            window.refresh();
        })
        .ok();
        // Unsaved text when the window closes (typed, then closed within the pause): save it
        // now. A local socket round trip, so blocking here is brief.
        cx.on_release(|this, _| {
            if this.pending_save.is_some()
                && let Some(settings) = this.unsaved.take()
            {
                let _ = link::set_settings(&this.socket, settings);
            }
        })
        .detach();
        let mut this = SettingsWindow {
            socket: Arc::new(socket),
            load: Load::Loading,
            config_path: None,
            saved: None,
            error: None,
            check: Check::Idle,
            pending_save: None,
            unsaved: None,
            _tasks: vec![],
            _theme_watch: theme_watch,
        };
        this.reload(window, cx);
        this
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load = Load::Loading;
        let socket = self.socket.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { link::settings(&socket) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((settings, path)) => {
                        this.load = Load::Ready(Box::new(Form::new(&settings, window, cx)));
                        this.saved = Some(settings);
                        this.config_path = Some(path);
                    }
                    Err(e) => this.load = Load::Failed(e),
                }
                cx.notify();
            });
        });
        self._tasks.push(task);
    }

    fn form(&self) -> Option<&Form> {
        match &self.load {
            Load::Ready(form) => Some(form),
            _ => None,
        }
    }

    fn form_mut(&mut self) -> Option<&mut Form> {
        match &mut self.load {
            Load::Ready(form) => Some(form),
            _ => None,
        }
    }

    /// The form's settings if they differ from what's saved (`None`: nothing to save).
    fn pending_for(&self, cx: &App) -> Option<Result<Settings, String>> {
        let read = self.form()?.read(cx);
        match &read {
            Ok(s) if Some(s) == self.saved.as_ref() => None,
            _ => Some(read),
        }
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        // `on_release` can't read the fields, so keep what they hold.
        self.unsaved = self.pending_for(cx).and_then(Result::ok);
        self.pending_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| this.save(cx));
        }));
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.pending_save = None;
        self.unsaved = None;
        let settings = match self.pending_for(cx) {
            None => {
                self.error = None;
                cx.notify();
                return;
            }
            Some(Err(message)) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
            Some(Ok(settings)) => settings,
        };
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this, cx| {
            let sent = settings.clone();
            let result = cx.background_spawn(async move { link::set_settings(&socket, sent) }).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(saved) => {
                        this.saved = Some(saved);
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            });
        });
        self._tasks.push(task);
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form() else { return };
        let judge = match form.read(cx) {
            Ok(s) => JudgeConfig { enabled: true, ..s.judge },
            Err(message) => {
                self.check = Check::Done { ok: false, message };
                cx.notify();
                return;
            }
        };
        self.check = Check::Running;
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { link::check_judge(&socket, judge) }).await;
            let _ = this.update(cx, |this, cx| {
                this.check = match result {
                    Ok((ok, message)) => Check::Done { ok, message },
                    Err(message) => Check::Done { ok: false, message },
                };
                cx.notify();
            });
        });
        self._tasks.push(task);
        cx.notify();
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let margin = widgets::window_margin(cx);
        let body = match &self.load {
            Load::Loading => Label::new("Loading…").text_color(cx.theme().muted_foreground).into_any_element(),
            Load::Failed(reason) => v_flex()
                .gap_2()
                .items_start()
                .child(Label::new("Not connected to spotterd").font_semibold())
                .child(Label::new(reason.clone()).text_color(cx.theme().muted_foreground))
                .child(
                    widgets::button("retry", "Try Again", false, false, cx)
                        .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                )
                .into_any_element(),
            Load::Ready(form) => self.render_form(form, window, cx).into_any_element(),
        };
        div().id("settings").size_full().overflow_y_scroll().child(v_flex().w_full().p(margin).child(body))
    }
}

impl SettingsWindow {
    fn render_form(&self, form: &Form, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let gap = widgets::section_gap(cx);
        let muted = cx.theme().muted_foreground;
        let judge_on = form.enabled;

        let sessions = group(
            "Sessions",
            vec![
                row("Cycles per session", None, field(&form.cycles, FIELD_WIDTH, cx), false, cx),
                row("Work", None, minutes_field(&form.work, false, cx), false, cx),
                row("Break", None, minutes_field(&form.break_, false, cx), false, cx),
            ],
            Some("Leave cycles empty for open-ended sessions. Changes apply to the next session."),
            cx,
        );

        let enabled = Switch::new("judge-enabled")
            .checked(form.enabled)
            .accessibility_label("Check in while I work")
            .on_change(cx.listener(|this, on: &bool, _, cx| {
                if let Some(form) = this.form_mut() {
                    form.enabled = *on;
                }
                this.save(cx);
            }));
        let notify = Switch::new("judge-notify")
            .checked(form.notify)
            .disabled(!judge_on)
            .accessibility_label("Notifications")
            .on_change(cx.listener(|this, on: &bool, _, cx| {
                if let Some(form) = this.form_mut() {
                    form.notify = *on;
                }
                this.save(cx);
            }));
        let think = Switch::new("judge-think")
            .checked(form.think)
            .disabled(!judge_on)
            .accessibility_label("Let the model think")
            .on_change(cx.listener(|this, on: &bool, _, cx| {
                if let Some(form) = this.form_mut() {
                    form.think = *on;
                }
                this.save(cx);
            }));
        let sharpen = Switch::new("judge-sharpen")
            .checked(form.sharpen)
            .disabled(!judge_on)
            .accessibility_label("Sharpen cycle targets")
            .on_change(cx.listener(|this, on: &bool, _, cx| {
                if let Some(form) = this.form_mut() {
                    form.sharpen = *on;
                }
                this.save(cx);
            }));
        let check_status = match &self.check {
            Check::Idle => None,
            Check::Running => Some(Label::new("Checking…").text_color(muted)),
            Check::Done { ok, message } => Some(
                Label::new(message.clone()).text_color(if *ok { cx.theme().success } else { cx.theme().danger }),
            ),
        };
        let test = h_flex()
            .gap_3()
            .px_3()
            .py_2p5()
            .child(
                widgets::button("test", "Test Connection", false, matches!(self.check, Check::Running), cx)
                    .on_click(cx.listener(|this, _, _, cx| this.test_connection(cx))),
            )
            .when_some(check_status, |row, status| row.child(div().flex_1().min_w_0().child(status)));

        let judge = group(
            "AI Judge",
            vec![
                row(
                    "Check in while I work",
                    Some("Every few minutes of a work cycle, says whether you're on track, stuck or distracted."),
                    enabled,
                    false,
                    cx,
                ),
                row("Server URL", None, field(&form.endpoint, FIELD_WIDTH, cx).disabled(!judge_on), !judge_on, cx),
                row("Model", None, field(&form.model, FIELD_WIDTH, cx).disabled(!judge_on), !judge_on, cx),
                row("API key", None, field(&form.api_key, FIELD_WIDTH, cx).disabled(!judge_on), !judge_on, cx),
                row("Check every", None, minutes_field(&form.interval, !judge_on, cx), !judge_on, cx),
                row("Notifications", Some("Show each check-in as a notification."), notify, !judge_on, cx),
                row(
                    "Sharpen cycle targets",
                    Some("At cycle prep, flags a target with no clear done-condition and suggests one."),
                    sharpen,
                    !judge_on,
                    cx,
                ),
                row(
                    "Let the model think",
                    Some("Reasoning models think before answering: slower, rarely needed here."),
                    think,
                    !judge_on,
                    cx,
                ),
                test.into_any_element(),
            ],
            Some(
                "Any OpenAI-compatible server works: Ollama on this computer, or a hosted one. While this is \
                 on, Spotter notes the app and window title in front every few seconds during work (never \
                 on breaks) and sends a summary to this server at each check-in.",
            ),
            cx,
        );

        v_flex()
            .gap(gap)
            .child(sessions)
            .child(judge)
            .when_some(self.error.clone(), |this, error| this.child(Label::new(error).text_color(cx.theme().danger)))
            .when_some(self.config_path.clone(), |this, path| {
                this.child(div().px_1().child(Label::new(format!("Saved in {}", tilde(&path))).text_sm().text_color(muted)))
            })
    }
}

/// `/home/me/.config/...` as `~/.config/...`.
fn tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&home) => format!("~{}", &path[home.len()..]),
        _ => path.to_string(),
    }
}

/// A titled group of rows in the platform's grouped box, rows divided by separators.
fn group(title: &'static str, rows: Vec<AnyElement>, footer: Option<&'static str>, cx: &App) -> Div {
    let count = rows.len();
    let mut card = widgets::card(cx);
    for (ix, row) in rows.into_iter().enumerate() {
        card = card.child(row);
        if ix + 1 < count {
            card = card.child(div().px_3().child(Separator::horizontal()));
        }
    }
    v_flex()
        .gap_2()
        .child(div().px_1().child(Label::new(title).font_semibold()))
        .child(card)
        .when_some(footer, |this, footer| {
            this.child(div().px_1().child(Label::new(footer).text_sm().text_color(cx.theme().muted_foreground)))
        })
}

/// A label (and an optional description under it) on the left, its control on the right.
fn row(label: &'static str, description: Option<&'static str>, control: impl IntoElement, dimmed: bool, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .gap_4()
        .px_3()
        .py_2()
        .min_h(px(44.))
        .justify_between()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .when(dimmed, |this| this.opacity(0.5))
                .child(Label::new(label))
                .when_some(description, |this, d| this.child(Label::new(d).text_sm().text_color(muted))),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

fn field(state: &Entity<InputState>, width: f32, cx: &App) -> gpui_kit::component::input::Input {
    widgets::input(state, cx).w(px(width))
}

fn minutes_field(state: &Entity<InputState>, disabled: bool, cx: &App) -> impl IntoElement + use<> {
    h_flex()
        .gap_2()
        .child(field(state, NUMBER_WIDTH, cx).disabled(disabled))
        .child(Label::new("minutes").text_color(cx.theme().muted_foreground))
}
