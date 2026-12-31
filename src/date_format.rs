//! Locale-aware date and time text.
//!
//! Translators own the vocabulary (month and weekday names, AM/PM markers)
//! and CLDR-style patterns such as `MMM d, y`, so each language decides the
//! order, punctuation and compactness of its dates instead of only naming the
//! months. Controllers format through the formats loaded for the UI thread.
//! They are reloaded whenever the language or the time format changes, and
//! the window's `date-formats-changed` callback then rebuilds its date text.

use crate::number_format::Digits;
use crate::ui_language::language_and_region;
use crate::{AppWindow, I18n};
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike, Weekday};
use flectar_mail_core::models::{FirstWeekday, TimeFormat};
use i_slint_core::translations::isolate;
use slint::ComponentHandle;
use std::{borrow::Cow, cell::RefCell, fmt::Write, iter::Peekable, rc::Rc, time::Duration};

pub(crate) mod finder;

/// The clock used for times of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HourCycle {
    Twelve,
    TwentyFour,
}

impl HourCycle {
    pub(crate) fn for_preference(preference: TimeFormat) -> Self {
        match preference {
            TimeFormat::Automatic => regional_hour_cycle(time_locale().as_deref()),
            TimeFormat::TwelveHour => Self::Twelve,
            TimeFormat::TwentyFourHour => Self::TwentyFour,
        }
    }
}

/// How much of a date to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DateStyle {
    /// Day and month in dense lists, such as "Oct 22".
    ShortDayMonth,
    /// A date with its year in dense lists, such as "Oct 22, 2026".
    Short,
    /// A date on its own, such as "Oct 22, 2026".
    Medium,
    /// A date with its weekday, such as "Thu, Oct 22, 2026".
    WeekdayMedium,
    /// A day heading without the year, such as "Thursday, October 22".
    WeekdayDayMonth,
    /// A month heading, such as "October 2026".
    MonthYear,
}

impl DateStyle {
    fn pattern(self) -> PatternKey {
        match self {
            Self::ShortDayMonth => PatternKey::ShortDayMonth,
            Self::Short => PatternKey::ShortDate,
            Self::Medium => PatternKey::Date,
            Self::WeekdayMedium => PatternKey::WeekdayDate,
            Self::WeekdayDayMonth => PatternKey::WeekdayDayMonth,
            Self::MonthYear => PatternKey::MonthYear,
        }
    }
}

/// Translated vocabulary and parsed patterns for one language and clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DateFormats {
    hour_cycle: HourCycle,
    digits: Digits,
    months: [String; 12],
    abbreviated_months: [String; 12],
    standalone_months: [String; 12],
    /// Monday first, as `Weekday::num_days_from_monday` counts.
    weekdays: [String; 7],
    abbreviated_weekdays: [String; 7],
    am: String,
    pm: String,
    yesterday: String,
    patterns: Vec<Pattern>,
    range: Join,
    date_at_time: Join,
    /// The day weeks start on in the calendar and date pickers.
    first_weekday: Weekday,
}

impl DateFormats {
    /// The source-language formats, used until the catalog is loaded.
    pub(crate) fn english(hour_cycle: HourCycle) -> Self {
        Self::from_vocabulary(&English, hour_cycle)
    }

    pub(crate) fn load(i18n: &I18n<'_>, hour_cycle: HourCycle) -> Self {
        Self::from_vocabulary(&Catalog(i18n), hour_cycle)
    }

    pub(crate) fn from_vocabulary(vocabulary: &impl Vocabulary, hour_cycle: HourCycle) -> Self {
        let months = |form: MonthForm| -> [String; 12] {
            std::array::from_fn(|index| vocabulary.month(form, index as u32 + 1))
        };
        let weekdays = |abbreviated: bool| -> [String; 7] {
            std::array::from_fn(|index| vocabulary.weekday(abbreviated, index as u32))
        };
        Self {
            hour_cycle,
            digits: Digits::Latin,
            months: months(MonthForm::Wide),
            abbreviated_months: months(MonthForm::Abbreviated),
            standalone_months: months(MonthForm::Standalone),
            weekdays: weekdays(false),
            abbreviated_weekdays: weekdays(true),
            am: vocabulary.day_period(false),
            pm: vocabulary.day_period(true),
            yesterday: vocabulary.yesterday(),
            // A pattern the translation broke falls back to the source
            // pattern rather than printing the mistake into every date.
            patterns: PatternKey::ALL
                .iter()
                .map(|&key| {
                    Pattern::parse(&vocabulary.pattern(key))
                        .or_else(|_| Pattern::parse(key.english()))
                        .expect("source date patterns parse")
                })
                .collect(),
            range: Join::parse(&vocabulary.join(JoinKey::Range))
                .or_else(|| Join::parse(JoinKey::Range.english()))
                .expect("source date range template parses"),
            date_at_time: Join::parse(&vocabulary.join(JoinKey::DateAtTime))
                .or_else(|| Join::parse(JoinKey::DateAtTime.english()))
                .expect("source date and time template parses"),
            first_weekday: Weekday::Mon,
        }
    }

    pub(crate) fn with_digits(self, digits: Digits) -> Self {
        Self { digits, ..self }
    }

    /// These formats with weeks that start on `first_weekday`.
    pub(crate) fn with_first_weekday(self, first_weekday: Weekday) -> Self {
        Self {
            first_weekday,
            ..self
        }
    }

    pub(crate) fn first_weekday(&self) -> Weekday {
        self.first_weekday
    }

    pub(crate) fn date(&self, style: DateStyle, date: NaiveDate) -> String {
        self.format(style.pattern(), date, 0, 0)
    }

    /// A time of day; `hour` may be 24 for the end of a day.
    pub(crate) fn time(&self, hour: u32, minute: u32) -> String {
        let pattern = match self.hour_cycle {
            HourCycle::Twelve => PatternKey::Time12,
            HourCycle::TwentyFour => PatternKey::Time24,
        };
        self.format(pattern, NaiveDate::MIN, hour, minute)
    }

    /// Reads a time typed on either clock: "14:30", "14.30", "2:30 PM", or
    /// this language's day period such as "午後0:30". Returns the hour and
    /// minute.
    pub(crate) fn parse_time(&self, text: &str) -> Option<(u32, u32)> {
        let compact = |text: &str| {
            text.chars()
                .filter(|&ch| !ch.is_whitespace() && !direction_mark(ch))
                .flat_map(char::to_lowercase)
                .collect::<String>()
        };
        let text = compact(text);
        let mut periods = [
            (compact(&self.am), false),
            (compact(&self.pm), true),
            ("a.m.".to_owned(), false),
            ("p.m.".to_owned(), true),
            ("am".to_owned(), false),
            ("pm".to_owned(), true),
        ];
        // Longer markers first, so "a.m." is not read as "am" with stray dots.
        periods.sort_by_key(|(marker, _)| std::cmp::Reverse(marker.len()));
        let (clock, pm) = periods
            .iter()
            .filter(|(marker, _)| !marker.is_empty())
            .find_map(|(marker, pm)| {
                let at = text.find(marker.as_str())?;
                let clock = format!("{}{}", &text[..at], &text[at + marker.len()..]);
                Some((clock, Some(*pm)))
            })
            .unwrap_or((text, None));
        let clock = clock.trim_matches('.');
        let separated = clock.split_once([':', '.']);
        let (hour, minute) = separated.unwrap_or((clock, "0"));
        if pm.is_none() && separated.is_none() {
            return None;
        }
        let part = |value: &str| {
            let mut chars = value.chars();
            let first = decimal_digit(chars.next()?)?;
            match chars.next() {
                None => Some(first),
                Some(second) if chars.next().is_none() => Some(first * 10 + decimal_digit(second)?),
                _ => None,
            }
        };
        let (hour, minute) = (part(hour)?, part(minute)?);
        // A 12-hour clock may count from 0 ("午後0:05") or from 12 ("12:05 PM").
        let hour = match pm {
            Some(pm) if hour <= 12 => hour % 12 + if pm { 12 } else { 0 },
            Some(_) => return None,
            None => hour,
        };
        (hour < 24 && minute < 60).then_some((hour, minute))
    }

