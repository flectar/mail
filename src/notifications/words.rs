//! The words of notifications without the window, as Android shows them
//! from the background: new mail a check found, and reminders with the dates
//! they give. build.rs reads the catalogs Slint bundles, the way Slint reads
//! them; this chooses and fills them in as its `@tr` does, so the words come
//! out the same (see the tests).

use super::FixedWords;
use crate::date_format::{English, JoinKey, MonthForm, PatternKey, Vocabulary};

struct Catalog {
    /// The catalog's directory under lang/, as Slint selects it.
    language: &'static str,
    /// The gettext expression giving the plural form of `n`.
    plural: &'static str,
    /// SINGLES in the catalog's language, `None` where untranslated.
    singles: &'static [Option<&'static str>],
    /// The date vocabulary in the catalog's language, in build.rs's order
    /// (see [`Speech::date`]), `None` where untranslated.
    dates: &'static [Option<&'static str>],
    /// PLURALS' forms in the catalog's language.
    plurals: &'static [Option<&'static [&'static str]>],
}

include!(concat!(env!("OUT_DIR"), "/notification_words.rs"));

/// The phrases app.slint's I18n uses, in build.rs's order.
const SINGLES: [&str; 17] = [
    "New message",
    "(No subject)",
    "Open",
    "Mark as read",
    "Archive",
    "Delete",
    "New mail",
    "New mail without sound",
    "Join",
    "Snooze",
    "Dismiss",
    "Event reminders",
    "Event reminders without sound",
    "Today",
    "Tomorrow",
    "All day",
    "(untitled event)",
];
const TODAY: usize = 13;
const TOMORROW: usize = 14;
const ALL_DAY: usize = 15;
const UNTITLED_EVENT: usize = 16;
const PLURALS: [[&str; 2]; 4] = [
    ["{n} new message", "{n} new messages"],
    ["{0} and {n} more", "{0} and {n} more"],
    ["{n} unread message", "{n} unread messages"],
    ["{n} unread conversation", "{n} unread conversations"],
];
const NEW_MESSAGES: usize = 0;
const MORE_SENDERS: usize = 1;
const UNREAD_COUNT: usize = 2;
const UNREAD_CONVERSATIONS: usize = 3;

/// One language's notification words.
pub(crate) struct Speech {
    catalog: Option<&'static Catalog>,
    rule: Option<Rule>,
}

impl Speech {
    /// The words in `language`, a name as Slint's `select_bundled_translation`
    /// takes it; the source phrases for one without a catalog, such as "en".
    pub(crate) fn new(language: &str) -> Self {
        let catalog = CATALOGS.iter().find(|catalog| catalog.language == language);
        Self {
            catalog,
            rule: catalog.and_then(|catalog| Rule::parse(catalog.plural)),
        }
    }

    fn single(&self, index: usize) -> String {
        self.catalog
            .and_then(|catalog| catalog.singles[index])
            .unwrap_or(SINGLES[index])
            .to_owned()
    }

    /// Match Slint's bundled plurals. Use the catalog's rule for a translation
    /// and the English rule for the source forms.
    fn plural(&self, index: usize, n: i32, first: Option<&str>) -> String {
        let english = usize::from(n != 1);
        let (forms, form) = match self.catalog.and_then(|catalog| catalog.plurals[index]) {
            Some(forms) => (
                forms,
                self.rule.as_ref().map_or(english, |rule| rule.form(n)),
            ),
            None => (&PLURALS[index][..], english),
        };
        let chosen = forms
            .get(form)
            .or(forms.first())
            .copied()
            .unwrap_or_default();
        format(chosen, first.as_slice(), Some(n))
    }

