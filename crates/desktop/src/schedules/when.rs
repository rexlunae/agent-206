//! The fields that say when something runs: once, on an interval, daily,
//! weekly or on a cron expression, with what they mean in words below them.
use crate::finder::{self, Finder, Named};
use crate::forms;
use crate::ui::{self, Colors, Pressable as _};
use a206_core::scheduled::describe;
use a206_core::scheduled::form::{IntervalUnit, Repeats, Timing, WEEKDAYS, zones};
use a206_core::{Schedule, ScheduleInputError};
use field_jiff::civil::{DateTime, Time, Weekday};
use gpui_kit::component::Sizable;
use gpui_kit::component::date_picker::{DatePicker, DatePickerEvent, DatePickerState};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::time_field::{TimeField, TimeFieldEvent, TimeFieldState, TimePrecision};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, Window, div, px};
use jiff::tz::TimeZone;
use std::collections::BTreeSet;

pub struct When {
    repeats: Repeats,
    once: Entity<DatePickerState>,
    every: Entity<InputState>,
    unit: IntervalUnit,
    clock: Entity<TimeFieldState>,
    days: BTreeSet<u8>,
    cron: Entity<InputState>,
    /// Empty for the gateway's own.
    zone: String,
    /// `zone` was filled in because a one-time schedule needs one, and goes
    /// again with it: what repeats may well keep the gateway's own.
    zone_filled_in: bool,
    zones: Entity<Finder<String>>,
    /// The schedule edited, which stays as it is while the fields say it.
    was: Option<Schedule>,
}

/// The time zones to choose from. A one-time schedule needs a named one.
fn offered(repeats: Repeats, current: &str) -> Vec<Named<String>> {
    let own =
        (repeats != Repeats::Once).then(|| Named::new(String::new(), "The gateway’s time zone"));
    let named = zones(current)
        .into_iter()
        .map(|zone| Named::new(zone.clone(), zone));
    own.into_iter().chain(named).collect()
}

impl When {
    /// The fields for a new schedule, or as `was` has them.
    pub fn new(was: Option<Schedule>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let here = TimeZone::system();
        let start = was
            .as_ref()
            .map_or_else(|| Timing::new(&here), |was| Timing::of(was, &here));
        let once = cx.new(|cx| {
            let mut picker = DatePickerState::new(window, cx)
                .first_day_of_week(Weekday::Monday)
                .date_format("%a %-d %b %Y, %H:%M")
                .default_time(Time::constant(9, 0, 0, 0))
                .time_precision(TimePrecision::Minute);
            let at = format!("{}T{}", start.date, start.time);
            if let Ok(at) = at.parse::<DateTime>() {
                picker.set_date_time(at, window, cx);
            }
            picker
        });
        cx.subscribe(&once, |_, _, _: &DatePickerEvent, cx| cx.notify())
            .detach();
        let clock = cx.new(|cx| {
            let mut field = TimeFieldState::new(window, cx);
            if let Ok(time) = start.clock.parse::<Time>() {
                field.set_time(time, window, cx);
            }
            field
        });
        cx.subscribe(&clock, |_, _, _: &TimeFieldEvent, cx| cx.notify())
            .detach();
        let zones = finder::finder(
            offered(start.repeats, &start.zone),
            Some(&start.zone),
            window,
            cx,
            |when: &mut Self, zone, _| {
                when.zone = zone;
                when.zone_filled_in = false;
            },
        );
        Self {
            repeats: start.repeats,
            once,
            every: forms::line(start.every, "", window, cx),
            unit: start.unit,
            clock,
            days: start.days.into_iter().collect(),
            cron: forms::line(start.cron, "0 9 * * 1-5", window, cx),
            zone: start.zone,
            zone_filled_in: false,
            zones,
            was,
        }
    }

    fn timing(&self, cx: &App) -> Timing {
        let once = self.once.read(cx).date_time().start();
        let written = |format| {
            once.map(|at| at.strftime(format).to_string())
                .unwrap_or_default()
        };
        Timing {
            repeats: self.repeats,
            date: written("%Y-%m-%d"),
            time: written("%H:%M"),
            zone: self.zone.clone(),
            every: forms::written(&self.every, cx),
            unit: self.unit,
            clock: self.clock.read(cx).time().strftime("%H:%M").to_string(),
            days: self.days.iter().copied().collect(),
            cron: forms::written(&self.cron, cx),
        }
    }

    /// The schedule the fields describe, or why they cannot be one.
    pub fn schedule(&self, cx: &App) -> Option<Result<Schedule, ScheduleInputError>> {
        let timing = self.timing(cx);
        match &self.was {
            Some(was) => timing.revised(was, &TimeZone::system()),
            None => timing.schedule(),
        }
    }

