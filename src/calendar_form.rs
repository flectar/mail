//! Buffered calendar metadata and the native rich description editor.
//! Nothing is written to the calendar until the dialog's Save succeeds.
use crate::{
    AppWindow, CalendarDescription, CalendarEditorForm, ComposeEditorTile, EventReminders,
    compose_editor::{ComposeEditorStyle, LazyComposeEditor},
    rich_compose::{ComposeSelection, RichComposeDocument},
};
use chrono::{Datelike, Local, NaiveDate, TimeZone};
use flectar_mail_core::calendar::editor::{EventEditorDetails, EventEditorPatch};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, rc::Rc};

const LEADS: [i64; 10] = [0, 5, 10, 15, 30, 60, 120, 1440, 2880, 10080];
const WEEKDAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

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
        if index == 2 && form.interval == "2" {
            form.index = 4;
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
        Self {
            index: ui.get_repeat_index(),
            interval: ui.get_interval().to_string(),
            end: ui.get_end_index(),
            count: ui.get_count().to_string(),
            until: ui.get_until().to_string(),
            custom: ui.get_custom_rule().to_string(),
            weekdays: std::array::from_fn(|index| {
                ui.get_weekdays().row_data(index).unwrap_or(false)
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
        // "Every two weeks" is a preset, not a second multiplier on the
        // interval field. Changing to Weekly exposes that same interval of 2.
        let interval = if self.index == 4 {
            2
        } else {
            self.interval
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=10_000).contains(n))
                .ok_or("interval")?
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
    if let Some(html) = html {
        if document.load_html(html, description).is_some()
            && same_description_text(&document.plain_text(), description)
        {
            return true;
        }
        // Foreign HTML is only a formatting source after its rendered plain
        // text has been checked against the authoritative DESCRIPTION. An
        // occurrence's own text must never be replaced by its series' HTML.
        let mut rich = RichComposeDocument::default();
        if rich.load_foreign_html(html).is_some()
            && same_description_text(&rich.plain_text(), description)
        {
            *document = rich;
            return true;
        }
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
    if suggestion.is_empty() || categories.contains(&suggestion) {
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
    surface: LazyComposeEditor,
    opened_categories: String,
    opened_text: String,
    opened_html: Option<String>,
    opened_repeat: Option<RepeatForm>,
    opened_reminders: Vec<i64>,
    reminders: Vec<i64>,
    choices: Vec<i64>,
    creating: bool,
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
        app.global::<CalendarDescription>().set_preedit("".into());
        app.global::<CalendarDescription>().set_scroll_y(0.0);
        app.global::<CalendarDescription>()
            .set_link_editor_open(false);
        self.opened_categories = details.categories.join("; ");
        self.creating = creating;
        reminders.sort_unstable();
        reminders.dedup();
        self.opened_reminders = reminders.clone();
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
        ui.set_weekdays(ModelRc::new(VecModel::from(repeat.weekdays.to_vec())));
        ui.set_monthly_mode(repeat.monthly_mode);
        ui.set_month_day(repeat.month_day.into());
        ui.set_month_ordinal(repeat.month_ordinal);
        ui.set_month_weekday(repeat.month_weekday);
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
        ui.set_other_reminders(other_reminders);
        self.opened_repeat = Some(RepeatForm::read(app));
        self.apply_reminders(app);
        self.apply(app);
    }

    pub(crate) fn defaults(app: &AppWindow) -> Vec<i64> {
        app.global::<EventReminders>()
            .get_defaults()
            .iter()
            .filter_map(|i| usize::try_from(i).ok().and_then(|i| LEADS.get(i).copied()))
            .collect()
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
        if (self.creating || self.reminders != self.opened_reminders)
            && self.reminders.len() > ui.get_most_reminders().max(0) as usize
        {
            let error = ui.invoke_validation_error("reminder-limit".into());
            ui.set_reminder_error(error.clone());
            return Err(error.to_string());
        }
        let html = self
            .description_changed()
            .then(|| self.document.body_html().unwrap_or_default());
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
            Some(
                repeat
                    .rule(app.global::<crate::CalendarEditorTimes>().get_all_day())
                    .map_err(|code| {
                        let error = ui.invoke_validation_error(code.into());
                        ui.set_recurrence_error(error.clone());
                        error.to_string()
                    })?,
            )
        } else {
            None
        };
        Ok(EventEditorPatch {
            categories: (categories != self.opened_categories).then_some(parsed_categories),
            html,
            rrule,
            reminders: (self.creating || self.reminders != self.opened_reminders)
                .then(|| self.reminders.clone()),
        })
    }

    pub(crate) fn changed_description(&self) -> Option<String> {
        self.description_changed()
            .then(|| self.document.plain_text())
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
        ui.set_active_family(marks.family.map_or("", |family| family.name()).into());
        ui.set_active_size(marks.size.map_or("", |size| size.name()).into());
        ui.set_active_align(marks.align.name().into());
        ui.set_active_link(self.document.active_link().unwrap_or_default().into());
        self.render(app);
    }

    fn render(&mut self, app: &AppWindow) {
        let ui = app.global::<CalendarDescription>();
        if ui.get_editor_width() < 1.0 {
            return;
        }
        let rendered = self.surface.render(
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
        ui.set_tiles(ModelRc::new(VecModel::from(tiles)));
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
        let ui = app.global::<CalendarEditorForm>();
        ui.set_reminder_choices(ModelRc::new(VecModel::from(labels)));
        ui.set_reminders(ModelRc::new(VecModel::from(chosen)));
    }
}

pub(crate) fn install(app: &AppWindow) -> Rc<RefCell<CalendarForm>> {
    let state = Rc::new(RefCell::new(CalendarForm::default()));
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>()
        .on_edited(move |text, anchor, cursor| {
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
            {
                state.document.synchronize(&text, anchor, cursor);
                state.apply(&app);
            }
        });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarDescription>()
        .on_selection(move |anchor, cursor| {
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
            {
                state.document.update_selection(anchor, cursor);
                state.apply(&app);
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
        .on_pointer(move |x, y, kind, shift| {
            if let Some(app) = weak.upgrade()
                && let Ok(mut state) = kept.try_borrow_mut()
            {
                let ui = app.global::<CalendarDescription>();
                let style = CalendarForm::style(&app);
                let selection = state.document.selection();
                let CalendarForm {
                    document, surface, ..
                } = &mut *state;
                if let Some(selected) = surface.handle_pointer(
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
                ) {
                    document.update_selection(selected.start, selected.end);
                }
                state.apply(&app);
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
            let style = CalendarForm::style(&app);
            let selection = state.document.selection();
            let CalendarForm {
                document, surface, ..
            } = &mut *state;
            let selected = surface.handle_navigation(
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
                    && let Some(chosen) = state.reminders.get_mut(row)
                {
                    *chosen = value;
                }
                state.reminders.sort_unstable();
                state.reminders.dedup();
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
        if let Ok(mut state) = kept.try_borrow_mut() {
            state.surface.release();
        }
    });
    let weak = app.as_weak();
    let kept = state.clone();
    app.global::<CalendarEditorForm>()
        .on_recurrence_changed(move || {
            weak.upgrade().is_some_and(|app| {
                kept.borrow()
                    .opened_repeat
                    .as_ref()
                    .is_some_and(|opened| *opened != RepeatForm::read(&app))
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

    fn click_action(app: &AppWindow, label: &str) {
        use i_slint_core::{
            accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
        };
        use std::ops::ControlFlow;
        let inner = WindowInner::from_pub(app.window());
        let item = ItemRc::new_root(inner.component())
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
            .unwrap_or_else(|| panic!("no visible action called {label}"));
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

    fn description_scroll_surfaces(
        app: &AppWindow,
    ) -> (
        i_slint_core::item_tree::ItemRc,
        i_slint_core::item_tree::ItemRc,
    ) {
        use i_slint_core::{
            accessibility::AccessibleStringProperty,
            item_tree::{ItemRc, ParentItemTraversalMode},
            items::Flickable,
            window::WindowInner,
        };
        use std::ops::ControlFlow;
        let inner = WindowInner::from_pub(app.window());
        // Find it even while clipped away: is_visible() is deliberately not
        // used until the real wheel events have brought its viewport on screen.
        let input = ItemRc::new_root(inner.component())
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
            .expect("the production description input exists");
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
        let description = app.global::<CalendarDescription>();
        description.invoke_selection(0, 6);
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
        description.invoke_history("undo".into());
        assert!(form.borrow().patch(&app).unwrap().is_empty());
        app.global::<CalendarEditorForm>()
            .set_custom_reminder("47".into());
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
        assert_eq!(form.borrow().patch(&app).unwrap().reminders, Some(vec![]));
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
        let saves = Rc::new(std::cell::Cell::new(0));
        let saved = saves.clone();
        app.on_calendar_save_event(move |_| saved.set(saved.get() + 1));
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
        fields.set_custom_reminder("".into());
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