    /// A word of the date vocabulary by its place in build.rs's list:
    /// months abbreviated (from 0), in a date (12) and on their own (24),
    /// weekdays from Monday (36) and their abbreviations (43), AM and PM
    /// (50), Yesterday (52), the patterns in [`PatternKey`] order (53), and
    /// the range and date-and-time templates (66). `None` where the catalog
    /// has no translation, which Slint shows as the source phrase.
    fn date(&self, index: usize) -> Option<&'static str> {
        self.catalog
            .and_then(|catalog| catalog.dates.get(index).copied().flatten())
    }

    /// The words that don't depend on the mail.
    pub(crate) fn fixed(&self) -> FixedWords {
        FixedWords {
            new_message: self.single(0),
            no_subject: self.single(1),
            open: self.single(2),
            mark_read: self.single(3),
            archive: self.single(4),
            delete: self.single(5),
            new_mail_channel: self.single(6),
            quiet_mail_channel: self.single(7),
            join: self.single(8),
            snooze: self.single(9),
            dismiss: self.single(10),
            reminder_channel: self.single(11),
            quiet_reminder_channel: self.single(12),
        }
    }

    /// The words a reminder's time and title may use: Today, Tomorrow and
    /// All day, and the title of an event without one.
    pub(crate) fn reminder_words(&self) -> ReminderWords {
        ReminderWords {
            today: self.single(TODAY),
            tomorrow: self.single(TOMORROW),
            all_day: self.single(ALL_DAY),
            untitled_event: self.single(UNTITLED_EVENT),
        }
    }

    /// "3 new messages", the title of a summary.
    pub(crate) fn new_messages(&self, count: i32) -> String {
        self.plural(NEW_MESSAGES, count, None)
    }

    /// "Ana, Bo and 2 more", the senders of a summary.
    pub(crate) fn more_senders(&self, senders: &str, count: i32) -> String {
        self.plural(MORE_SENDERS, count, Some(senders))
    }

    /// "3 unread messages", what a screen reader says for the app icon.
    pub(crate) fn unread_count(&self, count: i32) -> String {
        self.plural(UNREAD_COUNT, count, None)
    }

    /// "3 unread conversations", what it says where the mail list shows
    /// conversations.
    pub(crate) fn unread_conversations(&self, count: i32) -> String {
        self.plural(UNREAD_CONVERSATIONS, count, None)
    }
}

/// What [`Speech::reminder_words`] gives.
pub(crate) struct ReminderWords {
    pub(crate) today: String,
    pub(crate) tomorrow: String,
    pub(crate) all_day: String,
    pub(crate) untitled_event: String,
}

/// The dates of reminders, as I18n's date callbacks give them in the
/// window.
impl Vocabulary for Speech {
    fn month(&self, form: MonthForm, month: u32) -> String {
        let first = match form {
            MonthForm::Abbreviated => 0,
            MonthForm::Wide => 12,
            MonthForm::Standalone => 24,
        };
        match self.date(first + (month as usize + 11) % 12) {
            Some(name) => name.to_owned(),
            None => English.month(form, month),
        }
    }

    fn weekday(&self, abbreviated: bool, days_from_monday: u32) -> String {
        let first = if abbreviated { 43 } else { 36 };
        match self.date(first + days_from_monday as usize % 7) {
            Some(name) => name.to_owned(),
            None => English.weekday(abbreviated, days_from_monday),
        }
    }

    fn day_period(&self, pm: bool) -> String {
        match self.date(50 + usize::from(pm)) {
            Some(period) => period.to_owned(),
            None => English.day_period(pm),
        }
    }

    fn yesterday(&self) -> String {
        match self.date(52) {
            Some(yesterday) => yesterday.to_owned(),
            None => English.yesterday(),
        }
    }

    fn pattern(&self, key: PatternKey) -> String {
        match self.date(53 + key as usize) {
            Some(pattern) => pattern.to_owned(),
            None => English.pattern(key),
        }
    }

    /// The template as the window has it: I18n fills its parts in with
    /// `{0}` and `{1}`.
    fn join(&self, key: JoinKey) -> String {
        let template = match key {
            JoinKey::Range => self.date(66),
            JoinKey::DateAtTime => self.date(67),
        };
        format(
            template.unwrap_or_else(|| key.english()),
            &["{0}", "{1}"],
            None,
        )
    }
}

