//! Domain controls for schedules; the gateway remains the validation authority.
use a206_core::scheduled::form::{IntervalUnit, zones};
use fc_dioxus::prelude::*;

#[component]
pub(super) fn IntervalFields(amount: Signal<String>, unit: Signal<IntervalUnit>) -> Element {
    let selected = use_memo(move || Some(unit().label().to_owned()));
    rsx! {
        Field { label: rsx! { "Repeat every" }, hint: rsx! { "At least one minute, counted from when the gateway accepts the schedule. Days and weeks are fixed durations." }, error: unit().duration(&amount()).is_none().then(|| rsx! { "Choose an interval of at least one minute, using a whole number." }),
            Input { aria_label: "Interval amount", r#type: InputType::Number, min: if unit() == IntervalUnit::Seconds { "60" } else { "1" }, step: "1", value: ReadSignal::from(amount), oninput: move |v| amount.set(v) }
        }
        Field { label: rsx! { "Unit" },
            Select { label: name!("Interval unit"), value: ReadSignal::from(selected),
                options: IntervalUnit::ALL.into_iter().map(|u| SelectChoice::new(u.label(), u.label())).collect(),
                onchange: move |v| if let Some(chosen) = IntervalUnit::ALL.into_iter().find(|u| u.label() == v) { unit.set(chosen); }
            }
        }
    }
}

#[component]
pub(super) fn WeekdayChoice(day: u8, label: &'static str, days: Signal<Vec<u8>>) -> Element {
    let checked = use_memo(move || CheckState::from(days.read().contains(&day)));
    rsx! { Checkbox { label: rsx! { "{label}" }, checked: ReadSignal::from(checked), onchange: move |on| {
        let mut chosen = days.write();
        chosen.retain(|value| *value != day);
        if on { chosen.push(day); }
    } } }
}

#[component]
pub(super) fn ZoneSelector(mut zone: Signal<String>, gateway_default: bool) -> Element {
    let selected = use_memo(move || Some(zone()));
    // A zone can be usable even when this machine cannot list it, so the
    // one chosen is always there; it is never swapped for another.
    let mut options: Vec<_> = zones(&zone())
        .into_iter()
        .map(|zone| SelectChoice::new(&zone, &zone))
        .collect();
    if gateway_default {
        options.insert(0, SelectChoice::new("", "Gateway time zone"));
    }
    rsx! { Field { label: rsx! { "Time zone" }, hint: rsx! { "Type a region or city while the list is open to jump to it." },
        Select { label: name!("Schedule time zone"), value: ReadSignal::from(selected), options,
            placeholder: "Choose time zone", onchange: move |value| zone.set(value)
        }
    } }
}
