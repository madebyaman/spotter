//! What got done: Today (any day's cycles), History (a week, month or year at a glance, and
//! its sessions) and one session's report, which can be copied as Markdown or deleted.
//! Read from spotterd's `history` in the background, again whenever the session moves on.

use std::collections::HashSet;

use chrono::{Datelike as _, Days, Local, Months, NaiveDate, TimeZone as _, Utc};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, IconName, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use native_theme_gpui::widgets::{Tab, TabBar};
use spotter_client::Request;
use spotter_core::report::{self, Answer, CycleReport, Outcome, SessionReport, Totals};
use spotter_core::state::Timestamp;

use crate::app::{Page, SpotterWindow};
use crate::now::cycles;
use crate::{link, widgets};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Span {
    Week,
    Month,
    Year,
}

pub struct Reports {
    /// The last 7 days: the sidebar's totals, today's count and what to carry over.
    pub recent: Vec<SessionReport>,
    /// The Today page's day and its sessions.
    pub day: NaiveDate,
    day_sessions: Vec<SessionReport>,
    /// The History page's range: the `span` around `anchor`.
    span: Span,
    anchor: NaiveDate,
    span_sessions: Vec<SessionReport>,
    /// A session's report, over whichever page.
    pub open: Option<SessionReport>,
    expanded: HashSet<(String, u32)>,
    confirm_delete: bool,
    copied: bool,
    pub error: Option<String>,
}

impl Reports {
    pub fn new() -> Reports {
        let today = Local::now().date_naive();
        Reports {
            recent: vec![],
            day: today,
            day_sessions: vec![],
            span: Span::Week,
            anchor: today,
            span_sessions: vec![],
            open: None,
            expanded: HashSet::new(),
            confirm_delete: false,
            copied: false,
            error: None,
        }
    }

    /// What to load: the last 7 days, the Today page's day, the History page's range.
    pub fn ranges(&self) -> Vec<(Timestamp, Timestamp)> {
        let today = Local::now().date_naive();
        let (from, to) = self.span_dates();
        vec![
            (midnight(today - Days::new(6)), midnight(today + Days::new(1))),
            (midnight(self.day), midnight(self.day + Days::new(1))),
            (midnight(from), midnight(to)),
        ]
    }

    pub fn loaded(&mut self, ranges: Vec<(Timestamp, Timestamp)>, mut lists: Vec<Vec<SessionReport>>) {
        // Moved on since this was asked for: a newer load is on its way.
        if ranges != self.ranges() || lists.len() != 3 {
            return;
        }
        self.error = None;
        self.span_sessions = lists.pop().unwrap_or_default();
        self.day_sessions = lists.pop().unwrap_or_default();
        self.recent = lists.pop().unwrap_or_default();
        if let Some(open) = &self.open {
            let id = open.id.clone();
            let fresh = [&self.recent, &self.day_sessions, &self.span_sessions]
                .into_iter()
                .flat_map(|l| l.iter())
                .find(|s| s.id == id)
                .cloned();
            if let Some(fresh) = fresh {
                self.open = Some(fresh);
            }
        }
    }

    pub fn close(&mut self) {
        self.open = None;
        self.confirm_delete = false;
        self.copied = false;
    }

    pub fn today_totals(&self) -> Totals {
        let today = Local::now().date_naive();
        report::by_day(&self.recent, local_day).remove(&today).unwrap_or_default()
    }

    pub fn week_totals(&self) -> Totals {
        report::totals(&self.recent)
    }

    /// The History range, `[from, to)`.
    fn span_dates(&self) -> (NaiveDate, NaiveDate) {
        let a = self.anchor;
        match self.span {
            Span::Week => {
                let from = a - Days::new(a.weekday().num_days_from_monday() as u64);
                (from, from + Days::new(7))
            }
            Span::Month => {
                let from = a.with_day(1).unwrap_or(a);
                (from, from + Months::new(1))
            }
            Span::Year => {
                let from = NaiveDate::from_ymd_opt(a.year(), 1, 1).unwrap_or(a);
                (from, from + Months::new(12))
            }
        }
    }