/// Slint's `@tr` formatting: `{}` takes the next argument, `{0}` the first,
/// `{n}` the count of a plural, and doubled braces stand for one. A
/// reference to a missing argument stays as written.
fn format(text: &str, arguments: &[&str], n: Option<i32>) -> String {
    let argument = |key: &str, next: &mut usize| -> Option<String> {
        let index = if key.is_empty() {
            *next += 1;
            Some(*next - 1)
        } else {
            key.parse::<usize>().ok()
        };
        match index {
            Some(index) => arguments.get(index).map(|&argument| argument.to_owned()),
            None => n.filter(|_| key == "n").map(|n| n.to_string()),
        }
    };
    let mut out = String::with_capacity(text.len() + 8);
    let (mut next, mut position) = (0, 0);
    while let Some(found) = text[position..].find(['{', '}']) {
        let brace = position + found;
        if text.len() - position < found + 1 {
            break;
        }
        if &text[brace..=brace] == "}" {
            out.push_str(&text[position..=brace]);
            position = if text.get(brace + 1..=brace + 1) == Some("}") {
                brace + 2
            } else {
                brace + 1
            };
            continue;
        }
        if text.get(brace + 1..=brace + 1) == Some("{") {
            out.push_str(&text[position..=brace]);
            position = brace + 2;
            continue;
        }
        let Some(end) = text[brace..].find('}').map(|end| end + brace) else {
            out.push_str(&text[position..=brace]);
            position = brace + 1;
            continue;
        };
        out.push_str(&text[position..brace]);
        match argument(text[brace + 1..end].trim(), &mut next) {
            Some(value) => out.push_str(&value),
            None => out.push_str(&text[brace..=end]),
        }
        position = end + 1;
    }
    out.push_str(&text[position..]);
    out
}

/// A gettext plural expression, such as
/// `n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 ? 1 : 2`.
#[derive(Debug)]
enum Rule {
    N,
    Number(i64),
    Not(Box<Rule>),
    Binary(Box<Rule>, Op, Box<Rule>),
    Choose(Box<Rule>, Box<Rule>, Box<Rule>),
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Or,
    And,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    Remainder,
}

impl Rule {
    fn parse(text: &str) -> Option<Self> {
        let mut parser = Parser(text.as_bytes(), 0);
        let rule = parser.choose()?;
        parser.blank();
        (parser.1 == parser.0.len()).then_some(rule)
    }

    /// The plural form of `n`.
    fn form(&self, n: i32) -> usize {
        usize::try_from(self.value(i64::from(n))).unwrap_or(0)
    }

    fn value(&self, n: i64) -> i64 {
        match self {
            Self::N => n,
            Self::Number(number) => *number,
            Self::Not(rule) => i64::from(rule.value(n) == 0),
            Self::Choose(condition, yes, no) => {
                if condition.value(n) != 0 {
                    yes.value(n)
                } else {
                    no.value(n)
                }
            }
            Self::Binary(left, op, right) => {
                let (left, right) = (left.value(n), right.value(n));
                i64::from(match op {
                    Op::Or => left != 0 || right != 0,
                    Op::And => left != 0 && right != 0,
                    Op::Equal => left == right,
                    Op::NotEqual => left != right,
                    Op::Less => left < right,
                    Op::LessOrEqual => left <= right,
                    Op::Greater => left > right,
                    Op::GreaterOrEqual => left >= right,
                    Op::Remainder => return left.checked_rem(right).unwrap_or(0),
                })
            }
        }
    }
}

/// C's precedence: `?:`, `||`, `&&`, comparisons, `%`, `!`.
struct Parser<'a>(&'a [u8], usize);