    /// Reads a typed date: in this language's order, as its short date
    /// writes it ("22.10.2026" in German, "10/22/2026" in English), year
    /// first as ISO 8601 has it ("2026-10-22"), or as the formats print it
    /// ("Thu, Oct 22, 2026"). Any separators work, and month names may be
    /// full, abbreviated or cut short ("sept"). Weekday names and the
    /// patterns' own words are skipped, so a weekday left over from an edit
    /// never contradicts the day. A date typed without its year is the one
    /// nearest `reference`, and a two-digit year falls within 80 years before
    /// and 20 years after it, as ICU reads them.
    pub(crate) fn parse_date(&self, text: &str, reference: NaiveDate) -> Option<NaiveDate> {
        // Names run together are split by trying each length, so a paste
        // much longer than any date stops here.
        if text.chars().count() > 64 {
            return None;
        }
        let words = self.date_words();
        let mut numbers = Vec::new();
        let (mut months, mut weekday_or_months) = (Vec::new(), Vec::new());
        for token in tokens(text) {
            match token {
                Token::Number(number) => numbers.push(number),
                Token::Word(word) => {
                    for meaning in words.read(&word)? {
                        match meaning {
                            WordMeaning::Month(month) => months.push(month),
                            WordMeaning::WeekdayOrMonth(month) => weekday_or_months.push(month),
                            WordMeaning::Filler => {}
                        }
                    }
                }
            }
        }
        // A word that names a weekday and a month too, as Spanish "mar." does
        // Tuesday and March, is the month only when nothing else can be.
        weekday_or_months.sort_unstable();
        weekday_or_months.dedup();
        let month_name = match (months.as_slice(), weekday_or_months.as_slice()) {
            ([month], _) => Some(*month),
            ([], [month]) if numbers.len() < 3 => Some(*month),
            ([], _) => None,
            _ => return None,
        };
        if numbers.iter().any(|number| number.digits > 4) {
            return None;
        }
        let order = self.numeric_order();
        let (year, month, day) = match (month_name, numbers.as_slice()) {
            (Some(month), [day]) => (None, month, *day),
            (Some(month), [first, second]) => {
                let looks_like_year = |number: &Number| number.digits > 2 || number.value > 31;
                let day_first = match (looks_like_year(first), looks_like_year(second)) {
                    (false, true) => true,
                    (true, false) => false,
                    (false, false) => self.day_before_year(),
                    (true, true) => return None,
                };
                if day_first {
                    (Some(*second), month, *first)
                } else {
                    (Some(*first), month, *second)
                }
            }
            (None, [first, second, third]) => {
                let order = first.date_order(order);
                let mut parts = (None, 0, Number::default());
                for (part, number) in order.into_iter().zip([*first, *second, *third]) {
                    match part {
                        DatePart::Year => parts.0 = Some(number),
                        DatePart::Month => parts.1 = numeric_month(number)?,
                        DatePart::Day => parts.2 = number,
                    }
                }
                parts
            }
            (None, [first, second]) => {
                if first.digits > 2 || second.digits > 2 {
                    return None;
                }
                let order = first.date_order(order);
                let day_first = order.iter().position(|part| *part == DatePart::Day)
                    < order.iter().position(|part| *part == DatePart::Month);
                let (day, month) = if day_first {
                    (*first, *second)
                } else {
                    (*second, *first)
                };
                (None, numeric_month(month)?, day)
            }
            _ => return None,
        };
        if day.digits > 2 {
            return None;
        }
        let day = day.value;
        match year {
            Some(Number {
                value, digits: 4, ..
            }) => NaiveDate::from_ymd_opt(value as i32, month, day).filter(|date| date.year() >= 1),
            Some(Number {
                value, digits: 2, ..
            }) => {
                // ICU: within 80 years before and 20 years after.
                let earliest = reference.year() - 80;
                let mut year = earliest - earliest.rem_euclid(100) + value as i32;
                if year < earliest {
                    year += 100;
                }
                NaiveDate::from_ymd_opt(year, month, day)
            }
            Some(_) => None,
            None => (-1..=1)
                .filter_map(|offset| NaiveDate::from_ymd_opt(reference.year() + offset, month, day))
                .min_by_key(|date| (*date - reference).num_days().abs()),
        }
    }

    /// The order of year, month and day in this language's numeric dates:
    /// its short date's, else its date's, else year first.
    fn numeric_order(&self) -> [DatePart; 3] {
        [PatternKey::ShortDate, PatternKey::Date]
            .into_iter()
            .find_map(|key| {
                let parts: Vec<_> = self.patterns[key as usize]
                    .0
                    .iter()
                    .filter_map(|field| match field {
                        Field::Year(_) => Some(DatePart::Year),
                        Field::Month(_) | Field::StandaloneMonth(_) => Some(DatePart::Month),
                        Field::Day(_) => Some(DatePart::Day),
                        _ => None,
                    })
                    .collect();
                <[DatePart; 3]>::try_from(parts).ok().filter(|parts| {
                    parts.contains(&DatePart::Year)
                        && parts.contains(&DatePart::Month)
                        && parts.contains(&DatePart::Day)
                })
            })
            .unwrap_or([DatePart::Year, DatePart::Month, DatePart::Day])
    }

    /// Whether a date written with its month's name puts the day before the
    /// year, as this language's date pattern does.
    fn day_before_year(&self) -> bool {
        let fields = &self.patterns[PatternKey::Date as usize].0;
        let day = fields
            .iter()
            .position(|field| matches!(field, Field::Day(_)));
        let year = fields
            .iter()
            .position(|field| matches!(field, Field::Year(_)));
        day.zip(year).is_none_or(|(day, year)| day < year)
    }

    /// The words a typed date may hold: month names, and the weekday names
    /// and pattern words that are skipped.
    fn date_words(&self) -> DateWords {
        let word = |name: &str| match tokens(name).as_slice() {
            [Token::Word(word)] => Some(word.clone()),
            _ => None,
        };
        let months = [
            &self.months,
            &self.abbreviated_months,
            &self.standalone_months,
        ]
        .into_iter()
        .flat_map(|names| names.iter().zip(1..))
        .filter_map(|(name, month)| Some((word(name)?, month)))
        .collect();
        // Every word of a weekday's name is skipped, as of Portuguese
        // "segunda-feira".
        let weekdays = self
            .weekdays
            .iter()
            .chain(&self.abbreviated_weekdays)
            .flat_map(|name| tokens(name))
            .filter_map(|token| match token {
                Token::Word(word) => Some(word),
                Token::Number(_) => None,
            })
            .collect();
        let literals = [
            PatternKey::ShortDayMonth,
            PatternKey::ShortDate,
            PatternKey::Date,
            PatternKey::WeekdayDate,
            PatternKey::WeekdayDayMonth,
            PatternKey::MonthYear,
        ]
        .into_iter()
        .flat_map(|key| &self.patterns[key as usize].0)
        .filter_map(|field| match field {
            Field::Literal(literal) => Some(tokens(literal)),
            _ => None,
        })
        .flatten()
        .filter_map(|token| match token {
            Token::Word(word) => Some(word),
            Token::Number(_) => None,
        })
        .collect();
        DateWords {
            months,
            weekdays,
            literals,
        }
    }

    /// A whole hour, as calendar time rulers label them.
    pub(crate) fn hour(&self, hour: u32) -> String {
        match self.hour_cycle {
            HourCycle::Twelve => self.format(PatternKey::Hour12, NaiveDate::MIN, hour, 0),
            HourCycle::TwentyFour => self.time(hour, 0),
        }
    }

    /// A day named another way, such as a weekday, at a time: "Sun at 08:00".
    pub(crate) fn day_at_time(&self, day: &str, time: &str) -> String {
        self.date_at_time.apply(day, time)
    }

    pub(crate) fn date_time(&self, style: DateStyle, value: NaiveDateTime) -> String {
        self.date_at_time.apply(
            &self.date(style, value.date()),
            &self.time(value.hour(), value.minute()),
        )
    }

    pub(crate) fn range(&self, start: &str, end: &str) -> String {
        self.range.apply(start, end)
    }

    /// Two dates of one span, leaving out the month and year they share.
    pub(crate) fn date_range(&self, start: NaiveDate, end: NaiveDate) -> String {
        let (start_pattern, end_pattern) = if start.year() != end.year() {
            (PatternKey::Date, PatternKey::Date)
        } else if start.month() != end.month() {
            (PatternKey::SameYearStart, PatternKey::SameYearEnd)
        } else {
            (PatternKey::SameMonthStart, PatternKey::SameMonthEnd)
        };
        self.range(
            &self.format(start_pattern, start, 0, 0),
            &self.format(end_pattern, end, 0, 0),
        )
    }

    pub(crate) fn yesterday(&self) -> &str {
        &self.yesterday
    }

    /// A weekday name, counting from Monday.
    /// A month's name on its own, or its abbreviation, such as on a date
    /// tile.
    pub(crate) fn month(&self, month0: u32, abbreviated: bool) -> &str {
        let names = if abbreviated {
            &self.abbreviated_months
        } else {
            &self.standalone_months
        };
        &names[month0 as usize % 12]
    }

    pub(crate) fn weekday(&self, days_from_monday: u32, abbreviated: bool) -> &str {
        let names = if abbreviated {
            &self.abbreviated_weekdays
        } else {
            &self.weekdays
        };
        &names[days_from_monday as usize % 7]
    }

    fn format(&self, key: PatternKey, date: NaiveDate, hour: u32, minute: u32) -> String {
        let push_number = |text: &mut String, value: i32, width: usize| {
            if self.digits == Digits::Latin {
                let _ = write!(text, "{value:0width$}");
            } else {
                text.push_str(&self.digits.localize(format!("{value:0width$}")));
            }
        };
        let mut text = String::new();
        for field in &self.patterns[key as usize].0 {
            match *field {
                Field::Literal(ref literal) => text.push_str(literal),
                Field::Year(2) => push_number(&mut text, date.year().rem_euclid(100), 2),
                Field::Year(width) => push_number(&mut text, date.year(), width),
                Field::Month(width) | Field::StandaloneMonth(width) if width <= 2 => {
                    push_number(&mut text, date.month() as i32, width)
                }
                Field::Month(3) | Field::StandaloneMonth(3) => {
                    text.push_str(&self.abbreviated_months[date.month0() as usize])
                }
                Field::Month(_) => text.push_str(&self.months[date.month0() as usize]),
                Field::StandaloneMonth(_) => {
                    text.push_str(&self.standalone_months[date.month0() as usize])
                }
                Field::Day(width) => push_number(&mut text, date.day() as i32, width),
                Field::Weekday(width) => {
                    text.push_str(self.weekday(date.weekday().num_days_from_monday(), width <= 3))
                }
                Field::DayPeriod => text.push_str(if hour % 24 < 12 { &self.am } else { &self.pm }),
                Field::Hour(clock, width) => {
                    let value = match clock {
                        Clock::OneToTwelve if hour.is_multiple_of(12) => 12,
                        Clock::OneToTwelve | Clock::ZeroToEleven => hour % 12,
                        Clock::ZeroToTwentyThree => hour,
                        Clock::OneToTwentyFour if hour == 0 => 24,
                        Clock::OneToTwentyFour => hour,
                    };
                    push_number(&mut text, value as i32, width)
                }
                Field::Minute(width) => push_number(&mut text, minute as i32, width),
            }
        }
        text
    }
}