    fn shift_span(&mut self, forward: bool) {
        let a = self.anchor;
        self.anchor = match (self.span, forward) {
            (Span::Week, true) => a + Days::new(7),
            (Span::Week, false) => a - Days::new(7),
            (Span::Month, true) => a + Months::new(1),
            (Span::Month, false) => a - Months::new(1),
            (Span::Year, true) => a + Months::new(12),
            (Span::Year, false) => a - Months::new(12),
        };
    }

    fn span_label(&self) -> String {
        let (from, to) = self.span_dates();
        let last = to - Days::new(1);
        match self.span {
            Span::Week if from.month() == last.month() => format!("{} – {}", from.format("%-d"), last.format("%-d %b %Y")),
            Span::Week => format!("{} – {}", from.format("%-d %b"), last.format("%-d %b %Y")),
            Span::Month => from.format("%B %Y").to_string(),
            Span::Year => from.format("%Y").to_string(),
        }
    }

    /// The chart's bars: `(label, first day, totals, opens)`. A day's bar opens that day; a
    /// month's opens the month.
    fn buckets(&self) -> Vec<(String, NaiveDate, Totals)> {
        let days = report::by_day(&self.span_sessions, local_day);
        let (from, to) = self.span_dates();
        match self.span {
            Span::Week | Span::Month => from
                .iter_days()
                .take_while(|d| *d < to)
                .map(|d| {
                    let label = match self.span {
                        Span::Week => d.format("%a").to_string(),
                        _ if d.day() == 1 || d.day() % 7 == 1 => d.day().to_string(),
                        _ => String::new(),
                    };
                    (label, d, days.get(&d).copied().unwrap_or_default())
                })
                .collect(),
            Span::Year => (0..12)
                .map(|m| {
                    let first = from + Months::new(m);
                    let mut t = Totals::default();
                    for (_, day) in days.range(first..first + Months::new(1)) {
                        t.worked_secs += day.worked_secs;
                        t.overtime_secs += day.overtime_secs;
                        t.cycles += day.cycles;
                    }
                    (first.format("%b").to_string(), first, t)
                })
                .collect(),
        }
    }
}

fn midnight(d: NaiveDate) -> Timestamp {
    let naive = d.and_hms_opt(0, 0, 0).unwrap_or_default();
    naive.and_local_timezone(Local).earliest().map(|t| t.to_utc()).unwrap_or_else(|| Utc.from_utc_datetime(&naive))
}

fn local_day(t: Timestamp) -> NaiveDate {
    t.with_timezone(&Local).date_naive()
}

fn percent(rate: Option<f32>) -> String {
    rate.map(|r| format!("{:.0}%", r * 100.0)).unwrap_or_else(|| "–".into())
}