impl Parser<'_> {
    fn blank(&mut self) {
        while self.0.get(self.1).is_some_and(u8::is_ascii_whitespace) {
            self.1 += 1;
        }
    }

    fn eat(&mut self, token: &str) -> bool {
        self.blank();
        let found = self.0[self.1..].starts_with(token.as_bytes());
        if found {
            self.1 += token.len();
        }
        found
    }

    fn choose(&mut self) -> Option<Rule> {
        let condition = self.or()?;
        if !self.eat("?") {
            return Some(condition);
        }
        let yes = self.choose()?;
        self.eat(":").then_some(())?;
        let no = self.choose()?;
        Some(Rule::Choose(condition.into(), yes.into(), no.into()))
    }

    fn or(&mut self) -> Option<Rule> {
        let mut rule = self.and()?;
        while self.eat("||") {
            rule = Rule::Binary(rule.into(), Op::Or, self.and()?.into());
        }
        Some(rule)
    }

    fn and(&mut self) -> Option<Rule> {
        let mut rule = self.compare()?;
        while self.eat("&&") {
            rule = Rule::Binary(rule.into(), Op::And, self.compare()?.into());
        }
        Some(rule)
    }

    fn compare(&mut self) -> Option<Rule> {
        let mut rule = self.remainder()?;
        loop {
            let op = if self.eat("==") {
                Op::Equal
            } else if self.eat("!=") {
                Op::NotEqual
            } else if self.eat("<=") {
                Op::LessOrEqual
            } else if self.eat(">=") {
                Op::GreaterOrEqual
            } else if self.eat("<") {
                Op::Less
            } else if self.eat(">") {
                Op::Greater
            } else {
                return Some(rule);
            };
            rule = Rule::Binary(rule.into(), op, self.remainder()?.into());
        }
    }

    fn remainder(&mut self) -> Option<Rule> {
        let mut rule = self.unary()?;
        while self.eat("%") {
            rule = Rule::Binary(rule.into(), Op::Remainder, self.unary()?.into());
        }
        Some(rule)
    }

    fn unary(&mut self) -> Option<Rule> {
        if self.eat("!") && !self.0[self.1..].starts_with(b"=") {
            return Some(Rule::Not(self.unary()?.into()));
        }
        if self.eat("(") {
            let rule = self.choose()?;
            return self.eat(")").then_some(rule);
        }
        if self.eat("n") {
            return Some(Rule::N);
        }
        self.blank();
        let start = self.1;
        while self.0.get(self.1).is_some_and(u8::is_ascii_digit) {
            self.1 += 1;
        }
        std::str::from_utf8(&self.0[start..self.1])
            .ok()?
            .parse()
            .ok()
            .map(Rule::Number)
    }
}

#[cfg(test)]
mod tests {
    use super::{CATALOGS, Catalog, MORE_SENDERS, PLURALS, Rule, Speech, format};
    use crate::{
        AppWindow, I18n,
        date_format::{DateFormats, HourCycle},
    };
    use slint::ComponentHandle;
    use std::rc::Rc;

    fn headless_platform() -> Box<dyn slint::platform::Platform> {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        Box::new(Headless(window))
    }