/// A run of digits in typed text, with how many digits it has and their
/// script's zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Number {
    value: u32,
    digits: usize,
    zero: char,
}

impl Number {
    /// Takes the number `chars` goes on with.
    fn read(chars: &mut Peekable<impl Iterator<Item = char>>) -> Option<Self> {
        let mut number = Self {
            zero: chars.peek().copied().and_then(zero_of)?,
            ..Self::default()
        };
        while let Some(digit) = chars.peek().copied().and_then(decimal_digit) {
            chars.next();
            number.value = number.value.saturating_mul(10).saturating_add(digit);
            number.digits += 1;
        }
        Some(number)
    }

    /// The order of a numeric date that starts with this number. Four
    /// digits are a year, as ISO 8601 and East Asian dates put it. Arabic
    /// and Urdu put the day first, so a date in their digits does too, in
    /// whatever language it is read. Any other follows `language`.
    fn date_order(self, language: [DatePart; 3]) -> [DatePart; 3] {
        if self.digits == 4 {
            [DatePart::Year, DatePart::Month, DatePart::Day]
        } else if matches!(self.zero, '٠' | '۰') {
            [DatePart::Day, DatePart::Month, DatePart::Year]
        } else {
            language
        }
    }
}

/// A run of digits, or of letters, in typed text. Anything else only
/// separates them.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Number(Number),
    /// Lowercased, see `fold`.
    Word(String),
}

fn tokens(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if let Some(number) = Number::read(&mut chars) {
            tokens.push(Token::Number(number));
        } else if ch.is_alphabetic() {
            let mut word = String::new();
            while let Some(&ch) = chars.peek().filter(|ch| ch.is_alphabetic()) {
                chars.next();
                word.extend(ch.to_lowercase());
            }
            tokens.push(Token::Word(fold(&word)));
        } else {
            chars.next();
        }
    }
    tokens
}

/// The zero of the digits `ch` belongs to. A date or time may be typed with
/// a different keyboard than the UI uses.
fn zero_of(ch: char) -> Option<char> {
    match ch {
        '0'..='9' => Some('0'),
        '٠'..='٩' => Some('٠'),
        '۰'..='۹' => Some('۰'),
        '０'..='９' => Some('０'),
        _ => None,
    }
}

/// The value of a digit of any script.
pub(crate) fn decimal_digit(ch: char) -> Option<u32> {
    zero_of(ch).map(|zero| ch as u32 - zero as u32)
}

/// CLDR may put direction marks beside the separators in a date or time.
fn direction_mark(ch: char) -> bool {
    matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}')
}

/// Matches lowercased words whatever the dotted and dotless i that Turkish
/// keeps apart: "EKİM" lowercases to "eki̇m" with a combining dot, and
/// "KASIM" to "kasim" for "kasım".
fn fold(word: &str) -> String {
    word.chars()
        .filter(|&ch| ch != '\u{307}')
        .map(|ch| if ch == 'ı' { 'i' } else { ch })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DatePart {
    Year,
    Month,
    Day,
}

fn numeric_month(number: Number) -> Option<u32> {
    (number.digits <= 2 && (1..=12).contains(&number.value)).then_some(number.value)
}

/// The words a typed date may hold, folded as `tokens` folds them.
struct DateWords {
    /// Month names in every form, with the month each names.
    months: Vec<(String, u32)>,
    weekdays: Vec<String>,
    /// The date patterns' own words, such as Spanish "de" or Russian "г".
    literals: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WordMeaning {
    Month(u32),
    /// A weekday's name that also names this month, or begins its name.
    WeekdayOrMonth(u32),
    /// A weekday's name or a pattern's own word, which is skipped.
    Filler,
}

impl DateWords {
    /// What `word` means: one name, or names run together as scripts
    /// without spaces write them ("日周四"). None for a word no date holds.
    fn read(&self, word: &str) -> Option<Vec<WordMeaning>> {
        match self.meaning(word, true) {
            Some(meaning) => Some(vec![meaning]),
            None => self.split(word),
        }
    }

    /// `word` as one name. A word of three letters or more may also begin
    /// one ("sept", "thurs"), unless it is a name of its own.
    fn meaning(&self, word: &str, beginning: bool) -> Option<WordMeaning> {
        let beginning = beginning && word.chars().count() >= 3;
        let matching = |exact: bool| {
            let mut months: Vec<u32> = self
                .months
                .iter()
                .filter(|(name, _)| {
                    if exact {
                        name == word
                    } else {
                        name.starts_with(word)
                    }
                })
                .map(|(_, month)| *month)
                .collect();
            months.sort_unstable();
            months.dedup();
            months
        };
        let mut months = matching(true);
        if months.is_empty() && beginning {
            months = matching(false);
        }
        let weekday = self
            .weekdays
            .iter()
            .any(|name| name == word || (beginning && name.starts_with(word)));
        let filler = weekday || self.literals.iter().any(|literal| literal == word);
        match (months.as_slice(), filler) {
            ([month], false) => Some(WordMeaning::Month(*month)),
            ([month], true) => Some(WordMeaning::WeekdayOrMonth(*month)),
            (_, true) => Some(WordMeaning::Filler),
            (_, false) => None,
        }
    }

    /// `word` as whole names run together, trying the longest name first.
    fn split(&self, word: &str) -> Option<Vec<WordMeaning>> {
        if word.is_empty() {
            return Some(Vec::new());
        }
        word.char_indices()
            .map(|(at, ch)| at + ch.len_utf8())
            .rev()
            .find_map(|end| {
                let meaning = self.meaning(&word[..end], false)?;
                let mut rest = self.split(&word[end..])?;
                rest.insert(0, meaning);
                Some(rest)
            })
    }
}

/// The date and time fields write and read the UI language's dates and the
/// user's clock.
impl crate::date_fields::FieldText for DateFormats {
    fn calendar_number(&self, value: i32) -> String {
        self.digits.localize(value.to_string())
    }

    fn date(&self, date: NaiveDate) -> String {
        DateFormats::date(self, DateStyle::WeekdayMedium, date)
    }

    fn parse_date(&self, text: &str, reference: NaiveDate) -> Option<NaiveDate> {
        DateFormats::parse_date(self, text, reference)
    }

    fn month_title(&self, month: NaiveDate) -> String {
        DateFormats::date(self, DateStyle::MonthYear, month)
    }

    fn month_name(&self, month0: u32) -> String {
        self.month(month0, true).to_owned()
    }

    fn time(&self, minutes: u32) -> String {
        DateFormats::time(self, minutes / 60, minutes % 60)
    }

    fn parse_time(&self, text: &str) -> Option<u32> {
        DateFormats::parse_time(self, text).map(|(hour, minute)| hour * 60 + minute)
    }

    fn first_weekday(&self) -> Weekday {
        self.first_weekday
    }
}

thread_local! {
    // The UI thread formats every date, so each thread keeps its own formats
    // and tests running in parallel threads stay independent.
    static CURRENT: RefCell<Rc<DateFormats>> =
        RefCell::new(Rc::new(DateFormats::english(HourCycle::TwentyFour)));
}

/// The formats for the current language and time format.
pub(crate) fn current() -> Rc<DateFormats> {
    CURRENT.with(|current| Rc::clone(&current.borrow()))
}

/// Loads the formats after the language, the time format or the first day of
/// the week changed. When they differ, the window rebuilds its date text on
/// the next event-loop turn, outside whatever state the caller is holding.
pub(crate) fn reload(app: &AppWindow) {
    let preference = TimeFormat::parse(&app.get_time_format()).unwrap_or_default();
    let locale = time_locale();
    let regional_weekday = regional_first_weekday(locale.as_deref());
    let first_weekday = match FirstWeekday::parse(&app.get_first_weekday()).unwrap_or_default() {
        FirstWeekday::Automatic => regional_weekday,
        FirstWeekday::Monday => Weekday::Mon,
        FirstWeekday::Sunday => Weekday::Sun,
        FirstWeekday::Saturday => Weekday::Sat,
    };
    let formats = DateFormats::load(&app.global::<I18n>(), HourCycle::for_preference(preference))
        .with_digits(crate::number_format::date_digits())
        .with_first_weekday(first_weekday);
    app.set_time_format_sample(formats.time(13, 30).into());
    app.set_regional_first_weekday(
        formats
            .weekday(regional_weekday.num_days_from_monday(), false)
            .into(),
    );
    crate::auto_replies::words_changed();
    let changed = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let changed = **current != formats;
        if changed {
            *current = Rc::new(formats);
        }
        changed
    });
    if changed {
        let app = app.as_weak();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(app) = app.upgrade() {
                crate::date_fields_ui::formats_changed(&app, &*current());
                app.invoke_date_formats_changed();
            }
        });
    }
}