impl SpotterWindow {
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_reports(cx);
        cx.notify();
    }

    fn open_session(&mut self, session: SessionReport, cx: &mut Context<Self>) {
        self.reports.close();
        self.reports.open = Some(session);
        cx.notify();
    }

    fn open_day(&mut self, day: NaiveDate, cx: &mut Context<Self>) {
        self.reports.day = day;
        self.go(Page::Today, cx);
        self.reload(cx);
    }

    fn delete_session(&mut self, id: String, cx: &mut Context<Self>) {
        let socket = self.socket.clone();
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result =
                cx.background_spawn(async move { link::send(&socket, &[Request::DeleteSession { id }]) }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.reports.close();
                        this.load_reports(cx);
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // ------------------------------------------------------------------ Today

    pub(crate) fn today_bar(&self, cx: &mut Context<Self>) -> (SharedString, AnyElement) {
        let today = Local::now().date_naive();
        let day = self.reports.day;
        let title = match (today - day).num_days() {
            0 => "Today".to_string(),
            1 => "Yesterday".to_string(),
            _ => day.format("%A").to_string(),
        };
        let controls = h_flex()
            .flex_1()
            .gap_1()
            .items_center()
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(day.format("%-d %b %Y").to_string()))
            .child(div().flex_1())
            .when(day != today, |row| {
                row.child(self.button("to-today", "Today", false, cx, move |this, cx| this.open_day(today, cx)))
            })
            .child(
                widgets::icon_button("prev-day", IconName::ChevronLeft, "Previous day", cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_day(day - Days::new(1), cx))),
            )
            .child(
                widgets::icon_button("next-day", IconName::ChevronRight, "Next day", cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_day(day + Days::new(1), cx))),
            );
        (title.into(), controls.into_any_element())
    }

    pub(crate) fn render_today(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let sessions: Vec<&SessionReport> =
            self.reports.day_sessions.iter().filter(|s| s.is_active() || s.totals().cycles > 0).collect();
        let mut page = widgets::page(640., cx);
        if sessions.is_empty() {
            let today = self.reports.day == Local::now().date_naive();
            return page
                .child(
                    v_flex()
                        .pt_8()
                        .gap_2()
                        .items_center()
                        .child(div().text_lg().font_semibold().child("Nothing recorded"))
                        .child(Label::new(if today { "Work cycles you finish today show up here." } else { "No work cycles on this day." }).text_color(muted)),
                )
                .when(today, |page| {
                    page.child(h_flex().justify_center().child(self.button("go-now", "Start a session", true, cx, |this, cx| this.go(Page::Now, cx))))
                });
        }

        let t = report::by_day(&self.reports.day_sessions, local_day).remove(&self.reports.day).unwrap_or_default();
        page = page.child(stats_row(&t, cx));
        for s in sessions {
            let started = s.started_at.with_timezone(&Local).format("%H:%M").to_string();
            let goal = s.goal.clone().unwrap_or_else(|| "Session".into());
            let open = s.clone();
            let mut card = widgets::card(cx).child(
                h_flex()
                    .id(SharedString::from(format!("session-{}", s.id)))
                    .px_3()
                    .py_2p5()
                    .gap_3()
                    .items_center()
                    .cursor_pointer()
                    .hover(|row| row.bg(cx.theme().list_hover))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_xs().text_color(muted).child(format!(
                                "SESSION · {started}{}",
                                if s.is_active() { " · in progress" } else { "" }
                            )))
                            .child(div().font_semibold().child(goal)),
                    )
                    .child(div().text_sm().text_color(muted).child("Report"))
                    .child(gpui_kit::component::Icon::new(IconName::ChevronRight).text_color(muted))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_session(open.clone(), cx))),
            );
            if let Some(summary) = &s.summary {
                card = card.child(div().px_3().pb_2p5().text_sm().text_color(muted).child(summary.clone()));
            }
            for c in &s.cycles {
                card = card.child(self.cycle_row(s, c, true, cx));
            }
            page = page.child(card);
        }
        page
    }

    /// One cycle: its target and outcome, how long and what the judge saw; click to see its
    /// prep and review answers.
    fn cycle_row(&self, s: &SessionReport, c: &CycleReport, with_time: bool, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let key = (s.id.clone(), c.idx);
        let expanded = self.reports.expanded.contains(&key);
        let (chip, color) = match (&c.outcome_label, c.status.as_str()) {
            (Some(label), _) => (label.clone(), widgets::outcome_color(c.outcome, cx)),
            (None, "abandoned") => ("abandoned".into(), muted),
            (None, "prep") => ("prep".into(), muted),
            (None, "working") => ("working".into(), cx.theme().primary),
            (None, _) => ("not reviewed".into(), muted),
        };
        let mut meta = vec![];
        match c.worked_secs {
            Some(secs) => meta.push(report::duration(secs)),
            None if c.status == "working" => meta.push("working now".into()),
            None => {}
        }
        if c.overtime_secs() >= 60 {
            meta.push(format!("+{} over", report::duration(c.overtime_secs())));
        }
        let v = c.verdicts;
        for (n, what) in [(v.on_track, "on track"), (v.stuck, "stuck"), (v.distracted, "distracted")] {
            if n > 0 {
                meta.push(format!("{what} ×{n}"));
            }
        }
        let time = c.at().with_timezone(&Local).format("%H:%M").to_string();
        let dot = match c.outcome {
            Some(_) => widgets::outcome_color(c.outcome, cx),
            None => color,
        };
        let row = h_flex()
            .id(SharedString::from(format!("cycle-{}-{}", s.id, c.idx)))
            .px_3()
            .py_2()
            .gap_3()
            .items_start()
            .border_t_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .hover(|row| row.bg(cx.theme().list_hover))
            .child(
                div()
                    .w(px(40.))
                    .flex_none()
                    .text_sm()
                    .text_color(muted)
                    .child(if with_time { time } else { format!("#{}", c.idx) }),
            )
            .child(div().mt(px(6.)).size(px(8.)).flex_none().rounded_full().bg(dot))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(div().flex_1().min_w_0().child(c.target.clone().unwrap_or_else(|| "(no target)".into())))
                            .child(widgets::chip(chip, color)),
                    )
                    .when(!meta.is_empty(), |this| this.child(div().text_sm().text_color(muted).child(meta.join(" · ")))),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.reports.expanded.remove(&key) {
                    this.reports.expanded.insert(key.clone());
                }
                cx.notify();
            }));
        let answers: Vec<&Answer> = c.prep.iter().skip(1).chain(c.review.iter().skip(1)).collect();
        v_flex().child(row).when(expanded && !answers.is_empty(), |this| {
            this.child(v_flex().pl(px(76.)).pr_3().pb_2p5().gap_2().children(answers.into_iter().map(|a| answer(a, cx))))
        })
    }

    // ------------------------------------------------------------------ History

    pub(crate) fn history_bar(&self, cx: &mut Context<Self>) -> (SharedString, AnyElement) {
        let this = cx.entity().downgrade();
        let selected = match self.reports.span {
            Span::Week => 0,
            Span::Month => 1,
            Span::Year => 2,
        };
        let tabs = TabBar::new("span")
            .children([Tab::new("Week"), Tab::new("Month"), Tab::new("Year")])
            .selected_index(selected)
            .on_click(move |ix, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.reports.span = [Span::Week, Span::Month, Span::Year][*ix];
                    this.reload(cx);
                });
            });
        let controls = h_flex()
            .flex_1()
            .gap_1()
            .items_center()
            .child(div().pl_2().child(tabs))
            .child(div().flex_1())
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(self.reports.span_label()))
            .child(widgets::icon_button("prev-span", IconName::ChevronLeft, "Earlier", cx).on_click(cx.listener(
                |this, _, _, cx| {
                    this.reports.shift_span(false);
                    this.reload(cx);
                },
            )))
            .child(widgets::icon_button("next-span", IconName::ChevronRight, "Later", cx).on_click(cx.listener(
                |this, _, _, cx| {
                    this.reports.shift_span(true);
                    this.reload(cx);
                },
            )));
        ("History".into(), controls.into_any_element())
    }

    pub(crate) fn render_history(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let sessions: Vec<&SessionReport> =
            self.reports.span_sessions.iter().filter(|s| s.totals().cycles > 0).rev().collect();
        let t = report::totals(&self.reports.span_sessions);
        let buckets = self.reports.buckets();
        let active = buckets.iter().filter(|b| b.2.cycles > 0).count();
        let unit = if self.reports.span == Span::Year { "months" } else { "days" };

        let mut page = widgets::page(760., cx).child(
            h_flex()
                .gap_3()
                .child(widgets::stat(report::duration(t.worked_secs), "focused", cx))
                .child(widgets::stat(t.cycles.to_string(), format!("cycles in {} sessions", t.sessions), cx))
                .child(widgets::stat(percent(t.hit_rate()), "targets hit", cx))
                .child(widgets::stat(format!("{active} of {}", buckets.len()), format!("active {unit}"), cx)),
        );

        page = page.child(
            h_flex()
                .gap_3()
                .items_start()
                .child(widgets::card(cx).flex_1().min_w_0().p_3().child(self.render_chart(&buckets, cx)))
                .child(
                    widgets::card(cx)
                        .w(px(220.))
                        .flex_none()
                        .p_3()
                        .gap_2()
                        .child(widgets::section_label("Outcomes", cx))
                        .child(outcome_bar(&t, cx))
                        .child(div().text_sm().text_color(muted).child(format!(
                            "{} yes · {} half · {} no",
                            t.hits, t.partials, t.misses
                        )))
                        .child(div().pt_2().child(widgets::section_label("AI judge", cx)))
                        .child(div().text_sm().text_color(muted).child(match t.verdicts.total() {
                            0 => "No check-ins.".to_string(),
                            n => format!(
                                "{} on track · {} stuck · {} distracted ({n} check-ins)",
                                t.verdicts.on_track, t.verdicts.stuck, t.verdicts.distracted
                            ),
                        })),
                ),
        );

        if sessions.is_empty() {
            return page.child(Label::new("No sessions in this range.").text_color(muted));
        }
        let mut list = widgets::card(cx);
        for (ix, s) in sessions.into_iter().enumerate() {
            let open = s.clone();
            let outcomes: Vec<Option<Outcome>> = s.cycles.iter().map(|c| c.outcome).collect();
            let totals = s.totals();
            list = list.child(
                h_flex()
                    .id(("history-session", ix))
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .when(ix > 0, |row| row.border_t_1().border_color(cx.theme().border))
                    .cursor_pointer()
                    .hover(|row| row.bg(cx.theme().list_hover))
                    .child(
                        div()
                            .w(px(72.))
                            .flex_none()
                            .text_sm()
                            .text_color(muted)
                            .child(s.started_at.with_timezone(&Local).format("%a %-d %b").to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(s.goal.clone().unwrap_or_else(|| "Session".into())),
                    )
                    .child(widgets::pips(&outcomes, None, None, cx))
                    .child(
                        div()
                            .w(px(64.))
                            .flex_none()
                            .text_right()
                            .text_sm()
                            .text_color(muted)
                            .child(report::duration(totals.worked_secs)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_session(open.clone(), cx))),
            );
        }
        page.child(v_flex().gap_2().child(widgets::section_label("Sessions", cx)).child(list))
    }

    /// Focused time per bucket, overtime lighter on top. Click a day to open it.
    fn render_chart(&self, buckets: &[(String, NaiveDate, Totals)], cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let hour = 3600u64;
        let top = buckets.iter().map(|b| b.2.worked_secs).max().unwrap_or(0).max(hour).div_ceil(hour) * hour;
        let accent = cx.theme().primary;
        let year = self.reports.span == Span::Year;
        let gap = if buckets.len() > 14 { px(3.) } else { px(10.) };
        let bars = h_flex().h(px(130.)).gap(gap).items_end().border_b_1().border_color(cx.theme().border).children(
            buckets.iter().enumerate().map(|(ix, (_, day, t))| {
                let day = *day;
                let work = t.worked_secs.saturating_sub(t.overtime_secs) as f32 / top as f32;
                let over = t.overtime_secs as f32 / top as f32;
                v_flex()
                    .id(("bar", ix))
                    .flex_1()
                    .h_full()
                    .justify_end()
                    .when(t.cycles > 0, |bar| {
                        bar.cursor_pointer()
                            .tooltip({
                                let text = format!("{} · {}", day.format(if year { "%B" } else { "%a %-d %b" }), report::duration(t.worked_secs));
                                move |window, cx| gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if year {
                                    this.reports.span = Span::Month;
                                    this.reports.anchor = day;
                                    this.reload(cx);
                                } else {
                                    this.open_day(day, cx);
                                }
                            }))
                    })
                    .child(div().w_full().h(relative(over)).bg(accent.opacity(0.35)).rounded_t(px(3.)))
                    .child(div().w_full().h(relative(work)).bg(accent).when(over == 0., |d| d.rounded_t(px(3.))))
            }),
        );
        let labels = h_flex().gap(gap).children(
            buckets
                .iter()
                .map(|(label, ..)| div().flex_1().min_w_0().text_xs().text_color(muted).text_center().child(label.clone())),
        );
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .child(widgets::section_label("Focused time", cx))
                    .child(div().text_xs().text_color(muted).child(format!("top {} h", top / hour))),
            )
            .child(bars)
            .child(labels)
    }

    // ------------------------------------------------------------------ A session

    pub(crate) fn session_bar(&self, s: &SessionReport, cx: &mut Context<Self>) -> (SharedString, AnyElement) {
        let start = s.started_at.with_timezone(&Local);
        let mut title = start.format("%a %-d %b · %H:%M").to_string();
        if let Some(end) = s.ended_at {
            title.push_str(&format!(" – {}", end.with_timezone(&Local).format("%H:%M")));
        }
        let markdown = s.markdown(&start.format("%a %-d %b %Y").to_string());
        let controls = h_flex()
            .flex_1()
            .gap_1()
            .items_center()
            .child(div().flex_1())
            .when(self.reports.copied, |row| row.child(div().text_sm().text_color(cx.theme().muted_foreground).child("Copied")))
            .child(widgets::icon_button("copy", IconName::Copy, "Copy as Markdown", cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(markdown.clone()));
                    this.reports.copied = true;
                    cx.notify();
                },
            )))
            .when(!s.is_active(), |row| {
                row.child(widgets::icon_button("delete", IconName::Delete, "Delete session", cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.reports.confirm_delete = true;
                        cx.notify();
                    },
                )))
            });
        let back = widgets::icon_button("back", IconName::ChevronLeft, "Back", cx).on_click(cx.listener(|this, _, _, cx| {
            this.reports.close();
            cx.notify();
        }));
        let controls = h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .items_center()
            .child(back)
            .child(div().font_semibold().whitespace_nowrap().overflow_hidden().text_ellipsis().child(title))
            .child(controls);
        (SharedString::default(), controls.into_any_element())
    }

    pub(crate) fn render_session(&self, s: &SessionReport, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let t = s.totals();
        let mut page = widgets::page(640., cx);

        if self.reports.confirm_delete {
            let id = s.id.clone();
            page = page.child(
                widgets::card(cx)
                    .p_3()
                    .gap_2()
                    .child(Label::new("Delete this session?").font_semibold())
                    .child(
                        Label::new("Its cycles, answers and the judge's notes are deleted too. Parked thoughts stay. This can't be undone.")
                            .text_color(muted),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                widgets::button("confirm-delete", "Delete session", true, self.busy, cx)
                                    .on_click(cx.listener(move |this, _, _, cx| this.delete_session(id.clone(), cx))),
                            )
                            .child(self.button("cancel-delete", "Cancel", false, cx, |this, cx| {
                                this.reports.confirm_delete = false;
                                cx.notify();
                            })),
                    ),
            );
        }

        page = page
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xl().font_semibold().child(s.goal.clone().unwrap_or_else(|| "Session".into())))
                    .child(div().text_sm().text_color(muted).child(match s.status.as_str() {
                        "abandoned" => "Abandoned".to_string(),
                        "active" => "In progress".to_string(),
                        _ => format!("{} done", cycles(t.cycles)),
                    })),
            )
            .child(stats_row(&t, cx));

        let plan: Vec<&Answer> = s.prep.iter().skip(1).collect();
        if !plan.is_empty() {
            page = page.child(
                v_flex()
                    .gap_2()
                    .child(widgets::section_label("Plan", cx))
                    .child(widgets::card(cx).p_3().gap_2().children(plan.into_iter().map(|a| answer(a, cx)))),
            );
        }
        if !s.cycles.is_empty() {
            let mut card = widgets::card(cx);
            for c in &s.cycles {
                card = card.child(self.cycle_row(s, c, false, cx));
            }
            page = page.child(v_flex().gap_2().child(widgets::section_label("Cycles", cx)).child(card));
        }
        if !s.debrief.is_empty() {
            page = page.child(
                v_flex()
                    .gap_2()
                    .child(widgets::section_label("Debrief", cx))
                    .child(widgets::card(cx).p_3().gap_2().children(s.debrief.iter().map(|a| answer(a, cx)))),
            );
        }
        page
    }
}