    /// Every bundled catalog, and the source phrases, say the same as the
    /// window does, for every count a notification can show and in every
    /// date a reminder can give.
    #[test]
    fn the_words_match_the_window_in_every_language() {
        slint::platform::set_platform(headless_platform()).unwrap();
        let app = AppWindow::new().unwrap();
        // The tray is compiled separately. It must follow the same language
        // switches, including the plural forms of in-progress catalogs.
        let tray = crate::tray_ui::FlectarTray::new().unwrap();
        let i18n = app.global::<I18n>();
        let languages =
            std::iter::once("en").chain(CATALOGS.iter().map(|catalog| catalog.language));
        for language in languages {
            slint::select_bundled_translation(language).unwrap();
            let speech = Speech::new(language);
            let fixed = speech.fixed();
            assert_eq!(
                fixed.new_message,
                i18n.invoke_notification_new_message().as_str(),
                "{language}"
            );
            assert_eq!(
                fixed.no_subject,
                i18n.invoke_notification_no_subject().as_str(),
                "{language}"
            );
            assert_eq!(
                fixed.open,
                i18n.invoke_notification_open().as_str(),
                "{language}"
            );
            assert_eq!(
                fixed.mark_read,
                i18n.invoke_notification_mark_read().as_str(),
                "{language}"
            );
            assert_eq!(
                fixed.archive,
                i18n.invoke_notification_archive().as_str(),
                "{language}"
            );
            assert_eq!(
                fixed.delete,
                i18n.invoke_notification_delete().as_str(),
                "{language}"
            );
            assert_eq!(
                fixed.new_mail_channel,
                i18n.invoke_notification_new_mail_channel().as_str(),
                "{language}"
            );
            assert_eq!(
                fixed.quiet_mail_channel,
                i18n.invoke_notification_quiet_mail_channel().as_str(),
                "{language}"
            );
            assert_eq!(
                (
                    fixed.join.as_str(),
                    fixed.snooze.as_str(),
                    fixed.dismiss.as_str()
                ),
                (
                    i18n.invoke_notification_join().as_str(),
                    i18n.invoke_notification_snooze().as_str(),
                    i18n.invoke_notification_dismiss().as_str()
                ),
                "{language}"
            );
            assert_eq!(
                (
                    fixed.reminder_channel.as_str(),
                    fixed.quiet_reminder_channel.as_str()
                ),
                (
                    i18n.invoke_notification_reminder_channel().as_str(),
                    i18n.invoke_notification_quiet_reminder_channel().as_str()
                ),
                "{language}"
            );
            let reminder = speech.reminder_words();
            assert_eq!(
                (
                    reminder.today.as_str(),
                    reminder.tomorrow.as_str(),
                    reminder.all_day.as_str(),
                    reminder.untitled_event.as_str()
                ),
                (
                    i18n.invoke_reminder_today().as_str(),
                    i18n.invoke_reminder_tomorrow().as_str(),
                    i18n.invoke_calendar_all_day().as_str(),
                    i18n.invoke_untitled_event().as_str()
                ),
                "{language}"
            );
            for cycle in [HourCycle::Twelve, HourCycle::TwentyFour] {
                assert_eq!(
                    DateFormats::from_vocabulary(&speech, cycle),
                    DateFormats::load(&i18n, cycle),
                    "{language} {cycle:?}"
                );
            }
            for count in (0..=250).chain([999, 1000, 1001, 12_345]) {
                assert_eq!(
                    speech.new_messages(count),
                    i18n.invoke_notification_new_messages(count).as_str(),
                    "{language} {count}"
                );
                assert_eq!(
                    speech.more_senders("Ana, Bo", count),
                    i18n.invoke_notification_more_senders("Ana, Bo".into(), count)
                        .as_str(),
                    "{language} {count}"
                );
                let messages = speech.unread_count(count);
                let conversations = speech.unread_conversations(count);
                assert_eq!(
                    messages,
                    i18n.invoke_notification_unread_count(count).as_str(),
                    "{language} {count}"
                );
                assert_eq!(
                    conversations,
                    i18n.invoke_notification_unread_conversations(count)
                        .as_str(),
                    "{language} {count}"
                );
                tray.set_unread(count);
                for (grouped, label) in [(false, messages), (true, conversations)] {
                    tray.set_conversations(grouped);
                    assert_eq!(
                        tray.get_unread_label().as_str(),
                        if count == 0 { "" } else { label.as_str() },
                        "{language} {count} grouped={grouped}"
                    );
                }
            }
        }
    }