/// Regions whose preferred clock is 12-hour, from CLDR 48 `timeData`.
const TWELVE_HOUR_REGIONS: [&str; 105] = [
    "419", "AE", "AG", "AL", "AR", "AS", "AU", "BB", "BD", "BH", "BM", "BN", "BO", "BS", "BT",
    "CA", "CL", "CO", "CR", "CU", "CY", "DJ", "DM", "DO", "DZ", "EC", "EG", "EH", "ER", "ET", "FJ",
    "FM", "GD", "GH", "GM", "GR", "GT", "GU", "GY", "HK", "HN", "IN", "IQ", "JM", "JO", "KH", "KI",
    "KN", "KP", "KR", "KW", "KY", "LB", "LC", "LR", "LS", "LY", "MH", "MO", "MP", "MR", "MW", "MX",
    "MY", "NA", "NI", "NZ", "OM", "PA", "PE", "PG", "PH", "PK", "PR", "PS", "PW", "PY", "QA", "SA",
    "SB", "SD", "SG", "SL", "SO", "SS", "SV", "SY", "SZ", "TC", "TD", "TN", "TO", "TT", "TW", "UM",
    "US", "UY", "VC", "VE", "VG", "VI", "VU", "WS", "YE", "ZM",
];

/// Language and region pairs that differ from their region's clock.
const TWELVE_HOUR_LOCALES: [(&str, &str); 2] = [("ar", "001"), ("en", "001")];
const TWENTY_FOUR_HOUR_LOCALES: [(&str, &str); 2] = [("fr", "CA"), ("ku", "SY")];

/// Languages whose likely region prefers a 12-hour clock, for locales that
/// name no region (CLDR 48 `likelySubtags`).
const TWELVE_HOUR_LANGUAGES: [&str; 51] = [
    "aa", "ak", "am", "ar", "as", "ay", "bi", "bn", "ch", "cr", "dz", "ee", "el", "en", "fj", "gn",
    "gu", "hi", "ho", "hz", "ik", "iu", "kj", "km", "kn", "ko", "ks", "mh", "mi", "ml", "mr", "ms",
    "ng", "nv", "ny", "oj", "om", "or", "pa", "qu", "sa", "sd", "sm", "so", "sq", "ta", "te", "ti",
    "tl", "to", "ur",
];

/// The clock a locale such as `en_US.UTF-8` or `zh-Hans-TW` prefers.
fn regional_hour_cycle(locale: Option<&str>) -> HourCycle {
    let (language, region) = language_and_region(locale);
    let twelve = match region.as_deref() {
        Some(region) => {
            let locale = (language.as_str(), region);
            if TWELVE_HOUR_LOCALES.contains(&locale) {
                true
            } else if TWENTY_FOUR_HOUR_LOCALES.contains(&locale) {
                false
            } else {
                TWELVE_HOUR_REGIONS.binary_search(&region).is_ok()
            }
        }
        None => TWELVE_HOUR_LANGUAGES
            .binary_search(&language.as_str())
            .is_ok(),
    };
    if twelve {
        HourCycle::Twelve
    } else {
        HourCycle::TwentyFour
    }
}

/// Regions whose weeks start on Sunday, from CLDR 48 `weekData`. The others
/// start them on Monday, but for those below.
const SUNDAY_REGIONS: [&str; 56] = [
    "AG", "AS", "BD", "BR", "BS", "BT", "BW", "BZ", "CA", "CO", "DM", "DO", "ET", "GT", "GU", "HK",
    "HN", "ID", "IL", "IN", "IS", "JM", "JP", "KE", "KH", "KR", "LA", "MH", "MM", "MO", "MT", "MX",
    "MZ", "NI", "NP", "PA", "PE", "PH", "PK", "PR", "PT", "PY", "SA", "SG", "SV", "TH", "TT", "TW",
    "UM", "US", "VE", "VI", "WS", "YE", "ZA", "ZW",
];

/// Regions whose weeks start on Saturday.
const SATURDAY_REGIONS: [&str; 14] = [
    "AF", "BH", "DJ", "DZ", "EG", "IQ", "IR", "JO", "KW", "LY", "OM", "QA", "SD", "SY",
];

/// Regions whose weeks start on Friday.
const FRIDAY_REGIONS: [&str; 1] = ["MV"];

/// Languages whose likely region starts weeks on Sunday, for locales that
/// name no region (CLDR 48 `likelySubtags`).
const SUNDAY_LANGUAGES: [&str; 61] = [
    "aa", "af", "am", "as", "bn", "ch", "cr", "dz", "en", "gn", "gu", "he", "hi", "id", "ik", "in",
    "is", "iu", "iw", "ja", "jv", "jw", "ki", "km", "kn", "ko", "ks", "lo", "mh", "ml", "mr", "mt",
    "my", "nd", "ne", "nr", "nv", "oj", "om", "or", "pa", "pt", "qu", "sa", "sd", "sm", "sn", "ss",
    "st", "su", "ta", "te", "th", "ti", "tl", "tn", "ts", "ur", "ve", "xh", "zu",
];

/// Languages whose likely region starts weeks on Saturday.
const SATURDAY_LANGUAGES: [&str; 4] = ["ae", "ar", "fa", "ps"];

/// Languages whose likely region starts weeks on Friday.
const FRIDAY_LANGUAGES: [&str; 1] = ["dv"];

/// The day weeks start on where a locale such as `en_US.UTF-8` is used.
fn regional_first_weekday(locale: Option<&str>) -> Weekday {
    let (language, region) = language_and_region(locale);
    let (key, days) = match region.as_deref() {
        Some(region) => (
            region,
            [
                (&SUNDAY_REGIONS[..], Weekday::Sun),
                (&SATURDAY_REGIONS[..], Weekday::Sat),
                (&FRIDAY_REGIONS[..], Weekday::Fri),
            ],
        ),
        None => (
            language.as_str(),
            [
                (&SUNDAY_LANGUAGES[..], Weekday::Sun),
                (&SATURDAY_LANGUAGES[..], Weekday::Sat),
                (&FRIDAY_LANGUAGES[..], Weekday::Fri),
            ],
        ),
    };
    days.into_iter()
        .find(|(codes, _)| codes.binary_search(&key).is_ok())
        .map_or(Weekday::Mon, |(_, day)| day)
}

/// The clock and first day of the week follow the system's time locale.
fn time_locale() -> Option<String> {
    crate::ui_language::regional_locale("LC_TIME").or_else(crate::platform::system_language)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MonthForm {
    /// Abbreviated, as used inside a date.
    Abbreviated,
    /// Full, as used inside a date; some languages inflect it there.
    Wide,
    /// Full, on its own as in a month heading.
    Standalone,
}

impl MonthForm {
    fn key(self) -> &'static str {
        match self {
            Self::Abbreviated => "abbreviated",
            Self::Wide => "wide",
            Self::Standalone => "standalone",
        }
    }
}

/// The patterns translators provide; the discriminant indexes
/// `DateFormats::patterns`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PatternKey {
    ShortDayMonth,
    ShortDate,
    Date,
    WeekdayDate,
    WeekdayDayMonth,
    MonthYear,
    SameMonthStart,
    SameMonthEnd,
    SameYearStart,
    SameYearEnd,
    Time24,
    Time12,
    Hour12,
}

impl PatternKey {
    const ALL: [Self; 13] = [
        Self::ShortDayMonth,
        Self::ShortDate,
        Self::Date,
        Self::WeekdayDate,
        Self::WeekdayDayMonth,
        Self::MonthYear,
        Self::SameMonthStart,
        Self::SameMonthEnd,
        Self::SameYearStart,
        Self::SameYearEnd,
        Self::Time24,
        Self::Time12,
        Self::Hour12,
    ];

    /// The key `I18n.date-pattern` looks up.
    fn key(self) -> &'static str {
        match self {
            Self::ShortDayMonth => "short-day-month",
            Self::ShortDate => "short-date",
            Self::Date => "date",
            Self::WeekdayDate => "weekday-date",
            Self::WeekdayDayMonth => "weekday-day-month",
            Self::MonthYear => "month-year",
            Self::SameMonthStart => "same-month-start",
            Self::SameMonthEnd => "same-month-end",
            Self::SameYearStart => "same-year-start",
            Self::SameYearEnd => "same-year-end",
            Self::Time24 => "time-24",
            Self::Time12 => "time-12",
            Self::Hour12 => "hour-12",
        }
    }

    /// The source pattern, matching the message id in `ui/app.slint`.
    pub(crate) fn english(self) -> &'static str {
        match self {
            Self::ShortDayMonth => "MMM d",
            Self::ShortDate => "MMM d, y",
            Self::Date => "MMM d, y",
            Self::WeekdayDate => "EEE, MMM d, y",
            Self::WeekdayDayMonth => "EEEE, MMMM d",
            Self::MonthYear => "LLLL y",
            Self::SameMonthStart => "MMMM d",
            Self::SameMonthEnd => "d, y",
            Self::SameYearStart => "MMM d",
            Self::SameYearEnd => "MMM d, y",
            Self::Time24 => "HH:mm",
            Self::Time12 => "h:mm a",
            Self::Hour12 => "h a",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JoinKey {
    Range,
    DateAtTime,
}

impl JoinKey {
    pub(crate) fn english(self) -> &'static str {
        match self {
            Self::Range => "{0} – {1}",
            Self::DateAtTime => "{0} at {1}",
        }
    }
}

