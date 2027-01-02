//! Buffered calendar metadata and the native rich description editor.
//! Nothing is written to the calendar until the dialog's Save succeeds.
use crate::{
    AppWindow, CalendarDescription, CalendarEditorForm, ComposeEditorTile, EventReminders,
    compose_editor::{ComposeEditorStyle, LazyComposeEditor},
    rich_compose::{ComposeSelection, Markdown, RichComposeDocument},
};
use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, TimeZone};
use flectar_mail_core::calendar::editor::{EventEditorDetails, EventEditorPatch};
use flectar_mail_core::models::Address;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, rc::Rc};

const LEADS: [i64; 10] = [0, 5, 10, 15, 30, 60, 120, 1440, 2880, 10080];
const WEEKDAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

/// The day the weekday boxes start on, as the calendar's weeks do: 0 for
/// Monday.
fn first_weekday(app: &AppWindow) -> usize {
    usize::try_from(app.global::<crate::DateTimeFields>().get_first_weekday()).unwrap_or(0) % 7
}

/// The weekday boxes' model, from the first day of the week, for days kept
/// from Monday.
fn shown_weekdays(days: [bool; 7], first: usize) -> ModelRc<bool> {
    ModelRc::new(VecModel::from(
        (0..7)
            .map(|shown| days[(shown + first) % 7])
            .collect::<Vec<_>>(),
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RepeatForm {
    index: i32,
    interval: String,
    end: i32,
    count: String,
    until: String,
    custom: String,
    weekdays: [bool; 7],
    monthly_mode: i32,
    month_day: String,
    month_ordinal: i32,
    month_weekday: i32,
}

impl RepeatForm {
    fn from_rule(rule: Option<&str>, date: &str) -> Self {
        let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok();
        let weekday = date.map_or(0, |date| date.weekday().num_days_from_monday() as usize);
        let mut form = Self {
            index: 0,
            interval: "1".into(),
            end: 0,
            count: "10".into(),
            until: date.map_or_else(String::new, |date| date.format("%Y-%m-%d").to_string()),
            custom: rule.unwrap_or_default().into(),
            weekdays: std::array::from_fn(|index| index == weekday),
            monthly_mode: 0,
            month_day: date.map_or(1, |date| date.day()).to_string(),
            month_ordinal: date.map_or(0, |date| (date.day0() / 7) as i32),
            month_weekday: weekday as i32,
        };
        let Some(rule) = rule else {
            return form;
        };
        form.index = 7;
        let normalized = rule.to_ascii_uppercase();
        let mut fields = std::collections::HashMap::new();
        for field in normalized.split(';') {
            let Some((key, value)) = field.split_once('=') else {
                return form;
            };
            if fields.insert(key, value).is_some() {
                return form;
            }
        }
        if fields.keys().any(|key| {
            !matches!(
                *key,
                "FREQ" | "INTERVAL" | "COUNT" | "UNTIL" | "BYDAY" | "BYMONTHDAY" | "WKST"
            )
        }) || fields.get("WKST").is_some_and(|day| *day != "MO")
            || (fields.contains_key("COUNT") && fields.contains_key("UNTIL"))
        {
            return form;
        }
        let byday = fields.get("BYDAY").copied();
        let bymonthday = fields.get("BYMONTHDAY").copied();
        let index = match fields.get("FREQ").copied() {
            Some("DAILY") if byday.is_none() && bymonthday.is_none() => 1,
            Some("WEEKLY") if bymonthday.is_none() => {
                if let Some(days) = byday {
                    form.weekdays = [false; 7];
                    for day in days.split(',') {
                        let Some(index) = WEEKDAYS.iter().position(|code| *code == day) else {
                            return form;
                        };
                        form.weekdays[index] = true;
                    }
                }
                if form.weekdays == [true, true, true, true, true, false, false] {
                    3
                } else {
                    2
                }
            }
            Some("MONTHLY") => {
                match (byday, bymonthday) {
                    (None, None) => {}
                    (None, Some(day)) => {
                        let Some(day) =
                            day.parse::<u32>().ok().filter(|day| (1..=31).contains(day))
                        else {
                            return form;
                        };
                        form.month_day = day.to_string();
                    }
                    (Some(day), None) => {
                        if day.len() < 3 || !day.is_ascii() {
                            return form;
                        }
                        let (ordinal, day) = day.split_at(day.len() - 2);
                        let Some(weekday) = WEEKDAYS.iter().position(|code| *code == day) else {
                            return form;
                        };
                        let Some(ordinal) = ordinal
                            .parse::<i32>()
                            .ok()
                            .filter(|n| (1..=5).contains(n) || (-5..=-1).contains(n))
                        else {
                            return form;
                        };
                        form.monthly_mode = 1;
                        form.month_ordinal = if ordinal > 0 {
                            ordinal - 1
                        } else {
                            4 - ordinal
                        };
                        form.month_weekday = weekday as i32;
                    }
                    _ => return form,
                }
                5
            }
            Some("YEARLY") if byday.is_none() && bymonthday.is_none() => 6,
            _ => return form,
        };
        form.index = index;
        form.interval = fields.get("INTERVAL").copied().unwrap_or("1").into();
        // Every weekday repeats every week and every two weeks every second
        // one. The interval field, which neither shows, stays at 1 for them.
        match (index, form.interval.parse::<u32>()) {
            (3, Ok(1)) => {}
            (2 | 3, Ok(2)) => {
                form.index = 4;
                form.interval = "1".into();
            }
            (3, _) => form.index = 2,
            _ => {}
        }
        if let Some(count) = fields.get("COUNT") {
            form.end = 1;
            form.count = count.to_string();
        }
        if let Some(until) = fields.get("UNTIL") {
            form.end = 2;
            if let Some((at, all_day)) = flectar_mail_core::calendar::editor::rule_end(until) {
                form.until = if all_day {
                    chrono::Utc
                        .timestamp_millis_opt(at)
                        .unwrap()
                        .format("%Y-%m-%d")
                        .to_string()
                } else {
                    Local
                        .timestamp_millis_opt(at)
                        .unwrap()
                        .format("%Y-%m-%d")
                        .to_string()
                };
            } else {
                form.index = 7;
            }
        }
        form
    }

    fn read(app: &AppWindow) -> Self {
        let ui = app.global::<CalendarEditorForm>();
        let first = first_weekday(app);
        Self {
            index: ui.get_repeat_index(),
            interval: ui.get_interval().to_string(),
            end: ui.get_end_index(),
            count: ui.get_count().to_string(),
            until: ui.get_until().to_string(),
            custom: ui.get_custom_rule().to_string(),
            weekdays: std::array::from_fn(|day| {
                ui.get_weekdays()
                    .row_data((day + 7 - first) % 7)
                    .unwrap_or(false)
            }),
            monthly_mode: ui.get_monthly_mode(),
            month_day: ui.get_month_day().to_string(),
            month_ordinal: ui.get_month_ordinal(),
            month_weekday: ui.get_month_weekday(),
        }
    }

    fn rule(&self, all_day: bool) -> Result<String, &'static str> {
        if self.index == 0 {
            return Ok(String::new());
        }
        if self.index == 7 {
            flectar_mail_core::calendar::editor::validate_rule(self.custom.trim())
                .map_err(|_| "rule")?;
            return Ok(self.custom.clone());
        }
        // Every weekday and every two weeks are presets, not multipliers on
        // the interval field, which shows for neither.
        let interval = match self.index {
            3 => 1,
            4 => 2,
            _ => self
                .interval
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=10_000).contains(n))
                .ok_or("interval")?,
        };
        let mut rule = match self.index {
            1 => "FREQ=DAILY".to_owned(),
            2 | 4 => {
                let days = WEEKDAYS
                    .iter()
                    .zip(self.weekdays)
                    .filter_map(|(day, selected)| selected.then_some(*day))
                    .collect::<Vec<_>>();
                if days.is_empty() {
                    return Err("weekdays");
                }
                format!("FREQ=WEEKLY;BYDAY={}", days.join(","))
            }
            3 => "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_owned(),
            5 => {
                if self.monthly_mode == 0 {
                    let day = self
                        .month_day
                        .trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|day| (1..=31).contains(day))
                        .ok_or("month-day")?;
                    format!("FREQ=MONTHLY;BYMONTHDAY={day}")
                } else {
                    let weekday = usize::try_from(self.month_weekday)
                        .ok()
                        .and_then(|index| WEEKDAYS.get(index))
                        .ok_or("month-day")?;
                    let ordinal = match self.month_ordinal {
                        0..=4 => self.month_ordinal + 1,
                        5..=9 => 4 - self.month_ordinal,
                        _ => return Err("month-day"),
                    };
                    format!("FREQ=MONTHLY;BYDAY={ordinal}{weekday}")
                }
            }
            6 => "FREQ=YEARLY".to_owned(),
            _ => return Err("rule"),
        };
        if interval != 1 {
            rule.push_str(&format!(";INTERVAL={interval}"));
        }
        match self.end {
            1 => {
                let count = self
                    .count
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=10_000).contains(n))
                    .ok_or("count")?;
                rule.push_str(&format!(";COUNT={count}"));
            }
            2 => {
                let date = NaiveDate::parse_from_str(self.until.trim(), "%Y-%m-%d")
                    .map_err(|_| "until")?;
                let until = if all_day {
                    date.format("%Y%m%d").to_string()
                } else {
                    Local
                        .from_local_datetime(&date.and_hms_opt(23, 59, 59).ok_or("until")?)
                        .latest()
                        .ok_or("until")?
                        .with_timezone(&chrono::Utc)
                        .format("%Y%m%dT%H%M%SZ")
                        .to_string()
                };
                rule.push_str(&format!(";UNTIL={until}"));
            }
            _ => {}
        }
        Ok(rule)
    }
}

/// The addresses in an attendees field, each once, as a recipient field
/// reads them, or the first entry that isn't an email address.
pub(crate) fn parse_attendees(field: &str) -> Result<Vec<Address>, String> {
    let mut attendees: Vec<Address> = Vec::new();
    for entry in crate::recipient_field::recipient_entries(field) {
        let address = crate::recipient_field::parse_address(entry)
            .ok()
            .filter(|address| flectar_mail_core::carddav::vcard::usable_email(&address.email))
            .ok_or_else(|| entry.to_owned())?;
        if !attendees
            .iter()
            .any(|known| known.email.eq_ignore_ascii_case(&address.email))
        {
            attendees.push(address);
        }
    }
    Ok(attendees)
}

