//! Buffered calendar metadata and the native rich description editor.
//! Nothing is written to the calendar until the dialog's Save succeeds.
use crate::{
    AppWindow, CalendarDescription, CalendarEditorForm, ComposeEditorTile, EventReminders,
    compose_editor::{ComposeEditorStyle, LazyComposeEditor},
    rich_compose::{ComposeSelection, FontFamily, RichComposeDocument, TextSize},
};
use chrono::{Local, NaiveDate, TimeZone};
use flectar_mail_core::calendar::editor::{EventEditorDetails, EventEditorPatch};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, rc::Rc};

const LEADS: [i64; 10] = [0, 5, 10, 15, 30, 60, 120, 1440, 2880, 10080];

#[derive(Clone, Debug, PartialEq, Eq)]
struct RepeatForm {
    index: i32,
    interval: String,
    end: i32,
    count: String,
    until: String,
    custom: String,
}

impl RepeatForm {
    fn from_rule(rule: Option<&str>, date: &str) -> Self {
        let mut form = Self {
            index: 0,
            interval: "1".into(),
            end: 0,
            count: "10".into(),
            until: date.into(),
            custom: rule.unwrap_or_default().into(),
        };
        let Some(rule) = rule else {
            return form;
        };
        form.index = 7;
        let fields = rule
            .split(';')
            .filter_map(|p| p.split_once('='))
            .collect::<std::collections::HashMap<_, _>>();
        if fields.keys().any(|key| {
            !matches!(
                *key,
                "FREQ" | "INTERVAL" | "COUNT" | "UNTIL" | "BYDAY" | "WKST"
            )
        }) || fields.get("WKST").is_some_and(|day| *day != "MO")
        {
            return form;
        }
        let index = match (fields.get("FREQ").copied(), fields.get("BYDAY").copied()) {
            (Some("DAILY"), None) => 1,
            (Some("WEEKLY"), None) => 2,
            (Some("WEEKLY"), Some("MO,TU,WE,TH,FR")) => 3,
            (Some("MONTHLY"), None) => 5,
            (Some("YEARLY"), None) => 6,
            _ => return form,
        };
        form.index = index;
        form.interval = fields.get("INTERVAL").copied().unwrap_or("1").into();
        if index == 2 && form.interval == "2" {
            form.index = 4;
            form.interval = "1".into();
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
        }
    }