fn stats_row(t: &Totals, cx: &App) -> Div {
    h_flex()
        .gap_3()
        .child(widgets::stat(report::duration(t.worked_secs), "focused", cx))
        .child(widgets::stat(t.cycles.to_string(), if t.cycles == 1 { "cycle" } else { "cycles" }, cx))
        .child(widgets::stat(format!("{} / {}", t.hits, t.rated()), "targets hit", cx))
        .child(widgets::stat(percent(t.on_track_rate()), "on track", cx))
}

/// Hits, partials and misses as one bar.
fn outcome_bar(t: &Totals, cx: &App) -> Div {
    let parts = [(t.hits, cx.theme().success), (t.partials, cx.theme().warning), (t.misses, cx.theme().danger)];
    let total = t.rated().max(1) as f32;
    h_flex()
        .h(px(8.))
        .w_full()
        .rounded(px(4.))
        .overflow_hidden()
        .bg(cx.theme().border)
        .children(parts.into_iter().filter(|(n, _)| *n > 0).map(|(n, c)| div().h_full().w(relative(n as f32 / total)).bg(c)))
}

/// A question as asked, and its answer.
fn answer(a: &Answer, cx: &App) -> Div {
    v_flex()
        .gap_0p5()
        .child(div().text_sm().text_color(cx.theme().muted_foreground).child(a.prompt.clone()))
        .child(div().child(a.value.clone()))
}