/// Where the formats get their wording.
pub(crate) trait Vocabulary {
    fn month(&self, form: MonthForm, month: u32) -> String;
    fn weekday(&self, abbreviated: bool, days_from_monday: u32) -> String;
    fn day_period(&self, pm: bool) -> String;
    fn yesterday(&self) -> String;
    fn pattern(&self, key: PatternKey) -> String;
    /// The template with `{0}` and `{1}` marking its two parts.
    fn join(&self, key: JoinKey) -> String;
}

struct Catalog<'a>(&'a I18n<'a>);

impl Vocabulary for Catalog<'_> {
    fn month(&self, form: MonthForm, month: u32) -> String {
        self.0
            .invoke_date_month(month as i32, form.key().into())
            .into()
    }

    fn weekday(&self, abbreviated: bool, days_from_monday: u32) -> String {
        self.0
            .invoke_date_weekday(days_from_monday as i32, abbreviated)
            .into()
    }

    fn day_period(&self, pm: bool) -> String {
        self.0.invoke_date_day_period(pm).into()
    }

    fn yesterday(&self) -> String {
        self.0.invoke_date_yesterday().into()
    }

    fn pattern(&self, key: PatternKey) -> String {
        self.0.invoke_date_pattern(key.key().into()).into()
    }

    fn join(&self, key: JoinKey) -> String {
        let (first, second) = ("{0}".into(), "{1}".into());
        match key {
            JoinKey::Range => self.0.invoke_date_range(first, second),
            JoinKey::DateAtTime => self.0.invoke_date_at_time(first, second),
        }
        .into()
    }
}

/// The source phrases of `ui/app.slint`, as a language without a
/// translation shows them.
pub(crate) struct English;

impl Vocabulary for English {
    fn month(&self, form: MonthForm, month: u32) -> String {
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let name = MONTHS[(month as usize - 1) % 12];
        match form {
            MonthForm::Abbreviated => name[..3].to_owned(),
            MonthForm::Wide | MonthForm::Standalone => name.to_owned(),
        }
    }

    fn weekday(&self, abbreviated: bool, days_from_monday: u32) -> String {
        const WEEKDAYS: [&str; 7] = [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ];
        let name = WEEKDAYS[days_from_monday as usize % 7];
        if abbreviated {
            name[..3].to_owned()
        } else {
            name.to_owned()
        }
    }

    fn day_period(&self, pm: bool) -> String {
        if pm { "PM" } else { "AM" }.to_owned()
    }

    fn yesterday(&self) -> String {
        "Yesterday".to_owned()
    }

    fn pattern(&self, key: PatternKey) -> String {
        key.english().to_owned()
    }