    fn rule(&self, all_day: bool) -> Result<String, &'static str> {
        if self.index == 0 {
            return Ok(String::new());
        }
        if self.index == 7 {
            let rule = self.custom.trim().to_ascii_uppercase();
            flectar_mail_core::calendar::editor::validate_rule(&rule).map_err(|_| "rule")?;
            return Ok(rule);
        }
        let interval = self
            .interval
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=10_000).contains(n))
            .ok_or("interval")?;
        let mut rule = match self.index {
            1 => "FREQ=DAILY".to_owned(),
            2 | 4 => "FREQ=WEEKLY".to_owned(),
            3 => "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_owned(),
            5 => "FREQ=MONTHLY".to_owned(),
            6 => "FREQ=YEARLY".to_owned(),
            _ => return Err("rule"),
        };
        let interval = interval
            .checked_mul(if self.index == 4 { 2 } else { 1 })
            .filter(|n| *n <= 10_000)
            .ok_or("interval")?;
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
        self.document.reset();
        if !details.html.as_deref().is_some_and(|html| {
            self.document
                .load_html(html, description)
                .or_else(|| self.document.load_foreign_html(html))
                .is_some()
        }) {
            self.document.load(description, 0, 0);
        }
        self.document.mark_saved();
        self.opened_text = self.document.text().to_owned();
        self.opened_html = self.document.body_html();
        app.global::<CalendarDescription>().set_preedit("".into());
        app.global::<CalendarDescription>().set_scroll_y(0.0);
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
        ui.set_recurrence_changeable(!details.has_overrides);
        ui.set_custom_reminder("".into());
        ui.set_error("".into());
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
        let repeat = RepeatForm::read(app);
        let rule_changed = self
            .opened_repeat
            .as_ref()
            .is_some_and(|opened| *opened != repeat);
        let rrule = if rule_changed {
            Some(
                repeat
                    .rule(app.global::<crate::CalendarEditorTimes>().get_all_day())
                    .map_err(|code| ui.invoke_validation_error(code.into()).to_string())?,
            )
        } else {
            None
        };
        Ok(EventEditorPatch {
            categories: (categories != self.opened_categories).then(|| {
                categories
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            }),
            html: self
                .description_changed()
                .then(|| self.document.body_html().unwrap_or_default()),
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
        ui.set_family_index(match marks.family.unwrap_or_default() {
            FontFamily::Default => 0,
            FontFamily::Serif => 1,
            FontFamily::Monospace => 2,
        });
        ui.set_size_index(match marks.size.unwrap_or_default() {
            TextSize::Small => 0,
            TextSize::Normal => 1,
            TextSize::Large => 2,
            TextSize::Huge => 3,
        });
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
            if state.reminders.len() >= ui.get_most_reminders() as usize {
                return;
            }
            let typed = ui.get_custom_reminder();
            let value = if typed.trim().is_empty() {
                LEADS
                    .iter()
                    .copied()
                    .find(|m| *m >= 15 && !state.reminders.contains(m))
            } else {
                typed.trim().parse::<i64>().ok().filter(|m| {
                    (0..=flectar_mail_core::calendar::alarms::MAX_LEAD_MINUTES).contains(m)
                })
            };
            let Some(value) = value else {
                ui.set_error(ui.invoke_validation_error("reminder".into()));
                return;
            };
            if !state.reminders.contains(&value) {
                state.reminders.push(value);
                state.reminders.sort_unstable();
            }
            ui.set_custom_reminder("".into());
            ui.set_error("".into());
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
        };
        assert_eq!(
            form.rule(false).unwrap(),
            "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;COUNT=10"
        );
        form.index = 4;
        form.end = 2;
        assert_eq!(
            form.rule(true).unwrap(),
            "FREQ=WEEKLY;INTERVAL=2;UNTIL=20261231"
        );
        form.interval = "0".into();
        assert_eq!(form.rule(false), Err("interval"));
        form.index = 7;
        form.custom = "FREQ=MONTHLY;BYDAY=-1FR;COUNT=4".into();
        assert_eq!(form.rule(false).unwrap(), form.custom);
        let standard = RepeatForm::from_rule(Some("FREQ=WEEKLY;INTERVAL=2;COUNT=4"), "2026-12-10");
        assert_eq!(standard.index, 4);
        assert_eq!(
            standard.rule(false).unwrap(),
            "FREQ=WEEKLY;INTERVAL=2;COUNT=4"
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
        description.invoke_format("italic".into());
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
        assert!(!app.global::<CalendarEditorForm>().get_error().is_empty());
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
            if let Some(dir) = std::env::var_os("FLECTAR_CALENDAR_COMPLETE_SCREENSHOT_DIR") {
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
        for (device, width, height) in [
            ("desktop", 1320, 1000),
            ("phone", 390, 844),
            ("tablet", 768, 1024),
            ("phone-short", 390, 400),
        ] {
            for mode in ["light", "dark"] {
                app.set_theme_mode(mode.into());
                let fields = capture(&format!("{device}-{mode}-fields"), width, height);
                // Use the outer scroll gutter, not the fixed heading or the
                // description's nested scroll surface on a short window.
                let scroll_at = slint::LogicalPosition::new(
                    if device == "desktop" {
                        width as f32 / 2. + 270.
                    } else {
                        width as f32 - 10.
                    },
                    height as f32 / 2.,
                );
                app.window()
                    .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                        position: scroll_at,
                        delta_x: 0.,
                        delta_y: -3000.,
                    });
                let details = capture(&format!("{device}-{mode}-description"), width, height);
                assert!(fields != details, "the form scrolls to the description");
                assert!(
                    description.get_tiles().row_count() > 0,
                    "native description is painted"
                );
                app.window()
                    .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                        position: scroll_at,
                        delta_x: 0.,
                        delta_y: 3000.,
                    });
            }
        }
        app.hide().unwrap();
    }
}