/// People as an attendees field shows them, which [`parse_attendees`] reads
/// back: "Name <address>", the name quoted when it has a separator.
pub(crate) fn attendees_text(people: &[Address]) -> String {
    people
        .iter()
        .map(|person| {
            let name = person.name.as_deref().map(str::trim).unwrap_or_default();
            if name.is_empty() || name.eq_ignore_ascii_case(&person.email) {
                person.email.clone()
            } else if name.contains([',', ';', '"', '<', '>', '\\']) {
                let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{quoted}\" <{}>", person.email)
            } else {
                format!("{name} <{}>", person.email)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Rendered HTML may normalize paragraph spacing, CRLF and non-breaking
/// spaces. Those differences are harmless; different words are not.
fn same_description_text(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

fn load_description(
    document: &mut RichComposeDocument,
    html: Option<&str>,
    description: &str,
) -> bool {
    document.reset();
    if let Some(html) = html
        && same_description_text(
            &flectar_mail_core::calendar::editor::html_plain_text(html),
            description,
        )
        && (document.load_html(html, description).is_some()
            || document.load_foreign_html(html).is_some())
        && same_description_text(
            &document.body_html().map_or_else(
                || document.plain_text(),
                |html| flectar_mail_core::calendar::editor::html_plain_text(&html),
            ),
            description,
        )
    {
        return true;
    }
    document.reset();
    document.load(description, 0, 0);
    false
}

fn reminder_minutes(amount: &str, unit: i32) -> Option<i64> {
    let multiplier = match unit {
        0 => 1,
        1 => 60,
        2 => 1440,
        3 => 10080,
        _ => return None,
    };
    amount
        .trim()
        .parse::<i64>()
        .ok()?
        .checked_mul(multiplier)
        .filter(|value| (0..=flectar_mail_core::calendar::alarms::MAX_LEAD_MINUTES).contains(value))
}

fn with_suggested_category(current: &str, suggestion: &str) -> String {
    let suggestion = suggestion.trim();
    let mut categories = current
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if suggestion.is_empty()
        || categories
            .iter()
            .any(|name| name.to_lowercase() == suggestion.to_lowercase())
    {
        return current.to_owned();
    }
    // Choosing an existing category appends it. Never overwrite a typed
    // category just because its name happens to be a prefix of this one.
    categories.push(suggestion);
    categories.join("; ")
}

#[derive(Default)]
pub(crate) struct CalendarForm {
    document: RichComposeDocument,
    surface: Rc<RefCell<LazyComposeEditor>>,
    opened_categories: String,
    opened_text: String,
    opened_html: Option<String>,
    /// The description opened with its formatting.
    opened_formatted: bool,
    opened_repeat: Option<RepeatForm>,
    opened_all_day: bool,
    opened_times: (Option<NaiveDateTime>, Option<NaiveDateTime>),
    opened_title: String,
    opened_location: String,
    opened_calendar: i32,
    floating: bool,
    opened_reminders: Vec<i64>,
    /// What the event has if none are saved with it: its own, or a new one's
    /// usual ones.
    usual_reminders: Vec<i64>,
    reminders: Vec<i64>,
    // The reminder rows and their choices, changed in place, so a row being
    // changed keeps its controls and their keyboard focus.
    reminder_rows: Rc<VecModel<i32>>,
    reminder_labels: Rc<VecModel<slint::SharedString>>,
    choices: Vec<i64>,
    creating: bool,
    opened_attendees: String,
    // Who may see a new event, and whether its time stays free, as the event
    // it copies has it. The form doesn't show them.
    class: Option<String>,
    free: bool,
    // The message a new event was made from, as its `mid:` address, which
    // the event keeps.
    link: Option<String>,
}

impl CalendarForm {
    pub(crate) fn open(
        &mut self,
        app: &AppWindow,
        details: EventEditorDetails,
        description: &str,
        mut reminders: Vec<i64>,
        other_reminders: bool,
        creating: bool,
    ) {
        let rich_loaded =
            load_description(&mut self.document, details.html.as_deref(), description);
        self.document.mark_saved();
        self.opened_text = self.document.text().to_owned();
        self.opened_html = self.document.body_html();
        self.opened_formatted = rich_loaded;
        app.global::<CalendarDescription>().set_preedit("".into());
        app.global::<CalendarDescription>().set_scroll_y(0.0);
        app.global::<CalendarDescription>()
            .set_link_editor_open(false);
        self.opened_categories = details.categories.join("; ");
        self.creating = creating;
        self.class = details.class.filter(|_| creating);
        self.free = details.free && creating;
        self.floating = details.floating;
        reminders.sort_unstable();
        reminders.dedup();
        self.opened_reminders = reminders.clone();
        self.usual_reminders = reminders.clone();
        self.reminders = reminders;
        self.choices = LEADS.to_vec();
        let ui = app.global::<CalendarEditorForm>();
        ui.set_categories(self.opened_categories.as_str().into());
        // Even a standard rule stays verbatim until its controls change.
        let repeat = RepeatForm::from_rule(
            details.rrule.as_deref(),
            &app.global::<crate::CalendarEditorTimes>().get_start_date(),
        );
        ui.set_repeat_index(repeat.index);
        ui.set_custom_rule(repeat.custom.into());
        ui.set_interval(repeat.interval.into());
        ui.set_count(repeat.count.into());
        ui.set_end_index(repeat.end);
        ui.set_until(repeat.until.into());
        ui.set_weekdays(shown_weekdays(repeat.weekdays, first_weekday(app)));
        ui.set_monthly_mode(repeat.monthly_mode);
        ui.set_month_day(repeat.month_day.into());
        ui.set_month_ordinal(repeat.month_ordinal);
        ui.set_month_weekday(repeat.month_weekday);
        ui.set_repeat_days_changed(details.rrule.is_some());
        ui.set_recurrence_changeable(!details.has_overrides);
        ui.set_custom_reminder("".into());
        ui.set_reminder_unit(0);
        ui.set_error("".into());
        ui.set_recurrence_error("".into());
        ui.set_reminder_error("".into());
        ui.set_description_error("".into());
        ui.set_description_notice(
            if !rich_loaded
                && details
                    .html
                    .as_ref()
                    .is_some_and(|html| !html.trim().is_empty())
            {
                ui.invoke_validation_error("description-format".into())
            } else {
                "".into()
            },
        );
        ui.set_categories_error("".into());
        ui.set_attendees("".into());
        ui.set_attendees_error("".into());
        ui.set_inviting(false);
        ui.set_attendee_suggestions(ModelRc::default());
        self.opened_attendees.clear();
        self.link = None;
        ui.set_other_reminders(other_reminders);
        self.opened_repeat = Some(RepeatForm::read(app));
        let times =
            crate::calendar_editor_times::fields(&app.global::<crate::CalendarEditorTimes>());
        self.opened_all_day = times.all_day;
        self.opened_times = (times.start(), times.end());
        self.opened_title = app.get_calendar_event_title().trim().to_owned();
        self.opened_location = app.get_calendar_event_location().trim().to_owned();
        self.opened_calendar = app
            .global::<crate::CalendarEditorCalendars>()
            .get_current_index();
        self.apply_reminders(app);
        self.apply(app);
    }

    /// A new event with what it opens with: also the people it invites, as
    /// the attendees field shows them, and the message it is made from (#260).
    pub(crate) fn create(&mut self, app: &AppWindow, prefill: crate::calendar::EventPrefill) {
        let usual = Self::defaults(app);
        let most = app.global::<CalendarEditorForm>().get_most_reminders();
        let reminders = prefill.reminders.map_or_else(
            || usual.clone(),
            |mut reminders| {
                reminders.sort_unstable();
                reminders.dedup();
                reminders.truncate(most.max(0) as usize);
                reminders
            },
        );
        self.open(app, prefill.details, &prefill.notes, reminders, false, true);
        self.usual_reminders = usual;
        let ui = app.global::<CalendarEditorForm>();
        ui.set_attendees(prefill.attendees.as_str().into());
        ui.set_inviting(!prefill.attendees.trim().is_empty());
        self.opened_attendees = prefill.attendees;
        self.link = prefill.link;
    }

    /// The message a new event was made from, as its `mid:` address.
    pub(crate) fn link(&self) -> Option<String> {
        self.link.clone()
    }

    /// Whom a new event invites, from the attendees field: nobody from an
    /// event only on this device or in a calendar where its owner alone
    /// invites, whose editor has no such field. Anything there that isn't an
    /// email address shows under the field, and the event isn't saved.
    pub(crate) fn attendees(&self, app: &AppWindow) -> Result<Vec<Address>, ()> {
        let ui = app.global::<CalendarEditorForm>();
        ui.set_attendees_error("".into());
        if !self.creating || !app.global::<crate::CalendarEditorCalendars>().get_invites() {
            return Ok(Vec::new());
        }
        parse_attendees(&ui.get_attendees()).map_err(|entry| {
            ui.set_attendees_error(crate::ui_message::translated(
                app,
                &crate::UiMessage::detail("“{}” is not an email address.", entry),
            ));
        })
    }

    pub(crate) fn defaults(app: &AppWindow) -> Vec<i64> {
        if app.global::<crate::CalendarEditorTimes>().get_all_day() {
            return vec![];
        }
        let mut defaults = app
            .global::<EventReminders>()
            .get_defaults()
            .iter()
            .filter_map(|i| usize::try_from(i).ok().and_then(|i| LEADS.get(i).copied()))
            .collect::<Vec<_>>();
        defaults.sort_unstable();
        defaults.dedup();
        defaults.truncate(
            app.global::<CalendarEditorForm>()
                .get_most_reminders()
                .max(0) as usize,
        );
        defaults
    }

    pub(crate) fn patch(&self, app: &AppWindow) -> Result<EventEditorPatch, String> {
        let ui = app.global::<CalendarEditorForm>();
        let categories = ui.get_categories().to_string();
        let parsed_categories = categories
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        ui.set_categories_error("".into());
        ui.set_recurrence_error("".into());
        ui.set_description_error("".into());
        if categories != self.opened_categories
            && (parsed_categories.len() > 32
                || parsed_categories
                    .iter()
                    .any(|category| category.len() > 256 || category.chars().any(char::is_control)))
        {
            let error = ui.invoke_validation_error("categories".into());
            ui.set_categories_error(error.clone());
            return Err(error.to_string());
        }
        let reminders = self.sorted_reminders();
        let reminders_chosen = reminders != self.usual_reminders;
        if reminders_chosen && reminders.len() > ui.get_most_reminders().max(0) as usize {
            let error = ui.invoke_validation_error("reminder-limit".into());
            ui.set_reminder_error(error.clone());
            return Err(error.to_string());
        }
        // A new event saves what it opened with too.
        let html = if self.description_changed() {
            Some(self.document.body_html().unwrap_or_default())
        } else {
            self.opened_html
                .clone()
                .filter(|_| self.creating && self.opened_formatted)
        };
        if html.as_ref().is_some_and(|html| html.len() > 256 * 1024) {
            let error = ui.invoke_validation_error("description".into());
            ui.set_description_error(error.clone());
            return Err(error.to_string());
        }
        let repeat = RepeatForm::read(app);
        let rule_changed = self
            .opened_repeat
            .as_ref()
            .is_some_and(|opened| *opened != repeat);
        let mode_changed =
            self.opened_all_day != app.global::<crate::CalendarEditorTimes>().get_all_day();
        let rrule = if rule_changed && ui.get_recurrence_changeable() {
            let start_date = app.global::<crate::CalendarEditorTimes>().get_start_date();
            if repeat.end == 2
                && repeat.index != 0
                && repeat.index != 7
                && repeat.until.as_str() < start_date.as_str()
            {
                let error = ui.invoke_validation_error("until".into());
                ui.set_recurrence_error(error.clone());
                return Err(error.to_string());
            }
            let mut rule = repeat
                .rule(app.global::<crate::CalendarEditorTimes>().get_all_day())
                .map_err(|code| {
                    let error = ui.invoke_validation_error(code.into());
                    ui.set_recurrence_error(error.clone());
                    error.to_string()
                })?;
            if self.floating
                && !app.global::<crate::CalendarEditorTimes>().get_all_day()
                && let Some(until) = rule.split(';').find_map(|part| part.strip_prefix("UNTIL="))
                && let Some((at, false)) = flectar_mail_core::calendar::editor::rule_end(until)
                && until.ends_with('Z')
                && let Some(wall) = Local.timestamp_millis_opt(at).single()
            {
                rule = rule.replace(
                    &format!("UNTIL={until}"),
                    &format!("UNTIL={}", wall.format("%Y%m%dT%H%M%S")),
                );
            }
            Some(rule)
        } else {
            None
        };
        let start = app.global::<crate::CalendarEditorTimes>().get_start_date();
        let effective = rrule.as_deref().unwrap_or(&repeat.custom);
        // A moved occurrence need not match its series. For existing series
        // only the core knows DTSTART on the series' own clock.
        if self.creating
            && rrule.is_some()
            && !effective.is_empty()
            && !flectar_mail_core::calendar::editor::rule_includes_date(effective, &start)
        {
            let error = ui.invoke_validation_error("start-day".into());
            ui.set_recurrence_error(error.clone());
            return Err(error.to_string());
        }
        if ui.get_microsoft()
            && (rrule.is_some() || mode_changed)
            && let Ok(date) = NaiveDate::parse_from_str(&start, "%Y-%m-%d")
            && flectar_mail_core::calendar::editor::graph_recurrence(
                Some(effective),
                date.and_hms_opt(0, 0, 0)
                    .unwrap()
                    .and_utc()
                    .timestamp_millis(),
            )
            .is_err()
        {
            let error = ui.invoke_validation_error("outlook-rule".into());
            ui.set_recurrence_error(error.clone());
            return Err(error.to_string());
        }
        Ok(EventEditorPatch {
            categories: (categories != self.opened_categories
                || (self.creating && !parsed_categories.is_empty()))
            .then_some(parsed_categories),
            html,
            rrule,
            reminders: reminders_chosen.then_some(reminders),
            class: self.class.clone(),
            free: self.free.then_some(true),
        })
    }

    /// Whether the editor still holds what it opened with, as saving reads
    /// it: spaces around the title and location aren't saved, and an
    /// all-day event's times are its days. A reminder still being typed is
    /// one Save would add.
    pub(crate) fn unchanged(&self, app: &AppWindow) -> bool {
        let ui = app.global::<CalendarEditorForm>();
        let times =
            crate::calendar_editor_times::fields(&app.global::<crate::CalendarEditorTimes>());
        times.all_day == self.opened_all_day
            && (times.start(), times.end()) == self.opened_times
            && app.get_calendar_event_title().trim() == self.opened_title
            && app.get_calendar_event_location().trim() == self.opened_location
            && app
                .global::<crate::CalendarEditorCalendars>()
                .get_current_index()
                == self.opened_calendar
            && ui.get_categories().as_str() == self.opened_categories
            && !self.reminders_changed()
            && ui.get_custom_reminder().trim().is_empty()
            && ui.get_attendees().trim() == self.opened_attendees.trim()
            && !self.description_changed()
            && self
                .opened_repeat
                .as_ref()
                .is_none_or(|opened| *opened == RepeatForm::read(app))
    }

    /// The reminders in order. Their rows keep the order they're changed in.
    fn sorted_reminders(&self) -> Vec<i64> {
        let mut reminders = self.reminders.clone();
        reminders.sort_unstable();
        reminders
    }

    fn reminders_changed(&self) -> bool {
        self.sorted_reminders() != self.opened_reminders
    }

    pub(crate) fn changed_description(&self) -> Option<String> {
        // A new event keeps the description it opened with, as one made
        // from a message has, even unchanged.
        let opened_with_one = self.creating && !self.opened_text.trim().is_empty();
        (self.description_changed() || opened_with_one).then(|| {
            self.document.body_html().map_or_else(
                || self.document.plain_text(),
                |html| {
                    flectar_mail_core::calendar::editor::html_plain_text(&html)
                        .trim()
                        .to_owned()
                },
            )
        })
    }

    fn description_changed(&self) -> bool {
        self.document.changed_since_saved()
            && (self.document.text() != self.opened_text
                || self.document.body_html() != self.opened_html)
    }

    fn style(app: &AppWindow) -> ComposeEditorStyle {
        let ui = app.global::<CalendarDescription>();
        ComposeEditorStyle {
            text: ui.get_text_color(),
            link: ui.get_link_color(),
            selection: ui.get_selection_color(),
            selected_text: ui.get_selected_text_color(),
            misspelling: ui.get_text_color(),
            fixed_width: false,
            layout_colors: crate::composer::message_colors(),
            zoom: 1.0,
        }
    }

    fn apply(&mut self, app: &AppWindow) {
        let ui = app.global::<CalendarDescription>();
        let selection = self.document.selection();
        ui.set_text(self.document.text().into());
        ui.set_anchor(selection.start);
        ui.set_cursor(selection.end);
        let marks = self.document.active_marks();
        ui.set_bold(marks.bold);
        ui.set_italic(marks.italic);
        ui.set_underline(marks.underline);
        ui.set_strike(marks.strike);
        ui.set_code(marks.code);
        let color = |choice| match choice {
            Some(Some(value)) => crate::rich_compose::css_rgb(value).into(),
            Some(None) => "none".into(),
            None => slint::SharedString::new(),
        };
        ui.set_active_color(color(marks.color));
        ui.set_active_highlight(color(marks.highlight));
        ui.set_active_family(
            marks
                .family
                .as_ref()
                .map_or("", |family| family.name())
                .into(),
        );
        ui.set_active_size(marks.size.map_or("", |size| size.name()).into());
        ui.set_active_align(marks.align.name().into());
        ui.set_active_direction(marks.direction.name().into());
        ui.set_auto_align_right(marks.auto_align_right);
        ui.set_active_link(self.document.active_link().unwrap_or_default().into());
        self.render(app);
    }

    fn render(&mut self, app: &AppWindow) {
        let ui = app.global::<CalendarDescription>();
        if ui.get_editor_width() < 1.0 {
            return;
        }
        let rendered = self.surface.borrow_mut().render(
            &self.document,
            self.document.selection(),
            ui.get_editor_width(),
            ui.get_viewport_height(),
            ui.get_scroll_y(),
            app.window().scale_factor(),
            Self::style(app),
            &ui.get_preedit(),
        );
        let tiles = rendered
            .tiles
            .into_iter()
            .map(|t| ComposeEditorTile {
                image: t.image,
                y: t.y,
                height: t.height,
            })
            .collect::<Vec<_>>();
        crate::compose_controller::show_tiles(ui.get_tiles(), tiles, |model| ui.set_tiles(model));
        ui.set_content_height(rendered.content_height);
        ui.set_caret_x(rendered.caret_x);
        ui.set_caret_y(rendered.caret_y);
        ui.set_caret_height(rendered.caret_height);
    }

    fn apply_reminders(&mut self, app: &AppWindow) {
        self.choices.extend(self.reminders.iter().copied());
        self.choices.sort_unstable();
        self.choices.dedup();
        let words = app.global::<EventReminders>();
        let labels = self
            .choices
            .iter()
            .map(|m| words.invoke_lead_label(*m as i32))
            .collect::<Vec<_>>();
        let chosen = self
            .reminders
            .iter()
            .filter_map(|m| self.choices.iter().position(|v| v == m).map(|i| i as i32))
            .collect::<Vec<_>>();
        if self.reminder_labels.iter().ne(labels.iter().cloned()) {
            self.reminder_labels.set_vec(labels);
        }
        for (row, choice) in chosen.iter().enumerate() {
            match self.reminder_rows.row_data(row) {
                Some(shown) if shown == *choice => {}
                Some(_) => self.reminder_rows.set_row_data(row, *choice),
                None => self.reminder_rows.push(*choice),
            }
        }
        while self.reminder_rows.row_count() > chosen.len() {
            self.reminder_rows.remove(chosen.len());
        }
    }
}

/// Whether the open editor holds something that ending the app would lose, as
/// closing the editor finds it: a change to the event, or a date or a time
/// whose text isn't read yet. A word an input method is still at counts too.
pub(crate) fn unsaved(app: &AppWindow) -> bool {
    if !app.get_calendar_editor_open() {
        return false;
    }
    let form = app.global::<CalendarEditorForm>();
    let shown = app.get_calendar_editor_shown();
    if shown {
        crate::input_method::finish_word(app.window());
    }
    !form.invoke_unchanged() || (shown && form.get_unread_times())
}

pub(crate) fn install(app: &AppWindow) -> Rc<RefCell<CalendarForm>> {
    let state = Rc::new(RefCell::new(CalendarForm::default()));
    {
        let form = state.borrow();
        let ui = app.global::<CalendarEditorForm>();
        ui.set_reminder_choices(ModelRc::from(form.reminder_labels.clone()));
        ui.set_reminders(ModelRc::from(form.reminder_rows.clone()));
    }
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>()
        .on_refresh_reminder_defaults(move || {
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
                && state.creating
            {
                let usual = CalendarForm::defaults(&app);
                // Reminders chosen here stay, and so do a copied event's.
                if !state.reminders_changed() && state.opened_reminders == state.usual_reminders {
                    state.reminders = usual.clone();
                    state.opened_reminders = usual.clone();
                    state.apply_reminders(&app);
                }
                state.usual_reminders = usual;
            }
        });
    let weak = app.as_weak();
    app.global::<CalendarEditorForm>()
        .on_start_date_changed(move |date| {
            if let Some(app) = weak.upgrade() {
                let ui = app.global::<CalendarEditorForm>();
                if !ui.get_repeat_days_changed() {
                    let defaults = RepeatForm::from_rule(None, &date);
                    ui.set_weekdays(shown_weekdays(defaults.weekdays, first_weekday(&app)));
                    ui.set_month_day(defaults.month_day.into());
                    ui.set_month_ordinal(defaults.month_ordinal);
                    ui.set_month_weekday(defaults.month_weekday);
                }
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>()
        .on_edited(move |text, anchor, cursor| {
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
            {
                if app.global::<CalendarDescription>().get_pasting() {
                    state.document.synchronize(&text, anchor, cursor);
                } else {
                    let markdown = if app.get_compose_markdown() {
                        Markdown::Description
                    } else {
                        Markdown::Off
                    };
                    state
                        .document
                        .type_text(&text, anchor, cursor, "", markdown);
                }
                state.apply(&app);
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>()
        .on_selection(move |text, anchor, cursor| {
            // Slint gives the new caret position before `edited`. The document
            // still has the old text then, which would replace what was typed.
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
                && text.as_str() == state.document.text()
            {
                state.document.update_selection(anchor, cursor);
                state.apply(&app);
                crate::input_method::shows_in_field(
                    app.window(),
                    LazyComposeEditor::drawn_text(&state.surface),
                );
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>().on_format(move |kind| {
        if let Some(app) = weak.upgrade()
            && let Ok(mut state) = kept.try_borrow_mut()
        {
            let selection = state.document.selection();
            let text = state.document.text().to_owned();
            if let Some(url) = kind.strip_prefix("link:") {
                state
                    .document
                    .set_link(url, &text, selection.start, selection.end);
            } else {
                state
                    .document
                    .format(&kind, &text, selection.start, selection.end);
            }
            state.apply(&app);
        }
    });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>()
        .on_apply_link(move |url, anchor, cursor| {
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
            {
                let text = state.document.text().to_owned();
                state.document.set_link(&url, &text, anchor, cursor);
                state.apply(&app);
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>()
        .on_history(move |direction| {
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
            {
                state.document.history(&direction);
                state.apply(&app);
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>().on_repaint(move || {
        if let Some(app) = weak.upgrade()
            && app.get_calendar_editor_open()
            && let Ok(mut state) = kept.try_borrow_mut()
        {
            state.render(&app);
        }
    });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>()
        .on_pointer(move |x, y, kind, shift, touch| {
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
            {
                let ui = app.global::<CalendarDescription>();
                let style = CalendarForm::style(&app);
                let selection = state.document.selection();
                let CalendarForm {
                    document, surface, ..
                } = &mut *state;
                let selected = surface.borrow_mut().handle_pointer(
                    document,
                    selection,
                    ui.get_editor_width(),
                    app.window().scale_factor(),
                    style,
                    &ui.get_preedit(),
                    x,
                    y,
                    &kind,
                    shift,
                    touch,
                );
                if let Some(selected) = selected {
                    document.update_selection(selected.start, selected.end);
                }
                state.apply(&app);
                drop(state);
                #[cfg(mobile)]
                match kind.as_str() {
                    "down" => crate::input_method::text_pressed(app.window()),
                    "up" => crate::input_method::show_keyboard_again(app.window()),
                    _ => {}
                }
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>()
        .on_key(move |key, control, shift, alt, meta| {
            let Some(app) = weak.upgrade() else {
                return false;
            };
            let Ok(mut state) = kept.try_borrow_mut() else {
                return false;
            };
            let ui = app.global::<CalendarDescription>();
            if !ui.get_preedit().is_empty() {
                return false;
            }
            if let Some(backward) =
                crate::compose_editor::delete_key(&key, control, shift, alt, meta)
            {
                state.document.delete_beside_caret(backward);
                state.apply(&app);
                return true;
            }
            let style = CalendarForm::style(&app);
            let selection = state.document.selection();
            let CalendarForm {
                document, surface, ..
            } = &mut *state;
            let selected = surface.borrow_mut().handle_navigation(
                document,
                selection,
                ui.get_editor_width(),
                app.window().scale_factor(),
                style,
                &ui.get_preedit(),
                &key,
                control,
                shift,
                alt,
                meta,
            );
            if let Some(ComposeSelection { start, end }) = selected {
                document.update_selection(start, end);
                state.apply(&app);
                true
            } else {
                false
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>().on_add_reminder(move || {
        if let Some(app) = weak.upgrade() {
            let mut state = kept.borrow_mut();
            let ui = app.global::<CalendarEditorForm>();
            if state.reminders.len() >= ui.get_most_reminders().max(0) as usize {
                ui.set_reminder_error(ui.invoke_validation_error("reminder-limit".into()));
                return;
            }
            let typed = ui.get_custom_reminder();
            let value = if typed.trim().is_empty() {
                LEADS
                    .iter()
                    .copied()
                    .find(|m| *m >= 15 && !state.reminders.contains(m))
            } else {
                reminder_minutes(&typed, ui.get_reminder_unit())
            };
            let Some(value) = value else {
                ui.set_reminder_error(ui.invoke_validation_error("reminder".into()));
                return;
            };
            if !state.reminders.contains(&value) {
                state.reminders.push(value);
                state.reminders.sort_unstable();
            }
            ui.set_custom_reminder("".into());
            ui.set_reminder_error("".into());
            state.apply_reminders(&app);
        }
    });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>()
        .on_change_reminder(move |row, index| {
            if let Some(app) = weak.upgrade() {
                let mut state = kept.borrow_mut();
                if let (Ok(row), Ok(index)) = (usize::try_from(row), usize::try_from(index))
                    && let Some(value) = state.choices.get(index).copied()
                    && row < state.reminders.len()
                {
                    state.reminders[row] = value;
                    // The same reminder twice is one. The other row goes, so
                    // the one just changed keeps its place and focus.
                    if let Some(other) = (0..state.reminders.len())
                        .find(|&i| i != row && state.reminders[i] == value)
                    {
                        state.reminders.remove(other);
                        state.reminder_rows.remove(other);
                    }
                }
                app.global::<CalendarEditorForm>()
                    .set_reminder_error("".into());
                state.apply_reminders(&app);
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>()
        .on_remove_reminder(move |row| {
            if let Some(app) = weak.upgrade() {
                let mut state = kept.borrow_mut();
                if let Ok(row) = usize::try_from(row)
                    && row < state.reminders.len()
                {
                    state.reminders.remove(row);
                }
                app.global::<CalendarEditorForm>()
                    .set_reminder_error("".into());
                state.apply_reminders(&app);
            }
        });
    let kept = state.clone();
    app.global::<CalendarEditorForm>().on_closed(move || {
        if let Ok(state) = kept.try_borrow_mut() {
            state.surface.borrow_mut().release();
        }
    });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>()
        .on_recurrence_changed(move || {
            weak.upgrade().is_some_and(|app| {
                let state = kept.borrow();
                state.opened_all_day != app.global::<crate::CalendarEditorTimes>().get_all_day()
                    || state
                        .opened_repeat
                        .as_ref()
                        .is_some_and(|opened| *opened != RepeatForm::read(&app))
            })
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>().on_unchanged(move || {
        weak.upgrade()
            .is_some_and(|app| kept.try_borrow().is_ok_and(|state| state.unchanged(&app)))
    });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>()
        .on_check_attendees(move || {
            weak.upgrade().is_some_and(|app| {
                kept.try_borrow()
                    .is_ok_and(|state| state.attendees(&app).is_ok())
            })
        });
    let weak = app.as_weak();
    app.global::<CalendarEditorForm>()
        .on_select_category(move |category| {
            if let Some(app) = weak.upgrade() {
                let ui = app.global::<CalendarEditorForm>();
                ui.set_categories(with_suggested_category(&ui.get_categories(), &category).into());
                ui.set_categories_error("".into());
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>().on_validate(move || {
        let Some(app) = weak.upgrade() else {
            return false;
        };
        let ui = app.global::<CalendarEditorForm>();
        ui.set_reminder_error("".into());
        // A custom reminder still being typed is part of the buffered form,
        // rather than silently ignored when Save takes focus from the field.
        if !ui.get_custom_reminder().trim().is_empty() {
            ui.invoke_add_reminder();
            if !ui.get_custom_reminder().trim().is_empty() {
                return false;
            }
        }
        kept.borrow().patch(&app).is_ok()
    });
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(name: Option<&str>, email: &str) -> Address {
        Address {
            name: name.map(str::to_owned),
            email: email.to_owned(),
        }
    }

    #[test]
    fn an_attendees_field_reads_back_the_people_it_shows() {
        let people = [
            person(Some("Ana Pérez"), "ana@example.com"),
            person(Some(r#"Doe, "JJ" Jane"#), "jane@example.org"),
            person(Some(r"Sales\EMEA"), "sales@example.net"),
            person(None, "team@example.net"),
            // A name that only repeats the address isn't shown.
            person(Some("bob@example.com"), "bob@example.com"),
        ];
        let text = attendees_text(&people);
        assert_eq!(
            text,
            r#"Ana Pérez <ana@example.com>, "Doe, \"JJ\" Jane" <jane@example.org>, "Sales\\EMEA" <sales@example.net>, team@example.net, bob@example.com"#
        );
        let mut expected = people.to_vec();
        expected[4].name = None;
        assert_eq!(parse_attendees(&text), Ok(expected));
    }

    #[test]
    fn an_attendees_field_takes_each_address_once_or_names_what_is_not_one() {
        let emails = |field: &str| {
            parse_attendees(field).map(|people| {
                people
                    .into_iter()
                    .map(|person| person.email)
                    .collect::<Vec<_>>()
            })
        };
        // Commas, semicolons and new lines separate, as in a recipient field.
        assert_eq!(
            emails("ana@example.com; ANA@example.com\nteam@example.net, "),
            Ok(vec![
                "ana@example.com".to_owned(),
                "team@example.net".to_owned()
            ])
        );
        assert_eq!(emails(" , "), Ok(Vec::new()));
        assert_eq!(emails("ana@example.com, Ana, jane@"), Err("Ana".to_owned()));
        assert_eq!(emails("jane@"), Err("jane@".to_owned()));
        assert_eq!(
            emails("ana maria@example.com"),
            Err("ana maria@example.com".to_owned())
        );
    }

    #[test]
    fn recurrence_controls_build_valid_rules_without_discarding_custom_ones() {
        let mut form = RepeatForm {
            index: 3,
            interval: "1".into(),
            end: 1,
            count: "10".into(),
            until: "2026-12-31".into(),
            custom: String::new(),
            ..RepeatForm::from_rule(None, "2026-12-10")
        };
        assert_eq!(
            form.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;COUNT=10"
        );
        form.index = 4;
        form.end = 2;
        assert_eq!(
            form.rule(true).unwrap(),
            "FREQ=WEEKLY;BYDAY=TH;INTERVAL=2;UNTIL=20261231"
        );
        form.index = 2;
        form.interval = "0".into();
        assert_eq!(form.rule(false), Err("interval"));
        form.index = 7;
        form.custom = "FREQ=MONTHLY;BYDAY=-1FR;COUNT=4".into();
        assert_eq!(form.rule(false).unwrap(), form.custom);
        let standard = RepeatForm::from_rule(Some("FREQ=WEEKLY;INTERVAL=2;COUNT=4"), "2026-12-10");
        assert_eq!(standard.index, 4);
        assert_eq!(
            standard.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=TH;INTERVAL=2;COUNT=4"
        );
    }

    #[test]
    fn weekdays_and_monthly_patterns_open_as_structured_controls() {
        let weekly =
            RepeatForm::from_rule(Some("FREQ=WEEKLY;BYDAY=MO,WE,FR;INTERVAL=3"), "2026-12-10");
        assert_eq!(weekly.index, 2);
        assert_eq!(
            weekly.weekdays,
            [true, false, true, false, true, false, false]
        );
        assert_eq!(
            weekly.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=MO,WE,FR;INTERVAL=3"
        );
        let mut fortnight = RepeatForm::from_rule(Some("FREQ=WEEKLY;INTERVAL=2"), "2026-12-10");
        fortnight.interval = "2".into();
        assert_eq!(
            fortnight.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=TH;INTERVAL=2"
        );
        for rule in [
            "FREQ=MONTHLY;BYMONTHDAY=15",
            "FREQ=MONTHLY;BYDAY=2TU",
            "FREQ=MONTHLY;BYDAY=-1FR",
            "FREQ=MONTHLY;BYDAY=-2MO",
        ] {
            let monthly = RepeatForm::from_rule(Some(rule), "2026-12-10");
            assert_eq!(monthly.index, 5, "{rule}");
            assert_eq!(monthly.rule(false).unwrap(), rule);
        }
        let raw = "FREQ=YEARLY;BYMONTH=3;BYMONTHDAY=10";
        assert_eq!(RepeatForm::from_rule(Some(raw), "2026-12-10").index, 7);
        assert_eq!(RepeatForm::from_rule(Some(raw), "2026-12-10").custom, raw);
    }

    #[test]
    fn every_weekday_and_every_two_weeks_keep_their_own_interval() {
        let open = |rule| RepeatForm::from_rule(Some(rule), "2026-12-10");
        let every = open("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR");
        assert_eq!((every.index, every.interval.as_str()), (3, "1"));
        let mut second = open("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;INTERVAL=2");
        assert_eq!((second.index, second.interval.as_str()), (4, "1"));
        assert_eq!(
            second.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;INTERVAL=2"
        );
        let third = open("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;INTERVAL=3");
        assert_eq!((third.index, third.interval.as_str()), (2, "3"));
        assert_eq!(
            third.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;INTERVAL=3"
        );
        // The interval field shows for neither preset, so it can't change them.
        second.interval = "5".into();
        assert_eq!(
            second.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;INTERVAL=2"
        );
        second.index = 3;
        assert_eq!(
            second.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR"
        );
        assert_eq!(
            open("FREQ=WEEKLY;INTERVAL=2").interval,
            "1",
            "another pattern doesn't start from the preset's 2"
        );
    }

    #[test]
    fn reminder_units_check_the_range_after_conversion_and_categories_keep_typed_order() {
        assert_eq!(reminder_minutes("47", 0), Some(47));
        assert_eq!(reminder_minutes("3", 1), Some(180));
        assert_eq!(reminder_minutes("2", 2), Some(2880));
        assert_eq!(reminder_minutes("4", 3), Some(40320));
        assert_eq!(reminder_minutes("5", 3), None);
        assert_eq!(reminder_minutes("-1", 1), None);
        assert_eq!(reminder_minutes("9223372036854775807", 3), None);
        assert_eq!(reminder_minutes("1.5", 1), None);
        assert_eq!(
            with_suggested_category("Personal; Work", "Planning"),
            "Personal; Work; Planning"
        );
        assert_eq!(
            with_suggested_category("Personal; Plan", "Planning"),
            "Personal; Plan; Planning"
        );
        assert_eq!(
            with_suggested_category("Personal; Work", "Work"),
            "Personal; Work"
        );
        assert_eq!(
            with_suggested_category("Ærinder; Work", "ærinder"),
            "Ærinder; Work"
        );
    }

    #[test]
    fn description_html_is_only_a_formatting_source_for_the_same_rendered_text() {
        let mut document = RichComposeDocument::default();
        // The occurrence has its own DESCRIPTION, while inherited HTML is
        // still the series' text. It cannot replace that occurrence's words.
        load_description(
            &mut document,
            Some("<p><b>Series agenda</b></p>"),
            "Occurrence agenda",
        );
        assert_eq!(document.text(), "Occurrence agenda");
        assert!(!document.active_marks().bold);
        load_description(
            &mut document,
            Some("<p><b>Old description</b></p>"),
            "Plain-only external edit",
        );
        assert_eq!(document.text(), "Plain-only external edit");
        load_description(
            &mut document,
            Some("<p><b>Agenda</b></p><p>Next steps</p>"),
            "Agenda\r\nNext steps",
        );
        document.update_selection(0, 6);
        assert!(
            document.active_marks().bold,
            "matching foreign rich formatting reopens"
        );
        document.mark_saved();
        let rich_html = document.body_html().unwrap();
        let rich_text = document.plain_text();
        load_description(&mut document, Some(&rich_html), &rich_text);
        document.update_selection(0, 6);
        assert!(
            document.active_marks().bold,
            "our own rich formatting reopens"
        );
        assert!(
            document.history("undo").is_none(),
            "opening has no undo history"
        );
        load_description(&mut document, None, "A different event");
        assert!(document.history("undo").is_none());
        assert_eq!(document.text(), "A different event");
    }

    #[test]
    fn descriptions_reopen_real_saved_lists_and_named_links_without_plain_fallback() {
        let html = "<h2>Agenda</h2><ul><li><b>First</b></li><li>Second</li></ul>\
                    <ol><li>One</li><li>Two</li></ol>\
                    <p><a href=\"https://example.com/agenda\">Open agenda</a></p>";
        let text =
            "Agenda\n• First\n• Second\n1. One\n2. Two\nOpen agenda <https://example.com/agenda>";
        assert!(same_description_text(
            &flectar_mail_core::calendar::editor::html_plain_text(html),
            text,
        ));
        let mut document = RichComposeDocument::default();
        assert!(load_description(&mut document, Some(html), text));
        let saved = document.body_html().unwrap();
        for tag in [
            "Agenda",
            "<ul",
            "<ol",
            "href=\"https://example.com/agenda\"",
        ] {
            assert!(saved.contains(tag), "{saved}");
        }
        let persisted = flectar_mail_core::calendar::editor::html_plain_text(&saved);
        assert!(load_description(&mut document, Some(&saved), &persisted));
        let reopened = document.body_html().unwrap();
        assert!(reopened.contains("<ul") && reopened.contains("<ol"));
        assert!(reopened.contains("https://example.com/agenda"));
        assert!(!load_description(
            &mut document,
            Some(&saved),
            "Newer plain-only description"
        ));
        assert_eq!(document.text(), "Newer plain-only description");
    }

    #[test]
    fn a_description_google_wrote_as_html_opens_formatted() {
        // Google Calendar's own HTML, kept in DESCRIPTION (#1015), as the
        // editor and the event read it.
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
            BEGIN:VEVENT\r\nUID:release@example.com\r\n\
            DTSTART:20261214T090000Z\r\nSUMMARY:Release\r\n\
            DESCRIPTION:<ul><li>Post the scope in <a href=\"https://example.com/release\">Release</a> \
            with <b>expected items</b></li><li>Deploy &amp\\; verify<br><ul><li>Smoke test</li>\
            </ul></li></ul><br>Schedule &amp\\; Sync:\\n<u>Slides</u> and <i>notes</i>\r\n\
            END:VEVENT\r\nEND:VCALENDAR\r\n";
        let details = flectar_mail_core::calendar::editor::read(raw, "release@example.com", None);
        let text = flectar_mail_core::calendar::parse_ics(raw)
            .remove(0)
            .description
            .unwrap();
        assert!(
            text.contains("Schedule & Sync:\nSlides and notes"),
            "{text}"
        );
        let mut document = RichComposeDocument::default();
        assert!(load_description(
            &mut document,
            details.html.as_deref(),
            &text
        ));
        let saved = document.body_html().unwrap();
        for tag in ["<ul", "<strong>", "href=\"https://example.com/release\""] {
            assert!(saved.contains(tag), "{saved}");
        }
        assert!(same_description_text(
            &flectar_mail_core::calendar::editor::html_plain_text(&saved),
            &text,
        ));
    }

    #[test]
    fn formatted_link_runs_and_dial_in_numbers_reopen_together() {
        let mut document = RichComposeDocument::default();
        let html = "<p><a href=\"https://x.example/a\">Open </a>\
            <a href=\"https://x.example/a\"><b>agenda</b> </a>next \
            <a href=\"tel:+451234\">Call 1234</a></p>";
        let plain = "Open agenda <https://x.example/a> next Call 1234";
        assert_eq!(
            flectar_mail_core::calendar::editor::html_plain_text(html).trim(),
            plain
        );
        assert!(load_description(&mut document, Some(html), plain));
        let saved = document.body_html().unwrap();
        assert!(
            load_description(&mut document, Some(&saved), plain),
            "{saved}"
        );
        document.update_selection(5, 11);
        assert!(document.active_marks().bold);
        assert!(
            document
                .body_html()
                .unwrap()
                .contains("https://x.example/a")
        );
    }

    thread_local! {
        static CLOCK: std::cell::Cell<std::time::Duration> = const {
            std::cell::Cell::new(std::time::Duration::ZERO)
        };
    }

    struct Headless(Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
        fn duration_since_start(&self) -> std::time::Duration {
            CLOCK.with(std::cell::Cell::get)
        }
    }

    fn labelled(app: &AppWindow, label: &str) -> i_slint_core::item_tree::ItemRc {
        use i_slint_core::{
            accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
        };
        use std::ops::ControlFlow;
        let inner = WindowInner::from_pub(app.window());
        ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                if item.is_visible()
                    && item
                        .accessible_string_property(AccessibleStringProperty::Label)
                        .as_deref()
                        == Some(label)
                {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("no visible action called {label}"))
    }

    fn click_action(app: &AppWindow, label: &str) {
        let item = labelled(app, label);
        let rect = item.geometry();
        let origin = item.map_to_native_window(rect.origin);
        let position = slint::LogicalPosition::new(
            origin.x + rect.size.width / 2.,
            origin.y + rect.size.height / 2.,
        );
        for pressed in [true, false] {
            app.window().dispatch_event(if pressed {
                slint::platform::WindowEvent::PointerPressed {
                    position,
                    button: slint::platform::PointerEventButton::Left,
                }
            } else {
                slint::platform::WindowEvent::PointerReleased {
                    position,
                    button: slint::platform::PointerEventButton::Left,
                }
            });
        }
        CLOCK.with(|clock| clock.set(clock.get() + std::time::Duration::from_secs(1)));
        slint::platform::update_timers_and_animations();
    }

    fn description_input(app: &AppWindow) -> i_slint_core::item_tree::ItemRc {
        use i_slint_core::{
            accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
        };
        use std::ops::ControlFlow;
        let inner = WindowInner::from_pub(app.window());
        // Find it even while clipped away: is_visible() is deliberately not
        // used until the real wheel events have brought its viewport on screen.
        ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                if item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some("Event description")
                {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .expect("the production description input exists")
    }

    fn description_scroll_surfaces(
        app: &AppWindow,
    ) -> (
        i_slint_core::item_tree::ItemRc,
        i_slint_core::item_tree::ItemRc,
    ) {
        use i_slint_core::{item_tree::ParentItemTraversalMode, items::Flickable};
        let input = description_input(app);
        let mut ancestor = input.parent_item(ParentItemTraversalMode::StopAtPopups);
        let mut surfaces = Vec::new();
        while let Some(item) = ancestor {
            if item.downcast::<Flickable>().is_some() {
                surfaces.push(item.clone());
                if surfaces.len() == 2 {
                    return (surfaces.remove(0), surfaces.remove(0));
                }
            }
            ancestor = item.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        panic!("description has its own viewport inside the event form's viewport");
    }

    fn screen_bounds(item: &i_slint_core::item_tree::ItemRc) -> [f32; 4] {
        let rect = item.geometry();
        let origin = item.map_to_native_window(rect.origin);
        [origin.x, origin.y, rect.size.width, rect.size.height]
    }

    fn description_is_in_view(app: &AppWindow) -> bool {
        let (description, outer) = description_scroll_surfaces(app);
        let [x, y, width, height] = screen_bounds(&description);
        let [outer_x, outer_y, outer_width, outer_height] = screen_bounds(&outer);
        description.is_visible()
            && width > 40.
            && height > 80.
            && x >= outer_x - 1.
            && x + width <= outer_x + outer_width + 1.
            && y >= outer_y - 1.
            && y + height <= outer_y + outer_height + 1.
    }

    // Whether the form's viewport shows all of the check box called `label`,
    // as clicking its middle needs. It is found even while clipped away.
    fn check_box_in_view(app: &AppWindow, label: &str) -> bool {
        use i_slint_core::{
            accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
        };
        use std::ops::ControlFlow;
        let inner = WindowInner::from_pub(app.window());
        let check_box = ItemRc::new_root(inner.component()).visit_descendants(|item| {
            if item
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(label)
                && item
                    .accessible_string_property(AccessibleStringProperty::Checked)
                    .is_some()
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        });
        let Some(check_box) = check_box else {
            return false;
        };
        let (_, outer) = description_scroll_surfaces(app);
        let [_, y, _, height] = screen_bounds(&check_box);
        let [_, outer_y, _, outer_height] = screen_bounds(&outer);
        check_box.is_visible() && y >= outer_y - 1. && y + height <= outer_y + outer_height + 1.
    }

    fn scroll_diagnostics(app: &AppWindow) -> String {
        use i_slint_core::{accessibility::AccessibleStringProperty, window::WindowInner};
        let (description, outer) = description_scroll_surfaces(app);
        let scroll = outer.downcast::<i_slint_core::items::Flickable>().unwrap();
        let inner = WindowInner::from_pub(app.window());
        let focus = inner.focus_item.borrow().upgrade().map(|item| {
            item.accessible_string_property(AccessibleStringProperty::Label)
                .unwrap_or_default()
                .to_string()
        });
        format!(
            "description viewport={:?}, visible={}, outer viewport={:?}, outer offset={}, content height={}, focus={focus:?}",
            screen_bounds(&description),
            description.is_visible(),
            screen_bounds(&outer),
            scroll.content_y.get_internal().get(),
            scroll.content_height.get_internal().get(),
        )
    }

    fn clear_screenshot_focus(app: &AppWindow) {
        use i_slint_core::{input::FocusReason, window::WindowInner};
        let inner = WindowInner::from_pub(app.window());
        let focused = inner.focus_item.borrow().upgrade();
        if let Some(focused) = focused {
            // Negative Save tests deliberately focus the mistaken field.
            // That keyboard/caret reveal must not fight subsequent wheel-only
            // screenshot navigation when the same dialog is reopened.
            inner.set_focus_item(&focused, false, FocusReason::Programmatic);
        }
    }

    fn assert_description_pixels(
        context: &str,
        app: &AppWindow,
        pixels: &[slint::Rgb8Pixel],
        width: u32,
        height: u32,
    ) {
        assert!(
            description_is_in_view(app),
            "{context} {width}x{height}: actual description viewport is not fully visible: {}",
            scroll_diagnostics(app)
        );
        let (description, _) = description_scroll_surfaces(app);
        let [x, y, w, h] = screen_bounds(&description);
        let scale = app.window().scale_factor();
        let left = ((x + 2.) * scale).ceil() as usize;
        let top = ((y + 2.) * scale).ceil() as usize;
        let right = ((x + w - 12.) * scale).floor() as usize;
        let bottom = ((y + h - 4.) * scale).floor() as usize;
        let text_bottom = ((y + h.min(96.) - 4.) * scale).floor() as usize;
        let stride = width as usize;
        assert!(left < right && top < text_bottom && right < stride);
        assert!(bottom * stride + right < pixels.len());
        // The inner viewport excludes the field border and toolbar. Its blank
        // bottom corner is the background; the first lines must contain actual
        // native text pixels, not merely an instantiated image or a 1px caret.
        let background = pixels[bottom * stride + right];
        let ink = (top..text_bottom)
            .flat_map(|row| (left..right).map(move |column| row * stride + column))
            .filter(|index| {
                let pixel = pixels[*index];
                pixel.r.abs_diff(background.r) > 30
                    || pixel.g.abs_diff(background.g) > 30
                    || pixel.b.abs_diff(background.b) > 30
            })
            .count();
        assert!(
            ink > 80,
            "{context} {width}x{height}: expected native description text pixels, found {ink}: {}",
            scroll_diagnostics(app)
        );
    }

    // The calendar with its event form closed, without a display.
    fn closed_form() -> (
        Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
        AppWindow,
        Rc<RefCell<CalendarForm>>,
    ) {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.global::<crate::LocalMailUi>().set_account_id(0);
        crate::date_fields_ui::install(&app, crate::date_format::current);
        app.global::<crate::CalendarEditorTimes>()
            .set_start_date("2026-12-10".into());
        app.global::<crate::MotionSettings>().set_enabled(false);
        let form = install(&app);
        app.set_active_view("calendar".into());
        (window, app, form)
    }

    fn open_form(app: &AppWindow, form: &RefCell<CalendarForm>, description: &str) {
        form.borrow_mut().open(
            app,
            EventEditorDetails::default(),
            description,
            Vec::new(),
            false,
            false,
        );
        app.set_calendar_editor_open(true);
    }

    // The event form with this description, on screen without a display.
    fn shown_form(
        description: &str,
    ) -> (
        Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
        AppWindow,
        Rc<RefCell<CalendarForm>>,
    ) {
        let (window, app, form) = closed_form();
        open_form(&app, &form, description);
        app.show().unwrap();
        window.set_size(slint::PhysicalSize::new(1320, 1000));
        for _ in 0..3 {
            draw_form(&window);
        }
        (window, app, form)
    }

    fn draw_form(
        window: &slint::platform::software_renderer::MinimalSoftwareWindow,
    ) -> Vec<slint::Rgb8Pixel> {
        CLOCK.with(|clock| clock.set(clock.get() + std::time::Duration::from_secs(1)));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let size = window.size();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    }

    // Turn the mouse wheel over the middle of `item`, or over the form's
    // empty edge, beside its fields and left of its scroll bar.
    fn turn_wheel(app: &AppWindow, item: &i_slint_core::item_tree::ItemRc, edge: bool, by: f32) {
        let [x, y, width, height] = screen_bounds(item);
        let across = if edge { width - 18.0 } else { width / 2.0 };
        app.window()
            .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(x + across, y + height / 2.0),
                delta_x: 0.0,
                delta_y: by,
            });
    }

    // Scroll the form, which is taller than the window, to its description.
    fn scroll_to_description(
        window: &slint::platform::software_renderer::MinimalSoftwareWindow,
        app: &AppWindow,
    ) -> Vec<slint::Rgb8Pixel> {
        for _ in 0..12 {
            let pixels = draw_form(window);
            if description_is_in_view(app) {
                return pixels;
            }
            let (_, form) = description_scroll_surfaces(app);
            turn_wheel(app, &form, true, -200.0);
        }
        panic!("the wheel didn't reach it: {}", scroll_diagnostics(app));
    }

    #[test]
    fn lists_start_as_you_type_in_a_description() {
        let (_window, app, form) = shown_form("Agenda");
        let description = app.global::<CalendarDescription>();
        let edit = |text: &str, caret: i32| description.invoke_edited(text.into(), caret, caret);
        edit("-Agenda", 1);
        edit("- Agenda", 2);
        assert_eq!(description.get_text(), "• Agenda");
        // Backspace there deletes in the text field first.
        edit("•Agenda", 3);
        assert_eq!(description.get_text(), "- Agenda");
        assert_eq!(form.borrow().document.text(), "- Agenda");

        edit("*Agenda", 1);
        edit("*Agenda*", 8);
        assert_eq!(description.get_text(), "*Agenda*", "Markdown is off");
        app.set_compose_markdown(true);
        edit("Agenda", 0);
        edit("*Agenda", 1);
        edit("*Agenda*", 8);
        assert_eq!(description.get_text(), "Agenda");
        assert!(form.borrow().document.body_html().unwrap().contains("<em>"));

        edit("Agenda", 0);
        edit("-Agenda", 1);
        description.set_pasting(true);
        edit("- Agenda", 2);
        assert_eq!(description.get_text(), "- Agenda");
    }

    // Ending the app asks about an event as closing its editor does, and goes
    // on once the event may go. The editor's own question ends nothing else.
    #[test]
    fn the_app_ends_once_an_unsaved_event_may_go() {
        use crate::window_controller::{ask_to_quit, follow_answers};
        use i_slint_core::accessibility::AccessibilityAction;
        let (window, app, form) = shown_form("");
        follow_answers(&app.global::<crate::UnsavedChanges>(), app.as_weak());
        let editor = app.global::<CalendarEditorForm>();
        assert!(!unsaved(&app), "it opens as the event is");

        // The form reads a date once its field is left, so it doesn't know of
        // this one yet.
        click_action(&app, "Start date");
        labelled(&app, "Start date")
            .accessible_action(&AccessibilityAction::SetValue("Someday".into()));
        draw_form(&window);
        assert!(editor.invoke_unchanged());
        ask_to_quit(&app);
        draw_form(&window);
        click_action(&app, "Keep editing");
        draw_form(&window);
        assert!(app.get_calendar_editor_open() && app.window().is_visible());

        editor.set_back_presses(editor.get_back_presses() + 1);
        draw_form(&window);
        click_action(&app, "Discard changes");
        draw_form(&window);
        assert!(!app.get_calendar_editor_open());
        assert!(app.window().is_visible());

        // The event goes under the question, as one does that is deleted on
        // another device. The next one's question is its own again.
        open_form(&app, &form, "");
        app.set_calendar_event_title("Lunch".into());
        draw_form(&window);
        ask_to_quit(&app);
        draw_form(&window);
        app.set_calendar_editor_open(false);
        draw_form(&window);
        open_form(&app, &form, "");
        draw_form(&window);
        assert!(!editor.get_confirm_discard());
        app.set_calendar_event_title("Dinner".into());
        editor.set_back_presses(editor.get_back_presses() + 1);
        draw_form(&window);
        click_action(&app, "Discard changes");
        draw_form(&window);
        assert!(!app.get_calendar_editor_open() && app.window().is_visible());

        open_form(&app, &form, "");
        app.set_calendar_event_title("Lunch".into());
        draw_form(&window);
        ask_to_quit(&app);
        draw_form(&window);
        assert!(app.window().is_visible());
        click_action(&app, "Discard changes");
        draw_form(&window);
        assert!(!app.window().is_visible());
    }

    // The form opens in a window that keeps its size meanwhile, and again
    // after the window changed its size and the last event was scrolled down.
    #[test]
    fn a_description_shows_as_soon_as_the_form_opens() {
        use i_slint_core::{items::Flickable, lengths::LogicalLength};
        let (window, app, form) = closed_form();
        app.show().unwrap();
        let long = "Bring the signed agenda\n".repeat(120);
        for (width, height, text) in [
            (1320, 1000, long.as_str()),
            (700, 900, "Bring the signed agenda\nand the plan"),
            (1320, 1000, long.as_str()),
        ] {
            window.set_size(slint::PhysicalSize::new(width, height));
            for _ in 0..3 {
                draw_form(&window);
            }
            open_form(&app, &form, text);
            for _ in 0..3 {
                draw_form(&window);
            }
            let (viewport, _) = description_scroll_surfaces(&app);
            // Scroll the form alone, which leaves the box as it opened.
            let pixels = scroll_to_description(&window, &app);
            assert_description_pixels("opened", &app, &pixels, width, height);
            let global = app.global::<CalendarDescription>();
            assert_eq!(global.get_scroll_y(), 0.0);
            assert_eq!(global.get_viewport_height(), viewport.geometry().height());
            assert_eq!(global.get_editor_width(), viewport.geometry().width());

            let scroll = viewport.downcast::<Flickable>().unwrap();
            scroll.content_y.set(LogicalLength::new(-400.0));
            draw_form(&window);
            app.set_calendar_editor_open(false);
            for _ in 0..3 {
                draw_form(&window);
            }
        }
        app.hide().unwrap();
    }

    #[test]
    fn a_long_description_shows_the_lines_scrolled_to() {
        use i_slint_core::items::Flickable;
        let text = (0..120)
            .map(|line| format!("Line {line}\n"))
            .collect::<String>();
        let (window, app, _form) = shown_form(&text);
        scroll_to_description(&window, &app);
        let (viewport, _) = description_scroll_surfaces(&app);
        let height = viewport.geometry().height();
        let scroll = viewport.downcast::<Flickable>().unwrap();
        let mut before = -1.0;
        for _ in 0..8 {
            let top = -scroll.content_y.get_internal().get();
            assert!(top > before, "the wheel scrolls it: {top} after {before}");
            before = top;
            let tiles = app.global::<CalendarDescription>().get_tiles();
            for y in [top, top + height - 1.0] {
                let mut tiles = tiles.iter();
                assert!(
                    tiles.any(|tile| tile.y <= y && y < tile.y + tile.height),
                    "scrolled to {top}, nothing is drawn at {y}"
                );
            }
            turn_wheel(&app, &viewport, false, -150.0);
            draw_form(&window);
        }
        app.hide().unwrap();
    }

    #[test]
    fn a_description_keeps_what_is_typed() {
        use slint::platform::{Key, PointerEventButton, WindowEvent};
        let (window, app, form) = shown_form("");
        scroll_to_description(&window, &app);
        let (viewport, _) = description_scroll_surfaces(&app);
        let [x, y, width, height] = screen_bounds(&viewport);
        let position = slint::LogicalPosition::new(x + width / 2.0, y + height / 2.0);
        let button = PointerEventButton::Left;
        app.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        app.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        draw_form(&window);
        let press = |text: slint::SharedString| {
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        };
        let description = app.global::<CalendarDescription>();
        for letter in "Agendas".chars() {
            press(letter.into());
        }
        assert_eq!(description.get_text(), "Agendas");
        press(Key::Backspace.into());
        press(Key::Return.into());
        press('1'.into());
        assert_eq!(description.get_text(), "Agenda\n1");
        assert_eq!((description.get_anchor(), description.get_cursor()), (8, 8));
        assert_eq!(form.borrow().document.text(), "Agenda\n1");
        app.hide().unwrap();
    }

    #[test]
    fn a_changed_reminder_keeps_its_row_in_the_same_model() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        crate::date_fields_ui::install(&app, crate::date_format::current);
        app.global::<crate::CalendarEditorTimes>()
            .set_start_date("2026-12-10".into());
        let form = install(&app);
        form.borrow_mut().open(
            &app,
            EventEditorDetails::default(),
            "",
            vec![15, 60],
            false,
            false,
        );
        let ui = app.global::<CalendarEditorForm>();
        let rows = ui.get_reminders();
        let shown = || rows.iter().collect::<Vec<_>>();
        let choice = |minutes: i64| LEADS.iter().position(|m| *m == minutes).unwrap() as i32;
        ui.invoke_change_reminder(0, choice(1440));
        assert_eq!(shown(), [choice(1440), choice(60)]);
        assert_eq!(
            form.borrow().patch(&app).unwrap().reminders,
            Some(vec![60, 1440])
        );
        ui.invoke_change_reminder(1, choice(15));
        ui.invoke_change_reminder(0, choice(60));
        assert_eq!(shown(), [choice(60), choice(15)]);
        assert!(
            form.borrow().patch(&app).unwrap().reminders.is_none(),
            "the reminders it opened with, in another order, are no change"
        );
        ui.invoke_change_reminder(1, choice(60));
        assert_eq!(shown(), [choice(60)], "the same reminder twice is one");
    }

    /// A new event that opens with something saves it without a change there,
    /// and closes without a question. Its reminders are its own, also where
    /// the usual ones change.
    #[test]
    fn a_new_event_saves_what_it_opened_with() {
        let (_window, app, form) = closed_form();
        app.global::<CalendarEditorForm>().set_most_reminders(5);
        app.global::<EventReminders>()
            .set_defaults(ModelRc::new(VecModel::from(vec![3])));
        let html = "<p><b>Agenda</b></p>";
        let copied = |reminders| crate::calendar::EventPrefill {
            notes: "Agenda".into(),
            attendees: "guest@calendar.example".into(),
            details: EventEditorDetails {
                categories: vec!["Work".into(), "Team".into()],
                html: Some(html.into()),
                class: Some("PRIVATE".into()),
                free: true,
                ..Default::default()
            },
            reminders,
            ..Default::default()
        };
        form.borrow_mut().create(&app, copied(Some(vec![60, 5])));
        let ui = app.global::<CalendarEditorForm>();
        assert!(form.borrow().unchanged(&app));
        assert!(ui.get_inviting());
        ui.invoke_refresh_reminder_defaults();
        let patch = form.borrow().patch(&app).unwrap();
        assert_eq!(patch.reminders, Some(vec![5, 60]));
        assert_eq!(patch.categories, Some(vec!["Work".into(), "Team".into()]));
        assert!(patch.html.unwrap().contains("Agenda"));
        assert_eq!(patch.rrule, None);
        assert_eq!(patch.class.as_deref(), Some("PRIVATE"));
        assert_eq!(patch.free, Some(true));
        assert_eq!(
            form.borrow().changed_description().as_deref(),
            Some("Agenda")
        );

        // A plain description stays plain.
        let mut plain = copied(None);
        plain.details.html = None;
        form.borrow_mut().create(&app, plain);
        assert_eq!(form.borrow().patch(&app).unwrap().html, None);

        // None is a choice too, and the usual ones are left to the settings.
        form.borrow_mut().create(&app, copied(Some(vec![])));
        assert_eq!(form.borrow().patch(&app).unwrap().reminders, Some(vec![]));
        form.borrow_mut().create(&app, copied(Some(vec![15])));
        assert_eq!(form.borrow().patch(&app).unwrap().reminders, None);
        form.borrow_mut().create(&app, copied(None));
        assert_eq!(form.borrow().reminders, vec![15]);

        // A calendar that keeps one reminder gets the first.
        ui.set_most_reminders(1);
        form.borrow_mut().create(&app, copied(Some(vec![60, 5])));
        assert_eq!(form.borrow().patch(&app).unwrap().reminders, Some(vec![5]));

        // The next event has none of it.
        form.borrow_mut().create(&app, Default::default());
        let patch = form.borrow().patch(&app).unwrap();
        assert!(patch.is_empty());
        assert!(!ui.get_inviting());
    }

    #[test]
    fn weekday_boxes_start_on_the_first_day_of_the_week() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        crate::date_fields_ui::install(&app, crate::date_format::current);
        app.global::<crate::DateTimeFields>().set_first_weekday(6);
        app.global::<crate::CalendarEditorTimes>()
            .set_start_date("2026-12-10".into());
        let form = install(&app);
        form.borrow_mut().open(
            &app,
            EventEditorDetails {
                rrule: Some("FREQ=WEEKLY;BYDAY=MO,WE".into()),
                ..Default::default()
            },
            "",
            Vec::new(),
            false,
            false,
        );
        let ui = app.global::<CalendarEditorForm>();
        let weekdays = || ui.get_weekdays().iter().collect::<Vec<_>>();
        assert_eq!(
            weekdays(),
            [false, true, false, true, false, false, false],
            "the boxes start on Sunday, as the calendar's weeks do"
        );
        ui.get_weekdays().set_row_data(0, true);
        assert_eq!(
            form.borrow().patch(&app).unwrap().rrule.as_deref(),
            Some("FREQ=WEEKLY;BYDAY=MO,WE,SU")
        );
        ui.set_repeat_days_changed(false);
        ui.invoke_start_date_changed("2026-12-13".into());
        assert_eq!(weekdays(), [true, false, false, false, false, false, false]);
    }

    #[test]
    fn production_form_buffers_formats_and_discards_without_touching_the_composer() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.global::<crate::LocalMailUi>().set_account_id(0);
        crate::date_fields_ui::install(&app, crate::date_format::current);
        crate::date_fields_ui::set_today(&app, NaiveDate::from_ymd_opt(2026, 12, 10).unwrap());
        app.global::<crate::CalendarEditorTimes>()
            .set_start_date("2026-12-10".into());
        app.global::<crate::ComposerUi>()
            .set_body("Mail draft is separate".into());
        let form = install(&app);
        form.borrow_mut().open(
            &app,
            EventEditorDetails {
                categories: vec!["Private".into()],
                html: Some("<p><b>Agenda</b></p>".into()),
                rrule: Some("FREQ=WEEKLY;COUNT=3".into()),
                ..Default::default()
            },
            "Agenda",
            vec![15],
            false,
            false,
        );
        assert!(
            form.borrow().patch(&app).unwrap().is_empty(),
            "opening doesn't rewrite HTML or RRULE"
        );
        let unchanged = || app.global::<CalendarEditorForm>().invoke_unchanged();
        assert!(unchanged(), "an event opens as it is");
        app.global::<crate::CalendarEditorTimes>().set_all_day(true);
        assert!(
            app.global::<CalendarEditorForm>()
                .invoke_recurrence_changed(),
            "changing the series' value type must save the whole series"
        );
        assert!(!unchanged());
        app.global::<crate::CalendarEditorTimes>()
            .set_all_day(false);
        assert!(unchanged());
        app.set_calendar_event_title(" ".into());
        assert!(unchanged(), "spaces around a title aren't saved");
        app.set_calendar_event_title("Review".into());
        assert!(!unchanged());
        app.set_calendar_event_title("".into());
        let description = app.global::<CalendarDescription>();
        description.invoke_selection("Agenda".into(), 0, 6);
        assert!(
            description.get_bold(),
            "the shared toolbar receives loaded active marks"
        );
        description.invoke_format("italic".into());
        assert!(description.get_italic());
        let patch = form.borrow().patch(&app).unwrap();
        assert!(
            patch.html.unwrap().contains("<em>")
                || form.borrow().document.body_html().unwrap().contains("<i>")
        );
        assert!(patch.categories.is_none() && patch.rrule.is_none() && patch.reminders.is_none());
        assert!(!unchanged());
        description.invoke_history("undo".into());
        assert!(form.borrow().patch(&app).unwrap().is_empty());
        assert!(unchanged());
        app.global::<CalendarEditorForm>()
            .set_custom_reminder("47".into());
        assert!(
            !unchanged(),
            "a reminder still being typed is one Save adds"
        );
        app.global::<CalendarEditorForm>().invoke_add_reminder();
        assert_eq!(
            form.borrow().patch(&app).unwrap().reminders,
            Some(vec![15, 47])
        );
        app.global::<CalendarEditorForm>()
            .set_custom_reminder("-1".into());
        app.global::<CalendarEditorForm>().invoke_add_reminder();
        assert!(
            !app.global::<CalendarEditorForm>()
                .get_reminder_error()
                .is_empty()
        );
        assert!(!app.global::<CalendarEditorForm>().invoke_validate());
        let fields = app.global::<CalendarEditorForm>();
        fields.set_custom_reminder("2".into());
        fields.set_reminder_unit(3);
        assert!(
            fields.invoke_validate(),
            "Save commits a pending custom reminder"
        );
        assert_eq!(
            form.borrow().patch(&app).unwrap().reminders,
            Some(vec![15, 47, 20160])
        );
        fields.set_most_reminders(1);
        assert!(
            !fields.invoke_validate(),
            "the selected provider's reminder maximum is enforced"
        );
        assert!(!fields.get_reminder_error().is_empty());
        fields.set_most_reminders(5);
        fields.set_categories("Private; Personal".into());
        fields.invoke_select_category("Planning".into());
        assert_eq!(
            form.borrow().patch(&app).unwrap().categories,
            Some(vec!["Private".into(), "Personal".into(), "Planning".into()])
        );
        fields.set_categories("Private".into());
        app.global::<CalendarEditorForm>().set_repeat_index(1);
        assert!(
            app.global::<CalendarEditorForm>()
                .invoke_recurrence_changed()
        );
        assert_eq!(
            form.borrow().patch(&app).unwrap().rrule.as_deref(),
            Some("FREQ=DAILY;COUNT=3")
        );
        // Cancel and opening another event cannot leak this buffered document,
        // its reminder choices or its undo history into the next event.
        app.global::<CalendarEditorForm>().invoke_closed();
        form.borrow_mut()
            .open(&app, Default::default(), "", vec![], false, true);
        assert_eq!(description.get_text(), "");
        description.invoke_history("undo".into());
        assert_eq!(description.get_text(), "");
        assert!(form.borrow().patch(&app).unwrap().reminders.is_none());
        app.global::<EventReminders>()
            .set_defaults(ModelRc::new(VecModel::from(vec![3])));
        form.borrow_mut().open(
            &app,
            Default::default(),
            "",
            CalendarForm::defaults(&app),
            false,
            true,
        );
        assert_eq!(form.borrow().reminders, vec![15]);
        assert!(
            form.borrow().patch(&app).unwrap().reminders.is_none(),
            "Settings defaults are not frozen into a new event"
        );
        app.global::<crate::CalendarEditorTimes>().set_all_day(true);
        fields.invoke_refresh_reminder_defaults();
        assert!(form.borrow().reminders.is_empty());
        assert!(form.borrow().patch(&app).unwrap().reminders.is_none());
        app.global::<crate::CalendarEditorTimes>()
            .set_all_day(false);
        fields.invoke_refresh_reminder_defaults();
        assert_eq!(form.borrow().reminders, vec![15]);
        fields.invoke_remove_reminder(0);
        assert_eq!(
            form.borrow().patch(&app).unwrap().reminders,
            Some(vec![]),
            "explicitly clearing defaults is a choice"
        );
        fields.invoke_refresh_reminder_defaults();
        assert!(
            form.borrow().reminders.is_empty(),
            "refresh cannot overwrite a buffered choice"
        );
        app.global::<EventReminders>()
            .set_defaults(ModelRc::new(VecModel::from(vec![5, 3])));
        fields.set_most_reminders(1);
        assert_eq!(
            CalendarForm::defaults(&app),
            vec![15],
            "Outlook previews the same first default as its create path"
        );
        fields.set_most_reminders(5);
        assert_eq!(
            app.global::<crate::ComposerUi>().get_body(),
            "Mail draft is separate"
        );
        app.set_active_view("calendar".into());
        app.set_calendar_event_title("Planning session".into());
        app.set_calendar_event_location("Room 2".into());
        app.global::<crate::CalendarEditorTimes>()
            .set_start_minutes(9 * 60);
        app.global::<crate::CalendarEditorTimes>()
            .set_end_date("2026-12-10".into());
        app.global::<crate::CalendarEditorTimes>()
            .set_end_minutes(10 * 60);
        app.set_calendar_editor_open(true);
        app.global::<crate::MotionSettings>().set_enabled(false);
        app.global::<crate::CalendarEditorCalendars>()
            .set_labels(ModelRc::new(VecModel::from(vec!["Team calendar".into()])));
        app.global::<CalendarEditorForm>()
            .set_category_suggestions(ModelRc::new(VecModel::from(vec![
                "Work".into(),
                "Planning".into(),
                "Personal".into(),
            ])));
        form.borrow_mut().open(
            &app,
            EventEditorDetails {
                categories: vec!["Work".into(), "Planning".into()],
                html: Some(
                    "<p><b>Agenda</b></p><p>Review the <i>weekly plan</i> and next steps.</p>"
                        .into(),
                ),
                rrule: Some("FREQ=WEEKLY;COUNT=8".into()),
                ..Default::default()
            },
            "Agenda\nReview the weekly plan and next steps.",
            vec![15, 60],
            false,
            true,
        );
        app.show().unwrap();
        let capture = |name: &str, width: u32, height: u32| {
            app.window()
                .set_size(slint::PhysicalSize::new(width, height));
            let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
            for _ in 0..3 {
                CLOCK.with(|clock| clock.set(clock.get() + std::time::Duration::from_secs(1)));
                slint::platform::update_timers_and_animations();
                app.window().request_redraw();
                window.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, width as usize);
                });
            }
            let directory =
                std::env::var_os("FLECTAR_CALENDAR_COMPLETE_SCREENSHOT_DIR").or_else(|| {
                    name.ends_with("-failed").then(|| {
                        std::env::temp_dir()
                            .join("flectar-calendar-scroll-failures")
                            .into_os_string()
                    })
                });
            if !name.is_empty()
                && let Some(dir) = directory
            {
                let dir = std::path::PathBuf::from(dir);
                std::fs::create_dir_all(&dir).unwrap();
                let bytes = pixels
                    .iter()
                    .flat_map(|p| [p.r, p.g, p.b])
                    .collect::<Vec<_>>();
                image::save_buffer(
                    dir.join(format!("{name}.png")),
                    &bytes,
                    width,
                    height,
                    image::ColorType::Rgb8,
                )
                .unwrap();
            }
            pixels
        };
        let scroll_outer = |delta_y, width, height| {
            clear_screenshot_focus(&app);
            let (_, outer) = description_scroll_surfaces(&app);
            let [x, y, w, h] = screen_bounds(&outer);
            // The outermost 14-16px may be a native/overlay scrollbar, which
            // consumes wheel input differently from the content Flickable.
            // The form leaves 20px beside its controls: use its inner gutter,
            // outside both the fields and the description's nested viewport.
            app.window()
                .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition::new(x + w - 18., y + h / 2.),
                    delta_x: 0.,
                    delta_y,
                });
            capture("", width, height);
        };
        let return_to_top = |context: &str, width, height| {
            clear_screenshot_focus(&app);
            let mut trace = Vec::new();
            for _ in 0..12 {
                let (_, outer) = description_scroll_surfaces(&app);
                let offset = outer
                    .downcast::<i_slint_core::items::Flickable>()
                    .unwrap()
                    .content_y
                    .get_internal()
                    .get();
                if offset.abs() < 0.5 {
                    return;
                }
                trace.push(scroll_diagnostics(&app));
                scroll_outer(3000., width, height);
            }
            capture(
                &format!("{context}-{width}x{height}-return-top-failed"),
                width,
                height,
            );
            let (_, outer) = description_scroll_surfaces(&app);
            assert!(
                outer
                    .downcast::<i_slint_core::items::Flickable>()
                    .unwrap()
                    .content_y
                    .get_internal()
                    .get()
                    .abs()
                    < 0.5,
                "{context} {width}x{height}: field capture did not return to top: {}; wheel trace={trace:#?}",
                scroll_diagnostics(&app)
            );
        };
        let reach_description = |context: &str, width, height| {
            clear_screenshot_focus(&app);
            let mut trace = Vec::new();
            // A wheel event is clamped to roughly a page, regardless of its
            // large delta. Settle each page before checking the real bounds.
            for _ in 0..12 {
                if description_is_in_view(&app) {
                    return;
                }
                trace.push(scroll_diagnostics(&app));
                scroll_outer(-3000., width, height);
            }
            capture(
                &format!("{context}-{width}x{height}-reach-description-failed"),
                width,
                height,
            );
            assert!(
                description_is_in_view(&app),
                "{context} {width}x{height}: wheel scrolling did not reach the complete description viewport: {}; wheel trace={trace:#?}",
                scroll_diagnostics(&app)
            );
        };
        capture("negative-paths-ready", 1320, 1000);
        let checked = |label: &str| {
            use i_slint_core::{
                accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
            };
            use std::ops::ControlFlow;
            ItemRc::new_root(WindowInner::from_pub(app.window()).component())
                .visit_descendants(|item| {
                    if item.is_visible()
                        && item
                            .accessible_string_property(AccessibleStringProperty::Label)
                            .as_deref()
                            == Some(label)
                    {
                        ControlFlow::Break(
                            item.accessible_string_property(AccessibleStringProperty::Checked)
                                .unwrap()
                                .to_string(),
                        )
                    } else {
                        ControlFlow::Continue(())
                    }
                })
                .unwrap()
        };
        // A new event's attendees field puts the weekdays below the fold.
        for _ in 0..12 {
            if check_box_in_view(&app, "Fri") {
                break;
            }
            scroll_outer(-120., 1320, 1000);
        }
        assert!(
            check_box_in_view(&app, "Fri"),
            "wheel scrolling reaches the weekdays: {}",
            scroll_diagnostics(&app)
        );
        assert_eq!(checked("Thu"), "true");
        click_action(&app, "Fri");
        assert_eq!(checked("Fri"), "true");
        assert!(
            app.global::<CalendarEditorForm>()
                .get_weekdays()
                .row_data(4)
                .unwrap()
        );
        app.global::<CalendarEditorForm>()
            .get_weekdays()
            .set_row_data(4, false);
        assert_eq!(
            checked("Fri"),
            "false",
            "a click must not sever the model binding"
        );
        app.global::<CalendarEditorForm>()
            .get_weekdays()
            .set_row_data(0, true);
        app.global::<CalendarEditorForm>()
            .get_weekdays()
            .set_row_data(3, false);
        assert_eq!(checked("Mon"), "true");
        assert_eq!(
            checked("Thu"),
            "false",
            "reopening another weekday selection updates the existing controls"
        );
        app.global::<CalendarEditorForm>()
            .get_weekdays()
            .set_row_data(0, false);
        app.global::<CalendarEditorForm>()
            .get_weekdays()
            .set_row_data(3, true);
        // A start edit follows untouched defaults, but keeps explicitly chosen days.
        app.global::<CalendarEditorForm>()
            .set_repeat_days_changed(false);
        app.global::<CalendarEditorForm>()
            .invoke_start_date_changed("2026-12-11".into());
        assert!(
            app.global::<CalendarEditorForm>()
                .get_weekdays()
                .row_data(4)
                .unwrap()
        );
        app.global::<CalendarEditorForm>()
            .set_repeat_days_changed(true);
        app.global::<CalendarEditorForm>()
            .invoke_start_date_changed("2026-12-12".into());
        assert!(
            app.global::<CalendarEditorForm>()
                .get_weekdays()
                .row_data(4)
                .unwrap()
        );
        app.global::<CalendarEditorForm>()
            .get_weekdays()
            .set_row_data(4, false);
        app.global::<CalendarEditorForm>()
            .get_weekdays()
            .set_row_data(3, true);
        let saves = Rc::new(std::cell::Cell::new(0));
        let saved = saves.clone();
        let temp = tempfile::tempdir().unwrap();
        let runtime = Rc::new(tokio::runtime::Runtime::new().unwrap());
        let core = Rc::new(runtime.block_on(crate::test_support::start_core(
            flectar_mail_core::config::Paths::for_tests(temp.path()),
        )));
        let saving = core.clone();
        let saving_runtime = runtime.clone();
        let saving_form = form.clone();
        let weak = app.as_weak();
        let persisted = Rc::new(std::cell::Cell::new(None));
        let persisted_id = persisted.clone();
        app.on_calendar_save_event(move |_| {
            let app = weak.upgrade().unwrap();
            let times = app.global::<crate::CalendarEditorTimes>();
            let instant = |date: slint::SharedString, minutes: i32| {
                NaiveDate::parse_from_str(&date, "%Y-%m-%d")
                    .unwrap()
                    .and_hms_opt((minutes / 60) as u32, (minutes % 60) as u32, 0)
                    .unwrap()
                    .and_utc()
                    .timestamp_millis()
            };
            let form = saving_form.borrow();
            let patch = form.patch(&app).unwrap();
            let result = saving_runtime
                .block_on(saving.create_event_with_details(
                    flectar_mail_core::models::CreateEventArgs {
                        account_id: 0,
                        calendar_id: None,
                        summary: app.get_calendar_event_title().to_string(),
                        description: Some(form.document.plain_text()),
                        location: None,
                        join_url: None,
                        starts_at: instant(times.get_start_date(), times.get_start_minutes()),
                        ends_at: instant(times.get_end_date(), times.get_end_minutes()),
                        all_day: times.get_all_day(),
                        attendees: vec![],
                        url: None,
                    },
                    patch,
                ))
                .unwrap();
            persisted_id.set(Some(result.id));
            saved.set(saved.get() + 1);
        });
        let fields = app.global::<CalendarEditorForm>();
        let buffered = description.get_text();
        for (amount, unit) in [
            ("not a number", 0),
            ("-1", 0),
            ("9223372036854775807", 3),
            ("5", 3),
        ] {
            fields.set_custom_reminder(amount.into());
            fields.set_reminder_unit(unit);
            click_action(&app, "Create");
            assert_eq!(
                saves.get(),
                0,
                "invalid reminders must not reach the Save callback"
            );
            assert_eq!(
                fields.get_custom_reminder(),
                amount,
                "invalid text stays for correction"
            );
            assert!(
                !fields.get_reminder_error().is_empty(),
                "the reminder has an inline error"
            );
            assert_eq!(
                description.get_text(),
                buffered,
                "other buffered fields stay untouched"
            );
        }
        fields.set_custom_reminder("47".into());
        fields.set_reminder_unit(0);
        fields.invoke_add_reminder();
        fields.set_most_reminders(1);
        click_action(&app, "Create");
        assert_eq!(saves.get(), 0);
        assert!(
            !fields.get_reminder_error().is_empty(),
            "the provider's reminder limit is inline"
        );
        capture("provider-reminder-limit-blocked", 1320, 1000);
        fields.set_most_reminders(5);
        fields.set_repeat_index(7);
        fields.set_custom_rule("FREQ=WEEKLY;BYDAY=NOTADAY".into());
        click_action(&app, "Create");
        assert_eq!(saves.get(), 0, "malformed raw recurrence cannot save");
        assert_eq!(fields.get_custom_rule(), "FREQ=WEEKLY;BYDAY=NOTADAY");
        assert!(!fields.get_recurrence_error().is_empty());
        assert_eq!(description.get_text(), buffered);
        capture("malformed-recurrence-blocked", 1320, 1000);
        fields.set_repeat_index(1);
        fields.set_interval("0".into());
        click_action(&app, "Create");
        assert_eq!(saves.get(), 0, "invalid structured recurrence cannot save");
        assert_eq!(fields.get_interval(), "0");
        assert!(!fields.get_recurrence_error().is_empty());

        // Unsupported or stale HTML is not allowed to replace a newer
        // DESCRIPTION. The fallback is visible and explained, not silent.
        form.borrow_mut().open(
            &app,
            EventEditorDetails {
                html: Some("<table><tr><td><b>Outdated series text</b></td></tr></table><script>bad()</script>".into()),
                ..Default::default()
            },
            "The occurrence's current plain description",
            vec![15],
            false,
            true,
        );
        assert_eq!(
            description.get_text(),
            "The occurrence's current plain description"
        );
        assert!(!fields.get_description_notice().is_empty());
        description.invoke_history("undo".into());
        assert_eq!(
            description.get_text(),
            "The occurrence's current plain description"
        );
        reach_description("unsupported-html", 1320, 1000);
        let fallback = capture("unsupported-html-plain-description-kept", 1320, 1000);
        assert_description_pixels("unsupported-html", &app, &fallback, 1320, 1000);
        click_action(&app, "Create");
        assert_eq!(saves.get(), 1, "preserved plain text can still be saved");
        let persisted_event = runtime
            .block_on(
                core.list_events(
                    chrono::Utc
                        .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
                        .unwrap()
                        .timestamp_millis(),
                    chrono::Utc
                        .with_ymd_and_hms(2027, 1, 1, 0, 0, 0)
                        .unwrap()
                        .timestamp_millis(),
                ),
            )
            .unwrap();
        assert_eq!(
            persisted_event.len(),
            1,
            "invalid UI saves persisted no events"
        );
        assert_eq!(persisted_event[0].id, persisted.get().unwrap());
        assert_eq!(
            persisted_event[0].description.as_deref(),
            Some("The occurrence's current plain description")
        );
        assert!(
            runtime
                .block_on(core.event_editor_details(persisted.get().unwrap(), None))
                .unwrap()
                .html
                .is_none()
        );
        assert_eq!(
            description.get_text(),
            "The occurrence's current plain description"
        );

        // Editor input limits do not invalidate larger provider values which
        // the user did not edit. Editing them still enforces the limit.
        let imported_categories = (0..40).map(|i| format!("Imported {i}")).collect::<Vec<_>>();
        form.borrow_mut().open(
            &app,
            EventEditorDetails {
                categories: imported_categories,
                ..Default::default()
            },
            "Imported description",
            vec![1, 2, 3, 4, 5, 6],
            false,
            false,
        );
        fields.set_most_reminders(5);
        assert!(form.borrow().patch(&app).unwrap().is_empty());
        let original_categories = fields.get_categories();
        fields.set_categories(format!("{original_categories}; New typed category").into());
        let count = saves.get();
        click_action(&app, "Create");
        assert_eq!(saves.get(), count);
        assert!(!fields.get_categories_error().is_empty());
        assert_eq!(description.get_text(), "Imported description");

        // Moving one occurrence doesn't propose a new DTSTART for its rule.
        let times = app.global::<crate::CalendarEditorTimes>();
        let start = times.get_start_date();
        fields.set_microsoft(true);
        for rule in [
            "FREQ=WEEKLY;BYDAY=TH",
            "FREQ=MONTHLY;BYDAY=2TH",
            "FREQ=MONTHLY",
        ] {
            times.set_start_date("2026-12-10".into());
            form.borrow_mut().open(
                &app,
                EventEditorDetails {
                    rrule: Some(rule.into()),
                    ..Default::default()
                },
                "",
                vec![],
                false,
                false,
            );
            times.set_start_date("2026-12-29".into());
            assert!(form.borrow().patch(&app).unwrap().rrule.is_none(), "{rule}");
        }
        fields.set_microsoft(false);
        times.set_start_date(start);

        // Restore the rich production fixture for every device/theme render.
        form.borrow_mut().open(
            &app,
            EventEditorDetails {
                categories: vec!["Work".into(), "Planning".into()],
                html: Some(
                    "<p><b>Agenda</b></p><p>Review the <i>weekly plan</i> and next steps.</p>"
                        .into(),
                ),
                rrule: Some("FREQ=WEEKLY;COUNT=8".into()),
                ..Default::default()
            },
            "Agenda\nReview the weekly plan and next steps.",
            vec![15, 60],
            false,
            true,
        );
        for (device, width, height) in [
            ("desktop", 1320, 1000),
            ("phone", 390, 844),
            ("tablet", 768, 1024),
            ("phone-short", 390, 400),
        ] {
            for mode in ["light", "dark"] {
                let context = format!("{device}-{mode}");
                app.set_theme_mode(mode.into());
                // Resize and settle before finding this device's real gutter.
                capture("", width, height);
                return_to_top(&context, width, height);
                let fields = capture(&format!("{device}-{mode}-fields"), width, height);
                reach_description(&context, width, height);
                let details = capture(&format!("{device}-{mode}-description"), width, height);
                assert!(fields != details, "the form scrolls to the description");
                assert!(
                    description.get_tiles().row_count() > 0,
                    "native description is painted"
                );
                assert_description_pixels(&context, &app, &details, width, height);
                return_to_top(&context, width, height);
            }
        }
        app.hide().unwrap();
    }
}