    fn join(&self, key: JoinKey) -> String {
        key.english().to_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    /// `h`: 1–12.
    OneToTwelve,
    /// `K`: 0–11.
    ZeroToEleven,
    /// `H`: 0–23, and 24 for the end of a day.
    ZeroToTwentyThree,
    /// `k`: 1–24.
    OneToTwentyFour,
}

/// A CLDR date field, carrying its symbol count.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Field {
    Literal(String),
    Year(usize),
    /// `M`: numeric up to two symbols, then abbreviated and full names.
    Month(usize),
    /// `L`: as `M`, with the full name in its standalone form.
    StandaloneMonth(usize),
    Day(usize),
    /// `E` or `c`: abbreviated up to three symbols, then the full name.
    Weekday(usize),
    DayPeriod,
    Hour(Clock, usize),
    Minute(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Pattern(Vec<Field>);

impl Pattern {
    /// Parses CLDR pattern syntax. Text in single quotes is literal, `''` is
    /// an apostrophe, and other ASCII letters are reserved, so a symbol the
    /// formats don't support is an error rather than silently literal.
    fn parse(source: &str) -> Result<Self, char> {
        let mut fields = Vec::new();
        let mut literal = String::new();
        let mut chars = source.chars().peekable();
        while let Some(symbol) = chars.next() {
            if symbol == '\'' {
                if chars.next_if_eq(&'\'').is_some() {
                    literal.push('\'');
                    continue;
                }
                loop {
                    match chars.next() {
                        Some('\'') if chars.next_if_eq(&'\'').is_some() => literal.push('\''),
                        Some('\'') | None => break,
                        Some(quoted) => literal.push(quoted),
                    }
                }
                continue;
            }
            if !symbol.is_ascii_alphabetic() {
                literal.push(symbol);
                continue;
            }
            let mut width = 1;
            while chars.next_if_eq(&symbol).is_some() {
                width += 1;
            }
            let field = match symbol {
                'y' => Field::Year(width),
                'M' => Field::Month(width),
                'L' => Field::StandaloneMonth(width),
                'd' if width <= 2 => Field::Day(width),
                'E' => Field::Weekday(width),
                'c' if width >= 3 => Field::Weekday(width),
                'a' => Field::DayPeriod,
                'h' if width <= 2 => Field::Hour(Clock::OneToTwelve, width),
                'K' if width <= 2 => Field::Hour(Clock::ZeroToEleven, width),
                'H' if width <= 2 => Field::Hour(Clock::ZeroToTwentyThree, width),
                'k' if width <= 2 => Field::Hour(Clock::OneToTwentyFour, width),
                'm' if width <= 2 => Field::Minute(width),
                _ => return Err(symbol),
            };
            if !literal.is_empty() {
                fields.push(Field::Literal(std::mem::take(&mut literal)));
            }
            fields.push(field);
        }
        if !literal.is_empty() {
            fields.push(Field::Literal(literal));
        }
        Ok(Self(fields))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JoinPart {
    Text(String),
    First,
    Second,
}

/// A translated template joining two formatted parts in either order.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Join(Vec<JoinPart>);

impl Join {
    /// Accepts a template with exactly one `{0}` and one `{1}`.
    fn parse(template: &str) -> Option<Self> {
        if template.matches("{0}").count() != 1 || template.matches("{1}").count() != 1 {
            return None;
        }
        let mut parts = Vec::new();
        let mut rest = template;
        while let Some(index) = rest.find("{0}").into_iter().chain(rest.find("{1}")).min() {
            if index > 0 {
                parts.push(JoinPart::Text(rest[..index].to_owned()));
            }
            parts.push(if rest[index..].starts_with("{0}") {
                JoinPart::First
            } else {
                JoinPart::Second
            });
            rest = &rest[index + 3..];
        }
        if !rest.is_empty() {
            parts.push(JoinPart::Text(rest.to_owned()));
        }
        Some(Self(parts))
    }

    /// As in any translated text, a part keeps its own order where it is
    /// written the other way around, such as "9:00 AM" in a language that
    /// reads from right to left.
    fn apply(&self, first: &str, second: &str) -> String {
        self.0
            .iter()
            .map(|part| match part {
                JoinPart::Text(text) => Cow::Borrowed(text.as_str()),
                JoinPart::First => isolate(first),
                JoinPart::Second => isolate(second),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    /// Vocabulary a translation could supply; anything unset stays English.
    #[derive(Default)]
    struct Translation {
        patterns: &'static [(PatternKey, &'static str)],
        months: Option<[&'static str; 12]>,
        abbreviated_months: Option<[&'static str; 12]>,
        standalone_months: Option<[&'static str; 12]>,
        weekdays: Option<[&'static str; 7]>,
        abbreviated_weekdays: Option<[&'static str; 7]>,
        day_periods: Option<(&'static str, &'static str)>,
        joins: Option<(&'static str, &'static str)>,
    }

    impl Vocabulary for Translation {
        fn month(&self, form: MonthForm, month: u32) -> String {
            let names = match form {
                MonthForm::Wide => self.months,
                MonthForm::Abbreviated => self.abbreviated_months,
                MonthForm::Standalone => self.standalone_months,
            };
            match names {
                Some(names) => names[month as usize - 1].to_owned(),
                None => English.month(form, month),
            }
        }

        fn weekday(&self, abbreviated: bool, days_from_monday: u32) -> String {
            let names = if abbreviated {
                self.abbreviated_weekdays
            } else {
                self.weekdays
            };
            match names {
                Some(names) => names[days_from_monday as usize].to_owned(),
                None => English.weekday(abbreviated, days_from_monday),
            }
        }

        fn day_period(&self, pm: bool) -> String {
            match self.day_periods {
                Some((am, pm_text)) => if pm { pm_text } else { am }.to_owned(),
                None => English.day_period(pm),
            }
        }

        fn yesterday(&self) -> String {
            English.yesterday()
        }

        fn pattern(&self, key: PatternKey) -> String {
            self.patterns
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map_or(key.english(), |(_, pattern)| pattern)
                .to_owned()
        }

        fn join(&self, key: JoinKey) -> String {
            match (key, self.joins) {
                (JoinKey::Range, Some((range, _))) => range.to_owned(),
                (JoinKey::DateAtTime, Some((_, date_at_time))) => date_at_time.to_owned(),
                _ => English.join(key),
            }
        }
    }

    const RUSSIAN_MONTHS: [&str; 12] = [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ];

    #[test]
    fn pattern_keys_index_the_parsed_patterns() {
        for (index, key) in PatternKey::ALL.into_iter().enumerate() {
            assert_eq!(key as usize, index);
        }
    }

    #[test]
    fn english_dates_follow_the_source_patterns() {
        let formats = DateFormats::english(HourCycle::TwentyFour);
        let day = date(2026, 10, 22);

        assert_eq!(formats.date(DateStyle::ShortDayMonth, day), "Oct 22");
        assert_eq!(formats.date(DateStyle::Short, day), "Oct 22, 2026");
        assert_eq!(
            formats.date(DateStyle::WeekdayMedium, day),
            "Thu, Oct 22, 2026"
        );
        assert_eq!(
            formats.date(DateStyle::WeekdayDayMonth, day),
            "Thursday, October 22"
        );
        assert_eq!(formats.date(DateStyle::MonthYear, day), "October 2026");
        assert_eq!(
            formats.date_time(DateStyle::WeekdayMedium, day.and_hms_opt(9, 5, 0).unwrap()),
            "Thu, Oct 22, 2026 at 09:05"
        );
    }

    #[test]
    fn translations_reorder_fields_and_inflect_month_names() {
        let chinese = DateFormats::from_vocabulary(
            &Translation {
                patterns: &[
                    (PatternKey::ShortDate, "y/M/d"),
                    (PatternKey::Date, "y年M月d日"),
                    (PatternKey::Time12, "ah:mm"),
                ],
                day_periods: Some(("上午", "下午")),
                ..Default::default()
            },
            HourCycle::Twelve,
        );
        assert_eq!(
            chinese.date(DateStyle::Short, date(2026, 10, 22)),
            "2026/10/22"
        );
        assert_eq!(
            chinese.date(DateStyle::Medium, date(2026, 10, 22)),
            "2026年10月22日"
        );
        assert_eq!(chinese.time(15, 4), "下午3:04");

        let russian = DateFormats::from_vocabulary(
            &Translation {
                patterns: &[
                    (PatternKey::Date, "d MMMM y 'г'."),
                    (PatternKey::ShortDate, "dd.MM.yy"),
                ],
                months: Some(RUSSIAN_MONTHS),
                joins: Some(("{0} – {1}", "{1}, {0}")),
                ..Default::default()
            },
            HourCycle::TwentyFour,
        );
        assert_eq!(
            russian.date(DateStyle::Medium, date(2026, 5, 2)),
            "2 мая 2026 г."
        );
        assert_eq!(russian.date(DateStyle::Short, date(2006, 5, 2)), "02.05.06");
        assert_eq!(
            russian.date_time(
                DateStyle::Medium,
                date(2026, 5, 2).and_hms_opt(7, 0, 0).unwrap()
            ),
            "07:00, 2 мая 2026 г."
        );
    }

    #[test]
    fn hour_cycles_cover_midnight_noon_and_the_end_of_a_day() {
        let twelve = DateFormats::english(HourCycle::Twelve);
        let twenty_four = DateFormats::english(HourCycle::TwentyFour);

        assert_eq!(twelve.time(0, 5), "12:05 AM");
        assert_eq!(twelve.time(12, 0), "12:00 PM");
        assert_eq!(twelve.time(13, 30), "1:30 PM");
        assert_eq!(twelve.time(24, 0), "12:00 AM");
        assert_eq!(twelve.hour(8), "8 AM");
        assert_eq!(twenty_four.time(9, 5), "09:05");
        assert_eq!(twenty_four.time(24, 0), "24:00");
        assert_eq!(twenty_four.hour(8), "08:00");
    }

    #[test]
    fn arabic_dates_and_times_round_trip_with_either_keyboard() {
        use crate::date_fields::FieldText as _;
        let vocabulary = Translation {
            patterns: &[
                (PatternKey::ShortDate, "d\u{200f}/M\u{200f}/y"),
                (PatternKey::Time12, "h:mm a"),
                (PatternKey::Time24, "HH:mm"),
            ],
            day_periods: Some(("ص", "م")),
            ..Default::default()
        };
        let day = date(2026, 12, 24);
        for (locale, short, clock, grid) in [
            ("ar-MA", "24\u{200f}/12\u{200f}/2026", "14:05", "24"),
            ("ar-EG", "٢٤\u{200f}/١٢\u{200f}/٢٠٢٦", "٢:٠٥ م", "٢٤"),
        ] {
            let (_, digits) = crate::number_format::notification_digits("ar", locale);
            let formats =
                DateFormats::from_vocabulary(&vocabulary, regional_hour_cycle(Some(locale)))
                    .with_digits(digits);
            assert_eq!(formats.calendar_number(day.day() as i32), grid);
            assert_eq!(
                formats.calendar_number(day.year()),
                short.split('/').next_back().unwrap()
            );
            assert_eq!(formats.date(DateStyle::Short, day), short);
            assert_eq!(formats.time(14, 5), clock);
            for input in [short, "24/12/2026", "٢٤/١٢/٢٠٢٦", "۲۰۲۶-۱۲-۲۴"] {
                assert_eq!(formats.parse_date(input, day), Some(day), "{input}");
            }
            assert_eq!(formats.parse_date("٣١/٠٢/٢٠٢٦", day), None);
            for hour in 0..24 {
                let time = formats.time(hour, 5);
                assert_eq!(formats.parse_time(&time), Some((hour, 5)), "{time}");
            }
            for input in ["14:05", "٢:٠٥ م", "١٤\u{200f}:٠٥", "۱۴:۰۵", "１４:０５"]
            {
                assert_eq!(formats.parse_time(input), Some((14, 5)), "{input}");
            }
            for input in ["٢٤:٠٠", "١:٦٠", "١٢٣:٤٥", "١:٠٥٠", "١٣ م", "١:"] {
                assert_eq!(formats.parse_time(input), None, "{input}");
            }
        }
        // The digits tell the order where the language writes another one.
        let english = DateFormats::english(HourCycle::Twelve);
        for (input, expected) in [
            ("5/1/2027", date(2027, 5, 1)),
            ("٥/١/٢٠٢٧", date(2027, 1, 5)),
            ("۵/۱/۲۰۲۷", date(2027, 1, 5)),
            ("٢٤/١٢", day),
            ("٢٠٢٧/٥/١", date(2027, 5, 1)),
        ] {
            assert_eq!(english.parse_date(input, day), Some(expected), "{input}");
        }
    }

    #[test]
    fn typed_times_are_read_on_either_clock() {
        let english = DateFormats::english(HourCycle::Twelve);
        for (text, expected) in [
            ("14:30", Some((14, 30))),
            ("9:05", Some((9, 5))),
            ("2:30 PM", Some((14, 30))),
            ("2:30pm", Some((14, 30))),
            ("12:15 a.m.", Some((0, 15))),
            ("12 PM", Some((12, 0))),
            ("2 pm", Some((14, 0))),
            ("2:30 pm.", Some((14, 30))),
            ("14.30", Some((14, 30))),
            ("14", None),
            ("13:00 PM", None),
            ("24:00", None),
            ("9:60", None),
            ("noon", None),
            ("", None),
        ] {
            assert_eq!(english.parse_time(text), expected, "{text:?}");
        }

        let chinese = DateFormats::from_vocabulary(
            &Translation {
                day_periods: Some(("上午", "下午")),
                ..Default::default()
            },
            HourCycle::Twelve,
        );
        assert_eq!(chinese.parse_time("下午2:30"), Some((14, 30)));
        assert_eq!(chinese.parse_time("下午0:05"), Some((12, 5)));
        assert_eq!(chinese.parse_time("上午0:05"), Some((0, 5)));
        assert_eq!(chinese.parse_time(&chinese.time(9, 30)), Some((9, 30)));
        let spanish = DateFormats::from_vocabulary(
            &Translation {
                day_periods: Some(("a. m.", "p. m.")),
                ..Default::default()
            },
            HourCycle::Twelve,
        );
        assert_eq!(spanish.parse_time("2:30 p. m."), Some((14, 30)));
        assert_eq!(spanish.parse_time(&spanish.time(23, 59)), Some((23, 59)));
    }

    #[test]
    fn date_ranges_leave_out_the_shared_month_and_year() {
        let formats = DateFormats::english(HourCycle::TwentyFour);

        assert_eq!(
            formats.date_range(date(2026, 10, 19), date(2026, 10, 25)),
            "October 19 – 25, 2026"
        );
        assert_eq!(
            formats.date_range(date(2026, 10, 26), date(2026, 11, 1)),
            "Oct 26 – Nov 1, 2026"
        );
        assert_eq!(
            formats.date_range(date(2026, 12, 28), date(2027, 1, 3)),
            "Dec 28, 2026 – Jan 3, 2027"
        );
    }

    #[test]
    fn typed_dates_follow_the_language_order_or_iso() {
        let english = DateFormats::english(HourCycle::TwentyFour);
        let reference = date(2026, 6, 15);
        let october = Some(date(2026, 10, 22));
        for (text, expected) in [
            ("Thu, Oct 22, 2026", october),
            ("Oct 22, 2026", october),
            ("october 22 2026", october),
            ("22 Oct 2026", october),
            ("THURSDAY, OCTOBER 22, 2026", october),
            ("Thurs Oct 22 2026", october),
            ("Sept 3, 2026", Some(date(2026, 9, 3))),
            ("2026-10-22", october),
            ("2026/1/5", Some(date(2026, 1, 5))),
            ("10/22/2026", october),
            ("10.22.2026", october),
            ("10 22 2026", october),
            ("10/22/26", october),
            ("10/22", october),
            ("Oct 22", october),
            // A weekday left from before an edit doesn't contradict the day.
            ("Mon, Oct 22, 2026", october),
            ("２０２６－１０－２２", october),
            ("22/10/2026", None),
            ("Feb 30, 2026", None),
            ("Oct Nov 22, 2026", None),
            ("Ju 22, 2026", None),
            ("tomorrow", None),
            ("", None),
            ("2026", None),
            ("2026-10", None),
            ("10/22/2026 9:00", None),
            ("0000-01-01", None),
            ("12026-01-01", None),
            ("10/22/202", None),
            ("100/22/2026", None),
        ] {
            assert_eq!(english.parse_date(text, reference), expected, "{text:?}");
        }

        // Without its year, the date nearest the reference.
        assert_eq!(
            english.parse_date("Jan 3", date(2026, 12, 30)),
            Some(date(2027, 1, 3))
        );
        assert_eq!(
            english.parse_date("12/30", date(2026, 1, 2)),
            Some(date(2025, 12, 30))
        );
        assert_eq!(
            english.parse_date("Feb 29", date(2027, 6, 1)),
            Some(date(2028, 2, 29))
        );
        // ICU's own example: within 80 years before and 20 after.
        let icu = date(1997, 1, 1);
        assert_eq!(english.parse_date("01/11/12", icu), Some(date(2012, 1, 11)));
        assert_eq!(english.parse_date("05/04/64", icu), Some(date(1964, 5, 4)));
        assert_eq!(
            english.parse_date("1/1/46", reference),
            Some(date(1946, 1, 1))
        );
        assert_eq!(
            english.parse_date("1/1/45", reference),
            Some(date(2045, 1, 1))
        );
        // Names run together are tried by length, which a long paste skips.
        assert_eq!(english.parse_date(&"x".repeat(65), reference), None);
    }

    #[test]
    fn translated_dates_read_their_own_names_and_order() {
        let reference = date(2026, 6, 15);
        let german = DateFormats::from_vocabulary(
            &Translation {
                patterns: &[
                    (PatternKey::ShortDate, "dd.MM.yy"),
                    (PatternKey::Date, "d. MMM y"),
                    (PatternKey::WeekdayDate, "EEE, d. MMM y"),
                ],
                months: Some([
                    "Januar",
                    "Februar",
                    "März",
                    "April",
                    "Mai",
                    "Juni",
                    "Juli",
                    "August",
                    "September",
                    "Oktober",
                    "November",
                    "Dezember",
                ]),
                abbreviated_months: Some([
                    "Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.",
                    "Nov.", "Dez.",
                ]),
                abbreviated_weekdays: Some(["Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa.", "So."]),
                ..Default::default()
            },
            HourCycle::TwentyFour,
        );
        for text in [
            "Do., 22. Okt. 2026",
            "22.10.26",
            "22.10.2026",
            "22. Oktober 2026",
            "22.10.",
            "2026-10-22",
        ] {
            assert_eq!(
                german.parse_date(text, reference),
                Some(date(2026, 10, 22)),
                "{text:?}"
            );
        }
        assert_eq!(german.parse_date("10/22/2026", reference), None);

        // Spanish names Tuesday and March alike.
        let spanish = DateFormats::from_vocabulary(
            &Translation {
                patterns: &[
                    (PatternKey::ShortDate, "d MMM y"),
                    (PatternKey::Date, "d MMM y"),
                    (PatternKey::WeekdayDate, "EEE, d MMM y"),
                ],
                abbreviated_months: Some([
                    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov",
                    "dic",
                ]),
                abbreviated_weekdays: Some(["lun", "mar", "mié", "jue", "vie", "sáb", "dom"]),
                ..Default::default()
            },
            HourCycle::TwentyFour,
        );
        let march = Some(date(2026, 3, 3));
        assert_eq!(spanish.parse_date("mar, 3 mar 2026", reference), march);
        assert_eq!(spanish.parse_date("3 mar 2026", reference), march);
        assert_eq!(
            spanish.parse_date("mar, 7 abr 2026", reference),
            Some(date(2026, 4, 7))
        );
        assert_eq!(
            spanish.parse_date("mar, 6 oct 2026", reference),
            Some(date(2026, 10, 6))
        );
        assert_eq!(spanish.parse_date("mar, 03/03/2026", reference), march);

        // Turkish keeps a dotted and a dotless i apart.
        let turkish = DateFormats::from_vocabulary(
            &Translation {
                patterns: &[(PatternKey::WeekdayDate, "d MMM y EEE")],
                months: Some([
                    "Ocak", "Şubat", "Mart", "Nisan", "Mayıs", "Haziran", "Temmuz", "Ağustos",
                    "Eylül", "Ekim", "Kasım", "Aralık",
                ]),
                abbreviated_months: Some([
                    "Oca", "Şub", "Mar", "Nis", "May", "Haz", "Tem", "Ağu", "Eyl", "Eki", "Kas",
                    "Ara",
                ]),
                abbreviated_weekdays: Some(["Pzt", "Sal", "Çar", "Per", "Cum", "Cmt", "Paz"]),
                ..Default::default()
            },
            HourCycle::TwentyFour,
        );
        assert_eq!(
            turkish.parse_date("22 EKİM 2026", reference),
            Some(date(2026, 10, 22))
        );
        assert_eq!(
            turkish.parse_date("5 KASIM 2026 PER", reference),
            Some(date(2026, 11, 5))
        );

        // Chinese runs the day's sign and the weekday together.
        let chinese = DateFormats::from_vocabulary(
            &Translation {
                patterns: &[
                    (PatternKey::ShortDate, "y/M/d"),
                    (PatternKey::Date, "y年M月d日"),
                    (PatternKey::WeekdayDate, "y年M月d日EEE"),
                ],
                abbreviated_weekdays: Some([
                    "周一", "周二", "周三", "周四", "周五", "周六", "周日",
                ]),
                ..Default::default()
            },
            HourCycle::TwentyFour,
        );
        for text in [
            "2026年10月22日周四",
            "2026年10月22日",
            "2026/10/22",
            "10/22",
            "２０２６年１０月２２日",
        ] {
            assert_eq!(
                chinese.parse_date(text, reference),
                Some(date(2026, 10, 22)),
                "{text:?}"
            );
        }
        assert_eq!(chinese.parse_date("2026年10月22日周", reference), None);
    }

    /// A language's vocabulary as its catalog in lang/ translates it.
    struct Catalogued(std::collections::HashMap<(String, String), String>);

    impl Catalogued {
        fn load(path: &std::path::Path) -> Option<Self> {
            let catalog = std::fs::read_to_string(path).ok()?;
            let mut entries = std::collections::HashMap::new();
            for entry in catalog.split("\n\n") {
                let field = |name: &str| {
                    entry
                        .lines()
                        .find_map(|line| line.strip_prefix(name))
                        .map(|value| value.trim_matches('"').replace("\\\"", "\""))
                };
                if let (Some(id), Some(translation)) = (field("msgid "), field("msgstr "))
                    && !id.is_empty()
                    && !translation.is_empty()
                {
                    entries.insert((field("msgctxt ").unwrap_or_default(), id), translation);
                }
            }
            Some(Self(entries))
        }

        fn get(&self, context: &str, id: &str) -> String {
            self.0
                .get(&(context.to_owned(), id.to_owned()))
                .cloned()
                .unwrap_or_else(|| id.to_owned())
        }
    }

    /// The context each pattern has in `ui/app.slint`.
    fn pattern_context(key: PatternKey) -> &'static str {
        match key {
            PatternKey::ShortDayMonth => {
                "date pattern (CLDR): day and month of recent mail in lists"
            }
            PatternKey::ShortDate => {
                "date pattern (CLDR): date of older mail in lists, keep it short"
            }
            PatternKey::Date => "date pattern (CLDR): a date on its own",
            PatternKey::WeekdayDate => "date pattern (CLDR): a date with its weekday",
            PatternKey::WeekdayDayMonth => "date pattern (CLDR): day heading in the agenda",
            PatternKey::MonthYear => {
                "date pattern (CLDR): month heading, LLLL is the month name on its own"
            }
            PatternKey::SameMonthStart => {
                "date pattern (CLDR): first date of a range within one month"
            }
            PatternKey::SameMonthEnd => {
                "date pattern (CLDR): last date of a range within one month"
            }
            PatternKey::SameYearStart => {
                "date pattern (CLDR): first date of a range within one year"
            }
            PatternKey::SameYearEnd => "date pattern (CLDR): last date of a range within one year",
            PatternKey::Time24 => "time pattern (CLDR): 24-hour clock",
            PatternKey::Time12 => "time pattern (CLDR): 12-hour clock, a is AM or PM",
            PatternKey::Hour12 => "time pattern (CLDR): whole hour on a 12-hour clock",
        }
    }

    impl Vocabulary for Catalogued {
        fn month(&self, form: MonthForm, month: u32) -> String {
            let context = match form {
                MonthForm::Abbreviated => "abbreviated month in a date",
                MonthForm::Wide => "month in a date",
                MonthForm::Standalone => "month on its own",
            };
            self.get(context, &English.month(form, month))
        }

        fn weekday(&self, abbreviated: bool, days_from_monday: u32) -> String {
            self.get("", &English.weekday(abbreviated, days_from_monday))
        }

        fn day_period(&self, pm: bool) -> String {
            self.get("time of day", &English.day_period(pm))
        }

        fn yesterday(&self) -> String {
            self.get("", "Yesterday")
        }

        fn pattern(&self, key: PatternKey) -> String {
            self.get(pattern_context(key), key.english())
        }

        fn join(&self, key: JoinKey) -> String {
            let context = match key {
                JoinKey::Range => "date range",
                JoinKey::DateAtTime => "date and time",
            };
            self.get(context, key.english())
        }
    }

    /// A date field shows its date with its weekday and reads back whatever
    /// it shows, in every language.
    #[test]
    fn every_language_reads_back_the_dates_it_prints() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let source = std::fs::read_to_string(root.join("ui/app.slint")).unwrap();
        for key in PatternKey::ALL {
            let message = format!("@tr(\"{}\" => \"{}\")", pattern_context(key), key.english());
            assert!(source.contains(&message), "{message}");
        }
        let mut languages = vec![("en".to_owned(), DateFormats::english(HourCycle::TwentyFour))];
        for language in std::fs::read_dir(root.join("lang")).unwrap() {
            let language = language.unwrap().path();
            if let Some(catalog) = Catalogued::load(&language.join("LC_MESSAGES/flectar-mail.po")) {
                let name = language.file_name().unwrap().to_string_lossy().into_owned();
                languages.push((
                    name,
                    DateFormats::from_vocabulary(&catalog, HourCycle::TwentyFour),
                ));
            }
        }
        assert!(languages.len() > 10, "{}", languages.len());
        let reference = date(2026, 6, 15);
        for (language, formats) in &languages {
            for day in date(2025, 12, 1)
                .iter_days()
                .take_while(|day| *day <= date(2028, 3, 31))
            {
                for style in [
                    DateStyle::WeekdayMedium,
                    DateStyle::Medium,
                    DateStyle::Short,
                ] {
                    let text = formats.date(style, day);
                    assert_eq!(
                        formats.parse_date(&text, reference),
                        Some(day),
                        "{language} {style:?} {text:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn patterns_quote_literals_and_reject_unknown_symbols() {
        assert_eq!(
            Pattern::parse("d 'de' MMMM 'de' y").unwrap().0[1],
            Field::Literal(" de ".into())
        );
        assert_eq!(
            Pattern::parse("h 'o''clock'").unwrap().0[1],
            Field::Literal(" o'clock".into())
        );
        assert_eq!(
            Pattern::parse("''").unwrap().0,
            [Field::Literal("'".into())]
        );
        assert_eq!(Pattern::parse("y-MM-dd G"), Err('G'));
        assert_eq!(Pattern::parse("ddd"), Err('d'));

        let broken = DateFormats::from_vocabulary(
            &Translation {
                patterns: &[(PatternKey::Date, "d. MMMM yyyy QQQ")],
                joins: Some(("{0}", "{0} {0}")),
                ..Default::default()
            },
            HourCycle::TwentyFour,
        );
        assert_eq!(
            broken.date(DateStyle::Medium, date(2026, 5, 2)),
            "May 2, 2026"
        );
        assert_eq!(broken.range("a", "b"), "a – b");
        assert_eq!(
            broken.date_time(
                DateStyle::Medium,
                date(2026, 5, 2).and_hms_opt(7, 0, 0).unwrap()
            ),
            "May 2, 2026 at 07:00"
        );
    }

    #[test]
    fn joins_keep_braces_inside_their_parts() {
        let join = Join::parse("{1}: {0}").unwrap();
        assert_eq!(join.apply("{1}", "{0}"), "{0}: {1}");
    }

    #[test]
    fn times_keep_their_order_in_a_range_from_right_to_left() {
        let english = DateFormats::from_vocabulary(&English, HourCycle::Twelve);
        let arabic = DateFormats::from_vocabulary(
            &Translation {
                day_periods: Some(("ص", "م")),
                ..Default::default()
            },
            HourCycle::Twelve,
        );
        let range =
            |formats: &DateFormats| formats.range(&formats.time(9, 0), &formats.time(13, 30));
        let apart =
            |start: &str, end: &str| format!("\u{2068}{start}\u{2069} – \u{2068}{end}\u{2069}");
        i_slint_core::mirroring::with_direction(true, || {
            assert_eq!(range(&arabic), apart("9:00 ص", "1:30 م"));
            assert_eq!(range(&english), apart("9:00 AM", "1:30 PM"));
        });
        assert_eq!(range(&english), "9:00 AM – 1:30 PM");
    }

    fn headless_app() -> AppWindow {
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
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        AppWindow::new().unwrap()
    }

    #[test]
    fn the_catalog_source_text_matches_the_english_formats() {
        let app = headless_app();
        for cycle in [HourCycle::Twelve, HourCycle::TwentyFour] {
            assert_eq!(
                DateFormats::load(&app.global::<I18n>(), cycle),
                DateFormats::english(cycle)
            );
        }

        app.set_time_format("12h".into());
        reload(&app);
        assert_eq!(current().time(13, 30), "1:30 PM");
        assert_eq!(app.get_time_format_sample(), "1:30 PM");
        app.set_time_format("24h".into());
        reload(&app);
        assert_eq!(current().time(13, 30), "13:30");
        assert_eq!(app.get_time_format_sample(), "13:30");
    }

    /// Every translated pattern must parse, or its language silently falls
    /// back to the source pattern.
    #[test]
    fn translated_patterns_use_supported_symbols() {
        let lang = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang");
        let mut checked = 0;
        for language in std::fs::read_dir(lang).unwrap() {
            let catalog = language.unwrap().path().join("LC_MESSAGES/flectar-mail.po");
            let Ok(catalog) = std::fs::read_to_string(catalog) else {
                continue;
            };
            for entry in catalog.split("\n\n") {
                let field = |name: &str| {
                    entry
                        .lines()
                        .find_map(|line| line.strip_prefix(name))
                        .map(|value| value.trim_matches('"').replace("\\\"", "\""))
                };
                let (Some(context), Some(pattern)) = (field("msgctxt "), field("msgstr ")) else {
                    continue;
                };
                if context.contains("pattern (CLDR)") && !pattern.is_empty() {
                    assert!(Pattern::parse(&pattern).is_ok(), "{context}: {pattern}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 0);
    }

    #[test]
    fn regional_clocks_follow_cldr() {
        for (locale, expected) in [
            (Some("ar-EG"), HourCycle::Twelve),
            (Some("ar-MA"), HourCycle::TwentyFour),
            (Some("en_US.UTF-8"), HourCycle::Twelve),
            (Some("en-GB"), HourCycle::TwentyFour),
            (Some("en"), HourCycle::Twelve),
            (Some("es_MX"), HourCycle::Twelve),
            (Some("es-419"), HourCycle::Twelve),
            (Some("es_ES.UTF-8@euro"), HourCycle::TwentyFour),
            (Some("fr-CA"), HourCycle::TwentyFour),
            (Some("en-CA"), HourCycle::Twelve),
            (Some("zh-Hant-TW"), HourCycle::Twelve),
            (Some("zh-Hans-CN"), HourCycle::TwentyFour),
            (Some("ja_JP"), HourCycle::TwentyFour),
            (Some("ko"), HourCycle::Twelve),
            (Some("ru"), HourCycle::TwentyFour),
            (Some("en-001"), HourCycle::Twelve),
            (Some("de-001"), HourCycle::TwentyFour),
            (Some("C"), HourCycle::TwentyFour),
            (None, HourCycle::TwentyFour),
        ] {
            assert_eq!(regional_hour_cycle(locale), expected, "{locale:?}");
        }
        assert!(TWELVE_HOUR_REGIONS.is_sorted());
        assert!(TWELVE_HOUR_LANGUAGES.is_sorted());
    }

    #[test]
    fn regional_weeks_start_as_cldr_has_them() {
        for (locale, expected) in [
            (Some("en_US.UTF-8"), Weekday::Sun),
            (Some("en-GB"), Weekday::Mon),
            (Some("en"), Weekday::Sun),
            (Some("de_DE.UTF-8@euro"), Weekday::Mon),
            (Some("pt-BR"), Weekday::Sun),
            (Some("pt-PT"), Weekday::Sun),
            (Some("es-419"), Weekday::Mon),
            (Some("zh-Hant-TW"), Weekday::Sun),
            (Some("zh"), Weekday::Mon),
            (Some("ja_JP"), Weekday::Sun),
            (Some("ar-EG"), Weekday::Sat),
            (Some("ar"), Weekday::Sat),
            (Some("ar-MA"), Weekday::Mon),
            (Some("fa_IR"), Weekday::Sat),
            (Some("dv-MV"), Weekday::Fri),
            (Some("en-001"), Weekday::Mon),
            (Some("C"), Weekday::Mon),
            (None, Weekday::Mon),
        ] {
            assert_eq!(regional_first_weekday(locale), expected, "{locale:?}");
        }
        for codes in [
            &SUNDAY_REGIONS[..],
            &SATURDAY_REGIONS[..],
            &FRIDAY_REGIONS[..],
            &SUNDAY_LANGUAGES[..],
            &SATURDAY_LANGUAGES[..],
            &FRIDAY_LANGUAGES[..],
        ] {
            assert!(codes.is_sorted());
        }
    }

    #[test]
    fn formats_start_weeks_on_monday_until_told_otherwise() {
        let formats = DateFormats::english(HourCycle::TwentyFour);
        assert_eq!(formats.first_weekday(), Weekday::Mon);
        let sunday = formats.with_first_weekday(Weekday::Sun);
        assert_eq!(sunday.first_weekday(), Weekday::Sun);
        assert_ne!(sunday, DateFormats::english(HourCycle::TwentyFour));
    }
}