    fn repeat(&mut self, repeats: Repeats, window: &mut Window, cx: &mut Context<Self>) {
        self.repeats = repeats;
        if repeats == Repeats::Once && self.zone.is_empty() {
            self.zone = Timing::new(&TimeZone::system()).zone;
            self.zone_filled_in = true;
        } else if repeats != Repeats::Once && std::mem::take(&mut self.zone_filled_in) {
            self.zone.clear();
        }
        let all = offered(repeats, &self.zone);
        finder::offer(&self.zones, all, Some(&self.zone), window, cx);
        cx.notify();
    }

    fn zone(&self, cx: &App) -> Div {
        let field = finder::field("Time zone", &self.zones);
        forms::field("Time zone", None, div().w(px(210.)).child(field), cx)
    }

    /// The days of the week, each on or off.
    fn days(&self, cx: &mut Context<Self>) -> Div {
        let c = Colors::of(cx);
        let mut row = div().flex().gap_1();
        for (day, label) in WEEKDAYS {
            let on = self.days.contains(&day);
            let short: String = label.chars().take(3).collect();
            row = row.child(
                div()
                    .id(label)
                    .debug_selector(|| label.to_owned())
                    .px_2()
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .pressable(cx)
                    .aria_label(label)
                    .aria_toggled(on.into())
                    .text_sm()
                    .when(on, |b| {
                        b.bg(c.accent_subtle)
                            .border_color(c.accent)
                            .text_color(c.accent_text)
                    })
                    .when(!on, |b| {
                        b.border_color(c.border)
                            .text_color(c.muted)
                            .hover(|b| b.bg(c.hover))
                    })
                    .child(short)
                    .on_click(cx.listener(move |when, _: &ClickEvent, _, cx| {
                        if !when.days.remove(&day) {
                            when.days.insert(day);
                        }
                        cx.notify();
                    })),
            );
        }
        forms::field("Days", None, row, cx)
    }

    fn fields(&self, cx: &mut Context<Self>) -> Div {
        let row = div().flex().flex_wrap().items_start().gap_4();
        match self.repeats {
            Repeats::Once => {
                let picker = ui::filled(
                    "Date and time",
                    DatePicker::new(&self.once)
                        .small()
                        .accessibility_label("Date and time")
                        .placeholder("Choose a day"),
                );
                row.child(forms::field(
                    "Date and time",
                    None,
                    div().w(px(240.)).child(picker),
                    cx,
                ))
                .child(self.zone(cx))
            }
            Repeats::Every => {
                let this = cx.entity().downgrade();
                let units = IntervalUnit::ALL.map(|unit| (unit, unit.label().into()));
                let unit = ui::choice("Unit", &self.unit, units.to_vec(), move |unit, _, cx| {
                    this.update(cx, |when, cx| {
                        when.unit = unit;
                        cx.notify();
                    })
                    .ok();
                });
                let amount =
                    ui::filled("Every", Input::new(&self.every).small().aria_label("Every"));
                row.child(forms::field(
                    "Every",
                    Some("At least a minute, counted from when this is saved."),
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(80.)).child(amount))
                        .child(unit),
                    cx,
                ))
            }
            Repeats::Daily | Repeats::Weekly => {
                let clock = ui::filled("Time", TimeField::new(&self.clock).small());
                let weekly = self.repeats == Repeats::Weekly;
                row.when(weekly, |row| row.child(self.days(cx)))
                    .child(forms::field("Time", None, clock, cx))
                    .child(self.zone(cx))
            }
            Repeats::Cron => row
                .child(
                    forms::line_field(
                        "Cron expression",
                        Some("Five fields, or six with seconds first."),
                        &self.cron,
                        cx,
                    )
                    .w(px(240.)),
                )
                .child(self.zone(cx)),
        }
    }

    /// What the fields say, in words, or what is wrong with them.
    fn said(&self, cx: &App) -> Option<AnyElement> {
        let c = Colors::of(cx);
        let line = div().text_sm();
        match self.schedule(cx)? {
            Ok(schedule) => Some(
                line.text_color(c.accent_text)
                    .child(describe(&schedule, &TimeZone::system()))
                    .into_any_element(),
            ),
            Err(error) => Some(
                line.text_color(c.danger_text)
                    .child(error.to_string())
                    .into_any_element(),
            ),
        }
    }
}

impl Render for When {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let repeats = ui::segmented(
            "repeats",
            self.repeats,
            &Repeats::ALL.map(|repeats| (repeats, repeats.label())),
            move |repeats, window, cx| {
                this.update(cx, |when, cx| when.repeat(repeats, window, cx))
                    .ok();
            },
            cx,
        );
        forms::fields()
            .child(forms::field("Repeats", None, repeats, cx))
            .child(self.fields(cx))
            .children(self.said(cx))
    }
}