    // Keep the six forms distinguishable even before Weblate has translated
    // the sender summary. Use its actual header as soon as the catalog lands.
    #[test]
    fn arabic_sender_counts_use_all_six_forms_in_slint_and_notifications() {
        const FORMS: &[&str] = &[
            "zero {n} {0}",
            "one {n} {0}",
            "two {n} {0}",
            "few {n} {0}",
            "many {n} {0}",
            "other {n} {0}",
        ];
        static ARABIC: Catalog = Catalog {
            language: "ar",
            plural: "n==0 ? 0 : n==1 ? 1 : n==2 ? 2 : n%100>=3 && n%100<=10 ? 3 : n%100>=11 ? 4 : 5",
            singles: &[],
            dates: &[],
            plurals: &[None, Some(FORMS), None, None],
        };
        let catalog = CATALOGS
            .iter()
            .find(|c| c.language == "ar")
            .unwrap_or(&ARABIC);
        let speech = Speech {
            catalog: Some(&ARABIC),
            rule: Rule::parse(catalog.plural),
        };
        let context = i_slint_core::SlintContext::new(headless_platform());
        context.set_bundled_languages([("".into(), '.'), ("ar".into(), '٫')]);
        context.select_bundled_translation("ar").unwrap();
        let mut text = String::new();
        let mut forms = Vec::new();
        for form in PLURALS[MORE_SENDERS].iter().chain(FORMS) {
            let start = text.len() as u32;
            text.push_str(form);
            forms.push(start..text.len() as u32);
        }
        let split = PLURALS[MORE_SENDERS].len() as u32;
        let plurals = i_slint_core::translations::BundledPlurals {
            text: &text,
            forms: &forms,
            ranges: &[0..split, split..forms.len() as u32],
            count: 1,
        };
        let senders = "ليلى، Ada";
        for (n, category) in [
            (0, "zero"),
            (1, "one"),
            (2, "two"),
            (3, "few"),
            (10, "few"),
            (11, "many"),
            (99, "many"),
            (100, "other"),
            (101, "other"),
            (102, "other"),
            (103, "few"),
            (110, "few"),
            (111, "many"),
        ] {
            let expected = format!("{category} {n} {senders}");
            assert_eq!(speech.more_senders(senders, n), expected);
            let shown = context.translate_from_bundled_plurals(
                &plurals,
                0,
                &[
                    None,
                    Some(|count| match count {
                        0 => 0,
                        1 => 1,
                        2 => 2,
                        _ => match count % 100 {
                            3..=10 => 3,
                            11..=99 => 4,
                            _ => 5,
                        },
                    }),
                ],
                &[senders],
                n,
            );
            assert_eq!(shown.as_str(), expected);
        }
    }

    #[test]
    fn every_plural_rule_parses() {
        for catalog in CATALOGS {
            assert!(
                Rule::parse(catalog.plural).is_some(),
                "{}",
                catalog.language
            );
        }
        let russian = Rule::parse(
            "n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2",
        )
        .unwrap();
        let forms = [1, 2, 5, 11, 12, 21, 22, 25, 111, 112].map(|n| russian.form(n));
        assert_eq!(forms, [0, 1, 2, 2, 2, 0, 1, 2, 2, 2]);
        assert!(Rule::parse("n != 1 ?").is_none());
        assert!(Rule::parse("(n").is_none());
    }

    #[test]
    fn formatting_follows_slint() {
        assert_eq!(format("{n} new", &[], Some(3)), "3 new");
        assert_eq!(
            format("{0} and {n} more", &["Ana"], Some(2)),
            "Ana and 2 more"
        );
        assert_eq!(format("{} and {n}", &["Ana"], Some(2)), "Ana and 2");
        assert_eq!(format("{{0}} {}", &["Ana"], Some(1)), "{0} Ana");
        assert_eq!(format("{1} {x}", &["Ana"], Some(1)), "{1} {x}");
        assert_eq!(format("{0} new", &[], Some(1)), "{0} new");
        // Two parts in either order, as dates join them, and no count.
        assert_eq!(format("{1} – {0}", &["9", "5"], None), "5 – 9");
        assert_eq!(format("{} at {}", &["Mon", "10:00"], None), "Mon at 10:00");
        assert_eq!(format("{n} {2}", &["a", "b"], None), "{n} {2}");
    }
}
