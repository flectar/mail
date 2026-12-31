//! Finds when the event a message proposes takes place, for "Create event"
//! (#260): the dates and times mail writes, in English and in the UI
//! language.
//!
//! It reads ISO 8601 dates, numeric dates in the language's order, dates
//! with month names, CJK 年月日 and 년월일 dates, relative days and weekdays,
//! and clock times with their day periods, ranges and zones. It would rather
//! find nothing than a wrong date: a number that could be something else
//! counts only beside a weekday or a time, dates before the message or more
//! than two years after it are left out, and an ambiguous zone such as "CST"
//! drops the time instead of guessing it. The words come from the app's
//! translated date vocabulary and from CLDR 49, as `Phrases` cites. The scan
//! is linear in the text, which is cut to 16 KB, so no message can slow it.

use super::{DateFormats, DatePart, Number, fold};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Weekday};
use flectar_mail_core::calendar::{WrittenZone, written_zone};

/// When a message's event takes place, in local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FoundTime {
    /// Whole days, the last one included.
    Days { first: NaiveDate, last: NaiveDate },
    /// A time of day, with its end when the message gives one.
    At {
        start: NaiveDateTime,
        end: Option<NaiveDateTime>,
    },
}

/// Text past this is not read.
const MOST_TEXT: usize = 16 * 1024;
/// How many tokens may stand between a date and its time.
const NEAR: usize = 8;
/// How far after the message a date may be.
const MOST_DAYS_AHEAD: i64 = 2 * 366;

/// Finds the event in a message's `subject` and `body`, sent at `sent` in
/// local time. `formats` are the UI language's, `language` its code from
/// `ui_language::UI_LANGUAGES`, and `local` turns a UTC timestamp into
/// local time for times written with their zone.
pub(crate) fn find(
    formats: &DateFormats,
    language: &str,
    subject: &str,
    body: &str,
    sent: NaiveDateTime,
    local: &dyn Fn(i64) -> Option<NaiveDateTime>,
) -> Option<FoundTime> {
    let lexicon = Lexicon::new(formats, language);
    let mut tokens = Vec::new();
    let subject = cut(subject, MOST_TEXT);
    tokenize(subject, 0, true, &mut tokens);
    tokenize(cut(body, MOST_TEXT - subject.len()), 1, false, &mut tokens);
    let (dates, times) = lexicon.scan(&tokens, sent.date());
    choose(&tokens, &dates, &times, sent, local)
}

/// `text` up to `most` bytes, at a character boundary.
fn cut(text: &str, most: usize) -> &str {
    if text.len() <= most {
        return text;
    }
    let mut end = most;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// What the date patterns don't hold, from CLDR 49 for each UI language:
/// `dateFields` relative days, next week, and this and next weekday;
/// the noon, midnight and flexible day periods of `dayPeriods.format.wide`,
/// with the hours `supplemental/dayPeriods.json` gives them; and the hour
/// words of the `H` and `Hm` patterns and their intervals. The words for
/// "at" and "to" around times are each language's own prepositions.
struct Phrases {
    /// Today, tomorrow and the day after; empty where CLDR has no word.
    days: [&'static str; 3],
    next_week: &'static str,
    /// "this Monday" to "this Sunday", and "next Monday" to "next Sunday";
    /// empty where the language writes both as the weekday alone.
    this_weekday: [&'static str; 7],
    next_weekday: [&'static str; 7],
    noon: &'static str,
    midnight: &'static str,
    /// Day periods, with the hours they span: from, and before.
    periods: &'static [(&'static str, u32, u32)],
    /// Whether day periods come before the hour ("午後3時").
    periods_first: bool,
    /// Words after an hour that make it a time, such as "Uhr" and "時".
    hour_words: &'static [&'static str],
    /// Words after an hour that make it one only with minutes, after a
    /// word for "at", or from 7 on, as "h" does in "14h" but not in "2h".
    loose_hour_words: &'static [&'static str],
    /// Words for "at" before a time.
    at: &'static [&'static str],
    /// Words joining a range's two times, besides dashes and tildes.
    to: &'static [&'static str],
    /// Weekday forms the catalog lacks, Monday first: the accusative of
    /// Russian "в среду", from its CLDR next-weekday phrases.
    weekday_forms: [&'static str; 7],
    /// Month forms the catalog lacks, January first: the genitive of Czech
    /// "22. prosince", from CLDR's format months.
    month_forms: [&'static str; 12],
    /// Words that begin or abbreviate a month's name but more often mean
    /// something else after a number: Czech "pro" (for) in "2 pro vás".
    not_months: &'static [&'static str],
    /// Whether abbreviated weekdays stand alone ("周一"), not only beside a
    /// date.
    short_weekdays_alone: bool,
    /// Whether hours and minutes may be joined by a dot, as the `Hm`
    /// pattern "HH.mm" does.
    dotted_times: bool,
    /// Whether a numeric date may space its parts after the dots, as the
    /// medium date pattern "d. M. y" does.
    spaced_dates: bool,
    /// Words between a date's parts in the long and full date patterns:
    /// "d 'de' MMMM 'de' y", Danish "EEEE 'den' d. MMMM y".
    date_words: &'static [&'static str],
    /// Words that make the day word after them another word: Spanish "la
    /// mañana" is the morning, and German "Guten Morgen" a greeting.
    not_days_after: &'static [(&'static str, &'static [&'static str])],
    /// Whether nouns take a capital, so German "am Morgen" is the morning.
    capital_nouns: bool,
}

const NO_WEEKDAYS: [&str; 7] = [""; 7];
const NO_MONTHS: [&str; 12] = [""; 12];

const ENGLISH: Phrases = Phrases {
    days: ["today", "tomorrow", ""],
    next_week: "next week",
    this_weekday: [
        "this Monday",
        "this Tuesday",
        "this Wednesday",
        "this Thursday",
        "this Friday",
        "this Saturday",
        "this Sunday",
    ],
    next_weekday: [
        "next Monday",
        "next Tuesday",
        "next Wednesday",
        "next Thursday",
        "next Friday",
        "next Saturday",
        "next Sunday",
    ],
    noon: "noon",
    midnight: "midnight",
    periods: &[
        ("in the morning", 0, 12),
        ("in the afternoon", 12, 18),
        ("in the evening", 18, 21),
        ("at night", 21, 24),
    ],
    periods_first: false,
    hour_words: &["o'clock"],
    loose_hour_words: &[],
    at: &["at"],
    to: &["to", "till", "until", "through", "thru"],
    weekday_forms: NO_WEEKDAYS,
    month_forms: NO_MONTHS,
    not_months: &[],
    short_weekdays_alone: false,
    dotted_times: false,
    spaced_dates: false,
    date_words: &[],
    not_days_after: &[],
    capital_nouns: false,
};

/// The other UI languages, by their `ui_language` code.
const LANGUAGES: &[(&str, Phrases)] = &[
    (
        "ar",
        Phrases {
            days: ["اليوم", "غدًا", "بعد الغد"],
            next_week: "الأسبوع القادم",
            this_weekday: [
                "الإثنين الحالي",
                "الثلاثاء الحالي",
                "الأربعاء الحالي",
                "الخميس الحالي",
                "الجمعة الحالي",
                "السبت الحالي",
                "الأحد الحالي",
            ],
            next_weekday: [
                "الإثنين القادم",
                "الثلاثاء القادم",
                "الأربعاء القادم",
                "الخميس القادم",
                "الجمعة القادم",
                "السبت القادم",
                "الأحد القادم",
            ],
            noon: "الظهر",
            midnight: "منتصف الليل",
            periods: &[
                ("في الصباح", 3, 6),
                ("صباحًا", 6, 12),
                ("ظهرًا", 12, 13),
                ("بعد الظهر", 13, 18),
                ("مساءً", 18, 24),
                ("في المساء", 0, 1),
                ("ليلاً", 1, 3),
            ],
            periods_first: false,
            hour_words: &[],
            loose_hour_words: &[],
            at: &["الساعة", "في الساعة", "عند"],
            to: &["إلى", "حتى"],
            // CLDR spells Monday differently in relative and standalone names.
            weekday_forms: ["الإثنين", "", "", "", "", "", ""],
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &[],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "cs",
        Phrases {
            days: ["dnes", "zítra", "pozítří"],
            next_week: "příští týden",
            this_weekday: [
                "toto pondělí",
                "toto úterý",
                "tuto středu",
                "tento čtvrtek",
                "tento pátek",
                "tuto sobotu",
                "tuto neděli",
            ],
            next_weekday: [
                "příští pondělí",
                "příští úterý",
                "příští středu",
                "příští čtvrtek",
                "příští pátek",
                "příští sobotu",
                "příští neděli",
            ],
            noon: "poledne",
            midnight: "půlnoc",
            periods: &[
                ("ráno", 4, 9),
                ("dopoledne", 9, 12),
                ("odpoledne", 12, 18),
                ("večer", 18, 22),
                ("v noci", 22, 4),
            ],
            periods_first: false,
            hour_words: &[],
            // "5 hodin" is also five hours.
            loose_hour_words: &["hodin", "hodiny", "hodinu", "hod", "h"],
            at: &["v", "ve"],
            to: &["do"],
            weekday_forms: [
                "pondělí",
                "úterý",
                "středu",
                "čtvrtek",
                "pátek",
                "sobotu",
                "neděli",
            ],
            month_forms: [
                "ledna",
                "února",
                "března",
                "dubna",
                "května",
                "června",
                "července",
                "srpna",
                "září",
                "října",
                "listopadu",
                "prosince",
            ],
            // "pro" (for) abbreviates December, "led" (ice) January, and
            // "list" (a sheet) begins "listopad".
            not_months: &["led", "list", "pro"],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: true,
            date_words: &[],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "da",
        Phrases {
            days: ["i dag", "i morgen", "i overmorgen"],
            next_week: "næste uge",
            // "på mandag" is both.
            this_weekday: NO_WEEKDAYS,
            next_weekday: NO_WEEKDAYS,
            noon: "",
            midnight: "midnat",
            periods: &[
                ("om morgenen", 5, 10),
                ("om formiddagen", 10, 12),
                ("om eftermiddagen", 12, 18),
                ("om aftenen", 18, 24),
                ("om natten", 0, 5),
            ],
            periods_first: false,
            hour_words: &[],
            loose_hour_words: &[],
            at: &["kl", "klokken"],
            to: &["til"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: true,
            spaced_dates: false,
            date_words: &["den"],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "de",
        Phrases {
            days: ["heute", "morgen", "übermorgen"],
            next_week: "nächste Woche",
            this_weekday: [
                "diesen Montag",
                "diesen Dienstag",
                "diesen Mittwoch",
                "diesen Donnerstag",
                "diesen Freitag",
                "diesen Samstag",
                "diesen Sonntag",
            ],
            next_weekday: [
                "nächsten Montag",
                "nächsten Dienstag",
                "nächsten Mittwoch",
                "nächsten Donnerstag",
                "nächsten Freitag",
                "nächsten Samstag",
                "nächsten Sonntag",
            ],
            noon: "",
            midnight: "Mitternacht",
            periods: &[
                ("morgens", 5, 10),
                ("vormittags", 10, 12),
                ("mittags", 12, 13),
                ("nachmittags", 13, 18),
                ("abends", 18, 24),
                ("nachts", 0, 5),
            ],
            periods_first: false,
            hour_words: &["Uhr"],
            loose_hour_words: &[],
            at: &["um"],
            to: &["bis"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &[],
            not_days_after: &[(
                "morgen",
                &[
                    "guten", "gut", "heute", "jeden", "am", "den", "der", "einen", "schönen",
                ],
            )],
            capital_nouns: true,
        },
    ),
    (
        "es",
        Phrases {
            days: ["hoy", "mañana", "pasado mañana"],
            next_week: "la próxima semana",
            this_weekday: [
                "este lunes",
                "este martes",
                "este miércoles",
                "este jueves",
                "este viernes",
                "este sábado",
                "este domingo",
            ],
            next_weekday: [
                "el próximo lunes",
                "el próximo martes",
                "el próximo miércoles",
                "el próximo jueves",
                "el próximo viernes",
                "el próximo sábado",
                "el próximo domingo",
            ],
            noon: "mediodía",
            midnight: "",
            periods: &[
                ("de la madrugada", 0, 6),
                ("de la mañana", 6, 12),
                ("del mediodía", 12, 13),
                ("de la tarde", 12, 20),
                ("de la noche", 20, 24),
            ],
            periods_first: false,
            hour_words: &[],
            loose_hour_words: &["h"],
            at: &["a las", "a la"],
            to: &["a", "hasta"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &["de"],
            not_days_after: &[("mañana", &["la", "esta", "una", "cada", "toda", "media"])],
            capital_nouns: false,
        },
    ),
    (
        "fr",
        Phrases {
            days: ["aujourd’hui", "demain", "après-demain"],
            next_week: "la semaine prochaine",
            this_weekday: [
                "ce lundi",
                "ce mardi",
                "ce mercredi",
                "ce jeudi",
                "ce vendredi",
                "ce samedi",
                "ce dimanche",
            ],
            next_weekday: [
                "lundi prochain",
                "mardi prochain",
                "mercredi prochain",
                "jeudi prochain",
                "vendredi prochain",
                "samedi prochain",
                "dimanche prochain",
            ],
            noon: "midi",
            midnight: "minuit",
            periods: &[
                ("du matin", 0, 12),
                ("de l’après-midi", 12, 18),
                ("du soir", 18, 24),
            ],
            periods_first: false,
            hour_words: &[],
            // fr-CA's "HH 'h' mm".
            loose_hour_words: &["h"],
            at: &["à"],
            to: &["à"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &[],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "it",
        Phrases {
            days: ["oggi", "domani", "dopodomani"],
            next_week: "settimana prossima",
            this_weekday: [
                "questo lunedì",
                "questo martedì",
                "questo mercoledì",
                "questo giovedì",
                "questo venerdì",
                "questo sabato",
                "questa domenica",
            ],
            next_weekday: [
                "lunedì prossimo",
                "martedì prossimo",
                "mercoledì prossimo",
                "giovedì prossimo",
                "venerdì prossimo",
                "sabato prossimo",
                "domenica prossima",
            ],
            noon: "mezzogiorno",
            midnight: "mezzanotte",
            periods: &[
                ("di mattina", 6, 12),
                ("del pomeriggio", 12, 18),
                ("di sera", 18, 24),
                ("di notte", 0, 6),
            ],
            periods_first: false,
            hour_words: &[],
            loose_hour_words: &[],
            at: &["alle", "ore"],
            to: &["alle", "a"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &[],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "ja",
        Phrases {
            days: ["今日", "明日", "明後日"],
            next_week: "来週",
            this_weekday: [
                "今週の月曜日",
                "今週の火曜日",
                "今週の水曜日",
                "今週の木曜日",
                "今週の金曜日",
                "今週の土曜日",
                "今週の日曜日",
            ],
            next_weekday: [
                "来週の月曜日",
                "来週の火曜日",
                "来週の水曜日",
                "来週の木曜日",
                "来週の金曜日",
                "来週の土曜日",
                "来週の日曜日",
            ],
            noon: "正午",
            midnight: "真夜中",
            periods: &[
                ("朝", 4, 12),
                ("昼", 12, 16),
                ("夕方", 16, 19),
                ("夜", 19, 23),
                ("夜中", 23, 4),
            ],
            periods_first: true,
            hour_words: &["時"],
            loose_hour_words: &[],
            at: &[],
            to: &["から"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &[],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "ko",
        Phrases {
            days: ["오늘", "내일", "모레"],
            next_week: "다음 주",
            this_weekday: [
                "이번 월요일",
                "이번 화요일",
                "이번 수요일",
                "이번 목요일",
                "이번 금요일",
                "이번 토요일",
                "이번 일요일",
            ],
            next_weekday: [
                "다음 월요일",
                "다음 화요일",
                "다음 수요일",
                "다음 목요일",
                "다음 금요일",
                "다음 토요일",
                "다음 일요일",
            ],
            noon: "정오",
            midnight: "자정",
            periods: &[
                ("아침", 3, 6),
                ("오전", 6, 12),
                ("오후", 12, 18),
                ("저녁", 18, 21),
                ("밤", 21, 3),
            ],
            periods_first: true,
            hour_words: &["시"],
            loose_hour_words: &[],
            at: &[],
            to: &["부터"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: true,
            date_words: &[],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "nl",
        Phrases {
            days: ["vandaag", "morgen", "overmorgen"],
            next_week: "volgende week",
            this_weekday: [
                "deze maandag",
                "deze dinsdag",
                "deze woensdag",
                "deze donderdag",
                "deze vrijdag",
                "deze zaterdag",
                "deze zondag",
            ],
            next_weekday: [
                "volgende week maandag",
                "volgende week dinsdag",
                "volgende week woensdag",
                "volgende week donderdag",
                "volgende week vrijdag",
                "volgende week zaterdag",
                "volgende week zondag",
            ],
            noon: "",
            midnight: "middernacht",
            periods: &[
                ("’s ochtends", 6, 12),
                ("’s middags", 12, 18),
                ("’s avonds", 18, 24),
                ("’s nachts", 0, 6),
            ],
            periods_first: false,
            hour_words: &[],
            // "2 uur" is also two hours.
            loose_hour_words: &["uur"],
            at: &["om"],
            to: &["tot"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &[],
            not_days_after: &[("morgen", &["goede", "goeie", "deze", "elke", "de", "een"])],
            capital_nouns: false,
        },
    ),
    (
        "pt_BR",
        Phrases {
            days: ["hoje", "amanhã", "depois de amanhã"],
            next_week: "próxima semana",
            this_weekday: [
                "esta segunda-feira",
                "esta terça-feira",
                "esta quarta-feira",
                "esta quinta-feira",
                "esta sexta-feira",
                "este sábado",
                "este domingo",
            ],
            next_weekday: [
                "próxima segunda-feira",
                "próxima terça-feira",
                "próxima quarta-feira",
                "próxima quinta-feira",
                "próxima sexta-feira",
                "próximo sábado",
                "próximo domingo",
            ],
            noon: "meio-dia",
            midnight: "meia-noite",
            periods: &[
                ("da manhã", 6, 12),
                ("da tarde", 12, 19),
                ("da noite", 19, 24),
                ("da madrugada", 0, 6),
            ],
            periods_first: false,
            hour_words: &[],
            // The interval "HH'h' - HH'h'".
            loose_hour_words: &["h"],
            at: &["às"],
            to: &["às", "até", "a"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &["de"],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "ru",
        Phrases {
            days: ["сегодня", "завтра", "послезавтра"],
            next_week: "на следующей неделе",
            this_weekday: [
                "в этот понедельник",
                "в этот вторник",
                "в эту среду",
                "в этот четверг",
                "в эту пятницу",
                "в эту субботу",
                "в это воскресенье",
            ],
            next_weekday: [
                "в следующий понедельник",
                "в следующий вторник",
                "в следующую среду",
                "в следующий четверг",
                "в следующую пятницу",
                "в следующую субботу",
                "в следующее воскресенье",
            ],
            noon: "полдень",
            midnight: "полночь",
            periods: &[
                ("утра", 4, 12),
                ("дня", 12, 18),
                ("вечера", 18, 22),
                ("ночи", 22, 4),
            ],
            periods_first: false,
            hour_words: &[],
            loose_hour_words: &[],
            at: &["в"],
            to: &["до"],
            weekday_forms: [
                "понедельник",
                "вторник",
                "среду",
                "четверг",
                "пятницу",
                "субботу",
                "воскресенье",
            ],
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &["г"],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "tr",
        Phrases {
            days: ["bugün", "yarın", "öbür gün"],
            next_week: "gelecek hafta",
            this_weekday: [
                "bu pazartesi",
                "bu salı",
                "bu çarşamba",
                "bu perşembe",
                "bu cuma",
                "bu cumartesi",
                "bu pazar",
            ],
            next_weekday: [
                "gelecek pazartesi",
                "gelecek salı",
                "gelecek çarşamba",
                "gelecek perşembe",
                "gelecek cuma",
                "gelecek cumartesi",
                "gelecek pazar",
            ],
            noon: "öğle",
            midnight: "gece yarısı",
            periods: &[
                ("sabah", 6, 11),
                ("öğleden önce", 11, 12),
                ("öğleden sonra", 12, 18),
                ("akşamüstü", 18, 19),
                ("akşam", 19, 21),
                ("gece", 21, 6),
            ],
            periods_first: true,
            hour_words: &[],
            loose_hour_words: &[],
            at: &["saat"],
            to: &[],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: false,
            dotted_times: false,
            spaced_dates: false,
            date_words: &[],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
    (
        "zh_Hans",
        Phrases {
            days: ["今天", "明天", "后天"],
            next_week: "下周",
            this_weekday: [
                "本周一",
                "本周二",
                "本周三",
                "本周四",
                "本周五",
                "本周六",
                "本周日",
            ],
            next_weekday: [
                "下周一",
                "下周二",
                "下周三",
                "下周四",
                "下周五",
                "下周六",
                "下周日",
            ],
            noon: "",
            midnight: "午夜",
            periods: &[
                ("清晨", 5, 8),
                ("上午", 8, 12),
                ("中午", 12, 13),
                ("下午", 13, 19),
                ("晚上", 19, 24),
                ("凌晨", 0, 5),
            ],
            periods_first: true,
            // "点" is how people write "时".
            hour_words: &["时", "点"],
            loose_hour_words: &[],
            at: &[],
            to: &["到", "至"],
            weekday_forms: NO_WEEKDAYS,
            month_forms: NO_MONTHS,
            not_months: &[],
            short_weekdays_alone: true,
            dotted_times: false,
            spaced_dates: false,
            date_words: &[],
            not_days_after: &[],
            capital_nouns: false,
        },
    ),
];

fn phrases(language: &str) -> Option<&'static Phrases> {
    LANGUAGES
        .iter()
        .find(|(code, _)| *code == language)
        .map(|(_, phrases)| phrases)
}

/// A token's kind, as `tokenize` reads text.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Number(Number),
    /// Lowercased and folded; one character in CJK scripts, which run
    /// together their words or, in Korean, their particles.
    Word(String),
    /// Anything else but space. Dashes read as '-', tildes as '~',
    /// apostrophes as '\'', and CJK full-width forms and Arabic marks as
    /// ASCII.
    Mark(char),
}

#[derive(Clone, Debug)]
struct Token {
    kind: Kind,
    /// A word written with a capital first letter.
    capital: bool,
    /// A word written in capitals only.
    upper: bool,
    /// Space comes before it.
    spaced: bool,
    /// The subject is line 0.
    line: usize,
    /// It begins a line, or a sentence after ". ! ? :".
    starts_sentence: bool,
    subject: bool,
}

impl Token {
    fn word(&self) -> Option<&str> {
        match &self.kind {
            Kind::Word(word) => Some(word),
            _ => None,
        }
    }

    fn number(&self) -> Option<Number> {
        match self.kind {
            Kind::Number(number) => Some(number),
            _ => None,
        }
    }

    fn is_mark(&self, mark: char) -> bool {
        self.kind == Kind::Mark(mark)
    }
}

fn tokenize(text: &str, first_line: usize, subject: bool, tokens: &mut Vec<Token>) {
    let mut line = first_line;
    let (mut spaced, mut starts_sentence) = (true, true);
    // CLDR includes direction marks around separators and optional Arabic
    // vowel marks in phrases such as "غدًا". Mail often omits both.
    let mut chars = text
        .chars()
        .filter(|&ch| !super::direction_mark(ch) && !matches!(ch, '\u{064b}'..='\u{0652}'))
        .peekable();
    while let Some(&ch) = chars.peek() {
        if ch == '\n' {
            chars.next();
            line += 1;
            (spaced, starts_sentence) = (true, true);
            continue;
        }
        if ch.is_whitespace() || ch.is_control() {
            chars.next();
            spaced = true;
            continue;
        }
        let (mut capital, mut upper) = (false, false);
        let kind = if let Some(number) = Number::read(&mut chars) {
            Kind::Number(number)
        } else if is_cjk(ch) {
            chars.next();
            Kind::Word(ch.to_string())
        } else if ch.is_alphabetic() {
            let mut word = String::new();
            (capital, upper) = (ch.is_uppercase(), true);
            while let Some(&ch) = chars
                .peek()
                .filter(|ch| ch.is_alphabetic() && !is_cjk(**ch))
            {
                chars.next();
                upper &= ch.is_uppercase();
                word.extend(ch.to_lowercase());
            }
            Kind::Word(fold(&word))
        } else {
            chars.next();
            Kind::Mark(normalized(ch))
        };
        let ends_sentence = matches!(kind, Kind::Mark('.' | '!' | '?' | ':'));
        tokens.push(Token {
            kind,
            capital,
            upper,
            spaced,
            line,
            starts_sentence,
            subject,
        });
        (spaced, starts_sentence) = (false, ends_sentence);
    }
}

/// Han, kana, Hangul and the iteration mark. CJK text runs its words
/// together, and Korean, which spaces them, joins their particles: "내일은".
fn is_cjk(ch: char) -> bool {
    is_hangul(ch)
        || matches!(ch,
            '\u{3005}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF66}'..='\u{FF9F}')
}

/// A Hangul syllable.
fn is_hangul(ch: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&ch)
}

fn normalized(mark: char) -> char {
    match mark {
        '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}' => '-',
        '\u{301C}' | '\u{FF5E}' => '~',
        '\u{2018}' | '\u{2019}' | '\u{02BC}' | '\u{00B4}' | '`' => '\'',
        '\u{3002}' | '\u{FF0E}' => '.',
        '\u{3001}' | '\u{FF0C}' => ',',
        '\u{FF08}' => '(',
        '\u{FF09}' => ')',
        '\u{FF0F}' => '/',
        '\u{FF1A}' => ':',
        '\u{FF01}' => '!',
        '\u{FF1F}' | '\u{061F}' => '?',
        '\u{060C}' => ',',
        '\u{061B}' => ';',
        '\u{FF0B}' => '+',
        _ => mark,
    }
}

/// A phrase's words, as `tokenize` reads them. Marks between them, such as
/// the dots of "a.m." or the hyphen of "segunda-feira", may be anything.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Phrase(Vec<String>);

impl Phrase {
    /// None for an empty phrase, or one with digits ("1月").
    fn new(text: &str) -> Option<Self> {
        let mut tokens = Vec::new();
        tokenize(text, 0, false, &mut tokens);
        let mut words = Vec::new();
        for token in tokens {
            match token.kind {
                Kind::Word(word) => words.push(word),
                Kind::Number(_) => return None,
                Kind::Mark(_) => {}
            }
        }
        (!words.is_empty()).then_some(Self(words))
    }

    /// Where this phrase ends if it begins at `at`, on one line.
    fn read(&self, tokens: &[Token], at: usize) -> Option<usize> {
        let line = tokens.get(at)?.line;
        let mut index = at;
        for (n, word) in self.0.iter().enumerate() {
            if n > 0 {
                while tokens
                    .get(index)
                    .is_some_and(|token| matches!(token.kind, Kind::Mark(_)))
                {
                    index += 1;
                }
            }
            let token = tokens.get(index)?;
            if token.line != line || token.word() != Some(word) {
                return None;
            }
            index += 1;
        }
        Some(index)
    }
}

/// The longest of `phrases` at `at`, with its value and end.
fn longest<T: Copy>(phrases: &[(Phrase, T)], tokens: &[Token], at: usize) -> Option<(T, usize)> {
    phrases
        .iter()
        .filter_map(|(phrase, value)| Some((*value, phrase.read(tokens, at)?)))
        .max_by_key(|(_, end)| *end)
}

/// How a day period sets the hour written with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hours {
    Am,
    Pm,
    /// A flexible day period's hours, from and before; it may wrap past
    /// midnight.
    Span(u32, u32),
}

impl Hours {
    /// The hour of the day `hour` is in this period, if it can be.
    fn apply(self, hour: u32) -> Option<u32> {
        match self {
            // A 12-hour clock may count from 0 ("午後0時") or from 12.
            Self::Am => (hour <= 12).then_some(hour % 12),
            Self::Pm => (hour <= 12).then_some(hour % 12 + 12),
            Self::Span(from, before) => {
                let candidates = if hour <= 12 {
                    vec![hour % 12, hour % 12 + 12]
                } else if hour < 24 {
                    vec![hour]
                } else {
                    return None;
                };
                let inside = |hour: u32| {
                    if from < before {
                        (from..before).contains(&hour)
                    } else {
                        hour >= from || hour < before
                    }
                };
                // Around the clock, how far an hour is from the span.
                let distance = |hour: u32| {
                    let around = |a: u32, b: u32| (a + 24 - b) % 24;
                    if inside(hour) {
                        0
                    } else {
                        around(from, hour).min(around(hour, (before + 23) % 24))
                    }
                };
                candidates.into_iter().min_by_key(|hour| distance(*hour))
            }
        }
    }
}

/// What a date or a time is written with: both languages' words.
struct Lexicon {
    /// Month names of one word, with the month and whether the language
    /// may write the month before the day.
    months: Vec<(String, u32, bool)>,
    /// Words that begin a month's name but don't name it, as Czech "pro".
    not_months: Vec<String>,
    /// Whether "may" names a month only with its capital, as in English,
    /// where it is also a verb.
    capital_may: bool,
    weekdays: Vec<(Phrase, Weekday)>,
    /// Abbreviated weekdays, which count only beside a date ("Thu 22 Oct")
    /// unless `short_weekdays_alone`.
    short_weekdays: Vec<(Phrase, Weekday)>,
    short_weekdays_alone: bool,
    /// Words between a date's parts: the patterns' own ("de", "г") and
    /// English "of" and "the".
    fillers: Vec<String>,
    /// Relative days, with how many days after the message they are and
    /// whether a capital makes them a noun, as German "am Morgen".
    days: Vec<(Phrase, (i64, bool))>,
    /// Words that aren't the day after them, such as "la" before Spanish
    /// "mañana" (morning), or "guten" before "Morgen".
    not_days_after: Vec<(String, String)>,
    next_week: Vec<(Phrase, ())>,
    this_weekday: Vec<(Phrase, Weekday)>,
    next_weekday: Vec<(Phrase, Weekday)>,
    noon: Vec<(Phrase, ())>,
    midnight: Vec<(Phrase, ())>,
    periods_after: Vec<(Phrase, Hours)>,
    periods_before: Vec<(Phrase, Hours)>,
    hour_words: Vec<(Phrase, ())>,
    loose_hour_words: Vec<(Phrase, ())>,
    /// Words for "at", whether they are English, which leaves out "pm"
    /// for an afternoon hour ("at 3:30"), and whether their language
    /// capitalizes nouns, so "um 10 treffen" is a time and "um 10 Prozent"
    /// isn't.
    at: Vec<(Phrase, (bool, bool))>,
    to: Vec<(Phrase, ())>,
    /// The order of numeric dates, which `day_and_month` follows.
    order: [DatePart; 3],
    dotted_times: bool,
    spaced_dates: bool,
    /// Whether the reader's clock has 12 hours, as in the US, where "3:30"
    /// alone is in the afternoon.
    twelve_hour: bool,
    first_weekday: Weekday,
}

const WEEKDAYS: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];

/// After a number, the ordinal suffixes dates write: "3rd", "1er", "1º".
const ORDINALS: [&str; 7] = ["st", "nd", "rd", "th", "er", "º", "ª"];

/// English words after a number that make it a span of time, not a time.
const DURATIONS: [&str; 8] = [
    "hours", "hour", "hrs", "hr", "minutes", "minute", "mins", "min",
];

/// The words after a CJK date's year, month and day: 年月日, Chinese 号,
/// and Korean 년월일.
const CJK_YEAR: [&str; 2] = ["年", "년"];
const CJK_MONTH: [&str; 2] = ["月", "월"];
const CJK_DAY: [&str; 3] = ["日", "号", "일"];

impl Lexicon {
    fn new(formats: &DateFormats, language: &str) -> Self {
        let english =
            DateFormats::english(formats.hour_cycle).with_first_weekday(formats.first_weekday);
        let ui = phrases(language);
        let vocabularies: Vec<(&DateFormats, &Phrases)> = match ui {
            Some(phrases) => vec![(&english, &ENGLISH), (formats, phrases)],
            None => vec![(&english, &ENGLISH)],
        };
        let mut lexicon = Self {
            months: Vec::new(),
            not_months: Vec::new(),
            capital_may: true,
            weekdays: Vec::new(),
            short_weekdays: Vec::new(),
            short_weekdays_alone: false,
            fillers: vec!["of".to_owned(), "the".to_owned()],
            days: Vec::new(),
            not_days_after: Vec::new(),
            next_week: Vec::new(),
            this_weekday: Vec::new(),
            next_weekday: Vec::new(),
            noon: Vec::new(),
            midnight: Vec::new(),
            periods_after: Vec::new(),
            periods_before: Vec::new(),
            hour_words: Vec::new(),
            loose_hour_words: Vec::new(),
            at: Vec::new(),
            to: Vec::new(),
            order: formats.numeric_order(),
            dotted_times: false,
            spaced_dates: false,
            twelve_hour: formats.hour_cycle == super::HourCycle::Twelve,
            first_weekday: formats.first_weekday,
        };
        for (index, (formats, phrases)) in vocabularies.into_iter().enumerate() {
            let is_english = index == 0;
            let date = &formats.patterns[super::PatternKey::Date as usize].0;
            let position = |wanted: fn(&super::Field) -> bool| date.iter().position(wanted);
            let month_first = position(|field| {
                matches!(
                    field,
                    super::Field::Month(_) | super::Field::StandaloneMonth(_)
                )
            }) < position(|field| matches!(field, super::Field::Day(_)));
            for (name, month) in [
                &formats.months,
                &formats.abbreviated_months,
                &formats.standalone_months,
            ]
            .into_iter()
            .flat_map(|names| names.iter().map(String::as_str).zip(1..))
            .chain(phrases.month_forms.into_iter().zip(1..))
            {
                if let Some(Phrase(words)) = Phrase::new(name)
                    && let [word] = words.as_slice()
                    && !word.chars().any(is_cjk)
                {
                    if !is_english && word == "may" {
                        lexicon.capital_may = false;
                    }
                    lexicon.months.push((word.clone(), month, month_first));
                }
            }
            lexicon
                .not_months
                .extend(phrases.not_months.iter().map(|word| (*word).to_owned()));
            for (names, short) in [
                (&formats.weekdays, false),
                (&formats.abbreviated_weekdays, true),
            ] {
                for (name, weekday) in names.iter().zip(WEEKDAYS) {
                    if let Some(name) = Phrase::new(name) {
                        if short {
                            lexicon.short_weekdays.push((name, weekday));
                        } else {
                            lexicon.weekdays.push((name, weekday));
                        }
                    }
                }
            }
            for (form, weekday) in phrases.weekday_forms.iter().zip(WEEKDAYS) {
                if let Some(form) = Phrase::new(form) {
                    lexicon.weekdays.push((form, weekday));
                }
            }
            lexicon.short_weekdays_alone |= phrases.short_weekdays_alone;
            lexicon
                .fillers
                .extend(phrases.date_words.iter().map(|word| (*word).to_owned()));
            for key in [
                super::PatternKey::ShortDate,
                super::PatternKey::Date,
                super::PatternKey::WeekdayDate,
            ] {
                for field in &formats.patterns[key as usize].0 {
                    if let super::Field::Literal(literal) = field
                        && let Some(Phrase(words)) = Phrase::new(literal)
                    {
                        lexicon.fillers.extend(words);
                    }
                }
            }
            for (day, offset) in phrases.days.iter().zip(0..) {
                if let Some(day) = Phrase::new(day) {
                    lexicon.days.push((day, (offset, phrases.capital_nouns)));
                }
            }
            for (phrases, weekdays) in [
                (&phrases.this_weekday, &mut lexicon.this_weekday),
                (&phrases.next_weekday, &mut lexicon.next_weekday),
            ] {
                for (text, weekday) in phrases.iter().zip(WEEKDAYS) {
                    if let Some(text) = Phrase::new(text) {
                        weekdays.push((text, weekday));
                    }
                }
            }
            let add = |list: &mut Vec<(Phrase, ())>, texts: &[&str]| {
                list.extend(
                    texts
                        .iter()
                        .filter_map(|text| Phrase::new(text))
                        .map(|text| (text, ())),
                );
            };
            add(&mut lexicon.next_week, &[phrases.next_week]);
            add(&mut lexicon.noon, &[phrases.noon]);
            add(&mut lexicon.midnight, &[phrases.midnight]);
            add(&mut lexicon.hour_words, phrases.hour_words);
            add(&mut lexicon.loose_hour_words, phrases.loose_hour_words);
            add(&mut lexicon.to, phrases.to);
            lexicon.at.extend(phrases.at.iter().filter_map(|text| {
                Some((Phrase::new(text)?, (is_english, phrases.capital_nouns)))
            }));
            let periods = if phrases.periods_first {
                &mut lexicon.periods_before
            } else {
                &mut lexicon.periods_after
            };
            for (text, from, before) in phrases.periods {
                if let Some(text) = Phrase::new(text) {
                    periods.push((text, Hours::Span(*from, *before)));
                }
            }
            // AM and PM as the catalog writes them, before the hour where
            // its 12-hour pattern puts them there ("午後3:30").
            let time = &formats.patterns[super::PatternKey::Time12 as usize].0;
            let first = time
                .iter()
                .position(|field| matches!(field, super::Field::DayPeriod))
                < time
                    .iter()
                    .position(|field| matches!(field, super::Field::Hour(..)));
            let markers = if first {
                &mut lexicon.periods_before
            } else {
                &mut lexicon.periods_after
            };
            for (text, hours) in [(&formats.am, Hours::Am), (&formats.pm, Hours::Pm)] {
                if let Some(text) = Phrase::new(text) {
                    markers.push((text, hours));
                }
            }
            lexicon.dotted_times |= phrases.dotted_times;
            lexicon.spaced_dates |= phrases.spaced_dates;
            for (day, earlier) in phrases.not_days_after {
                lexicon.not_days_after.extend(
                    earlier
                        .iter()
                        .map(|earlier| ((*day).to_owned(), (*earlier).to_owned())),
                );
            }
        }
        // "a.m." and "p.m.", which parse_time reads too.
        for (text, hours) in [("a.m.", Hours::Am), ("p.m.", Hours::Pm)] {
            if let Some(text) = Phrase::new(text) {
                lexicon.periods_after.push((text, hours));
            }
        }
        lexicon
    }
}

/// A date read from the text, with the tokens it spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DateFound {
    first: NaiveDate,
    last: NaiveDate,
    /// 2 for a date written out, 1 for a day named after the message's,
    /// such as "tomorrow" or "Friday".
    weight: u32,
    from: usize,
    to: usize,
    /// A day and month alone ("10/22"), which could be a fraction or a
    /// score: it counts only with a time beside it.
    needs_time: bool,
}

/// A time read from the text, in minutes after midnight as written.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TimeFound {
    start: u32,
    /// Up to 24 hours; at or before `start` when it ends the next day.
    end: Option<u32>,
    /// The zone written after it, such as "CET" or "UTC+2".
    zone: Option<String>,
    from: usize,
    to: usize,
}

/// A day and month as written, before the year is known.
#[derive(Clone, Copy, Debug)]
struct Written {
    day: u32,
    month: u32,
    year: Option<i32>,
    /// The last day of a span within the month ("3–5 March").
    last_day: Option<u32>,
    to: usize,
}

/// One end of a time as written.
#[derive(Clone, Copy, Debug)]
struct Clock {
    /// As written, before any day period.
    hour: u32,
    minute: u32,
    period: Option<Hours>,
    /// Written so that it can only be a time: with minutes, a day period, an
    /// hour word or a word for "at". A bare number may only be one end of a
    /// range whose other end is a time.
    definite: bool,
    /// Written with an hour word that makes a time only with more, as "h"
    /// does: "14h" may be two hours, but "14h–16h" are times.
    loose: bool,
    /// A one-digit hour without a day period, which English writes for the
    /// afternoon ("at 3:30").
    afternoon: bool,
    /// Midnight, which ends a day.
    midnight: bool,
}

impl Clock {
    /// Minutes after midnight, with this period or another end's.
    fn minutes(&self, period: Option<Hours>) -> Option<u32> {
        if self.midnight {
            return Some(0);
        }
        let hour = match period {
            Some(period) => period.apply(self.hour)?,
            None if self.afternoon => self.hour + 12,
            None => self.hour,
        };
        (hour < 24 && self.minute < 60).then_some(hour * 60 + self.minute)
    }

    /// Minutes after midnight as the end of a range, where midnight ends
    /// the day.
    fn end_minutes(&self, period: Option<Hours>) -> Option<u32> {
        if self.midnight {
            Some(24 * 60)
        } else {
            self.minutes(period)
        }
    }
}

fn skip_marks(tokens: &[Token], mut at: usize, marks: &[char]) -> usize {
    while tokens
        .get(at)
        .is_some_and(|token| marks.iter().any(|mark| token.is_mark(*mark)))
    {
        at += 1;
    }
    at
}

/// A token right after the one before it, with no space between.
fn joined(tokens: &[Token], at: usize) -> Option<&Token> {
    tokens.get(at).filter(|token| !token.spaced)
}

/// The day `weekday` falls on at `today` or after.
fn on_or_after(today: NaiveDate, weekday: Weekday) -> NaiveDate {
    let ahead = (weekday.num_days_from_monday() + 7 - today.weekday().num_days_from_monday()) % 7;
    today + Duration::days(ahead.into())
}

/// The day `weekday` falls on in `today`'s week, or `weeks` weeks later.
fn in_week(today: NaiveDate, weekday: Weekday, first: Weekday, weeks: i64) -> NaiveDate {
    let into_week =
        |day: Weekday| (day.num_days_from_monday() + 7 - first.num_days_from_monday()) % 7;
    today - Duration::days(into_week(today.weekday()).into())
        + Duration::days(i64::from(into_week(weekday)) + 7 * weeks)
}

/// The year of a day and month written without one: the nearest to
/// `today`, as typed dates read.
fn nearest(today: NaiveDate, month: u32, day: u32) -> Option<NaiveDate> {
    (-1..=1)
        .filter_map(|offset| NaiveDate::from_ymd_opt(today.year() + offset, month, day))
        .min_by_key(|date| (*date - today).num_days().abs())
}

impl Lexicon {
    /// Every date and time in `tokens`, left to right; where both begin,
    /// the longer is read.
    fn scan(&self, tokens: &[Token], today: NaiveDate) -> (Vec<DateFound>, Vec<TimeFound>) {
        let (mut dates, mut times) = (Vec::new(), Vec::new());
        let mut at = 0;
        while at < tokens.len() {
            let date = self.date_at(tokens, at, today);
            match (date, self.time_at(tokens, at)) {
                (Some(date), Some(time)) if time.to > date.to => {
                    at = time.to;
                    times.push(time);
                }
                (Some(date), _) => {
                    at = date.to;
                    dates.push(date);
                }
                (None, Some(time)) => {
                    at = time.to;
                    times.push(time);
                }
                (None, None) => at += 1,
            }
        }
        (dates, times)
    }

    fn date_at(&self, tokens: &[Token], at: usize, today: NaiveDate) -> Option<DateFound> {
        [
            self.numeric_date(tokens, at, today),
            self.cjk_date(tokens, at, today),
            self.named_date(tokens, at, today),
            self.relative_day(tokens, at, today),
            self.weekday_date(tokens, at, today),
        ]
        .into_iter()
        .flatten()
        .reduce(|longest, found| {
            if found.to > longest.to {
                found
            } else {
                longest
            }
        })
    }

    /// "2026-10-22", "22.10.2026", "10/22/26", Czech "22. 10. 2026", and a
    /// day and month alone, "10/22" or German "22.10.", which needs a time
    /// or a weekday.
    fn numeric_date(&self, tokens: &[Token], at: usize, today: NaiveDate) -> Option<DateFound> {
        let first = tokens.get(at)?.number()?;
        let separator = match joined(tokens, at + 1)?.kind {
            Kind::Mark(mark @ ('-' | '/' | '.')) => mark,
            _ => return None,
        };
        // A part after its separator, or after a space too where the
        // language spaces dotted dates.
        let spaced = separator == '.' && self.spaced_dates;
        let part = |index: usize| {
            tokens
                .get(index)
                .filter(|token| !token.spaced || (spaced && token.line == tokens[at].line))
                .and_then(Token::number)
        };
        let second = part(at + 2)?;
        // Not inside a longer run of numbers, as versions and addresses are.
        let continues = |index: usize| {
            joined(tokens, index).is_some_and(|token| token.is_mark(separator))
                && joined(tokens, index + 1).is_some_and(|token| token.number().is_some())
        };
        if at >= 2
            && !tokens[at].spaced
            && matches!(tokens[at - 1].kind, Kind::Mark('-' | '/' | '.' | ':'))
            && tokens[at - 2].number().is_some()
        {
            return None;
        }
        let third = joined(tokens, at + 3)
            .filter(|token| token.is_mark(separator))
            .and_then(|_| part(at + 4));
        // Iran and Afghanistan count their own years, and only a full year
        // tells which calendar a date in Persian digits is from.
        let full_year = |number: Number| number.digits == 4;
        if first.zero == '۰' && !full_year(first) && !third.is_some_and(full_year) {
            return None;
        }
        if let Some(third) = third {
            if continues(at + 5) {
                return None;
            }
            let (year, month, day) = if first.digits == 4 {
                (first, second, third)
            } else if first.digits <= 2 && second.digits <= 2 && matches!(third.digits, 2 | 4) {
                let (month, day) = self.day_and_month(first, second, separator)?;
                (third, month, day)
            } else {
                return None;
            };
            if month.digits > 2 || day.digits > 2 {
                return None;
            }
            let year = match year.digits {
                4 => year.value as i32,
                // ICU: within 80 years before and 20 years after.
                _ => {
                    let earliest = today.year() - 80;
                    let year = earliest - earliest.rem_euclid(100) + year.value as i32;
                    if year < earliest { year + 100 } else { year }
                }
            };
            let date = NaiveDate::from_ymd_opt(year, month.value, day.value)?;
            return Some(DateFound {
                first: date,
                last: date,
                weight: 2,
                from: at,
                to: at + 5,
                needs_time: false,
            });
        }
        if first.digits > 2 || second.digits > 2 || separator == '-' {
            return None;
        }
        // Dotted, only with the dot German, Danish and others end it with.
        let mut to = at + 3;
        if separator == '.' {
            if !joined(tokens, to).is_some_and(|token| token.is_mark('.')) {
                return None;
            }
            to += 1;
        }
        if joined(tokens, at + 3).is_some_and(|token| token.is_mark(':')) {
            return None;
        }
        let (month, day) = self.day_and_month(first, second, separator)?;
        let date = nearest(today, month.value, day.value)?;
        let weekday_before = (at.saturating_sub(3)..at).any(|index| {
            longest(&self.weekdays, tokens, index)
                .or_else(|| longest(&self.short_weekdays, tokens, index))
                .is_some_and(|(_, end)| skip_marks(tokens, end, &[',', '.']) == at)
        });
        // "1/2" alone is more likely half of something.
        if !weekday_before && first.digits == 1 && second.digits == 1 {
            return None;
        }
        Some(DateFound {
            first: date,
            last: date,
            weight: 2,
            from: at,
            to,
            needs_time: !weekday_before,
        })
    }

    /// Which of two numbers is the month and which the day: as their digits
    /// or the language order them, or the other way round when only that is
    /// a date. Dotted dates put the day first, as German "22.12." does,
    /// unless the language writes the year first, as Korean "12. 22." does.
    fn day_and_month(
        &self,
        first: Number,
        second: Number,
        separator: char,
    ) -> Option<(Number, Number)> {
        let order = first.date_order(self.order);
        let position = |part| order.iter().position(|candidate| *candidate == part);
        let day_first = position(DatePart::Day) < position(DatePart::Month)
            || (separator == '.' && order[0] != DatePart::Year);
        let (month, day) = if day_first {
            (second, first)
        } else {
            (first, second)
        };
        let fits = |month: Number, day: Number| {
            (1..=12).contains(&month.value) && (1..=31).contains(&day.value)
        };
        if fits(month, day) {
            Some((month, day))
        } else if fits(day, month) {
            Some((day, month))
        } else {
            None
        }
    }

    /// "2026年10月22日", "10月22日", Chinese "10月22号", Korean "10월 22일",
    /// and a span ending "～24日".
    fn cjk_date(&self, tokens: &[Token], at: usize, today: NaiveDate) -> Option<DateFound> {
        let word = |index: usize, words: &[&str]| {
            tokens
                .get(index)
                .and_then(Token::word)
                .is_some_and(|word| words.contains(&word))
        };
        let month_day = |at: usize| -> Option<(u32, u32, usize)> {
            let month = tokens.get(at)?.number()?;
            if !word(at + 1, &CJK_MONTH) {
                return None;
            }
            let day = tokens.get(at + 2)?.number()?;
            word(at + 3, &CJK_DAY).then_some((month.value, day.value, at + 4))
        };
        let first = tokens.get(at)?.number()?;
        let (year, (month, day, mut to)) = if first.digits == 4 && word(at + 1, &CJK_YEAR) {
            (Some(first.value as i32), month_day(at + 2)?)
        } else {
            (None, month_day(at)?)
        };
        let start = match year {
            Some(year) => NaiveDate::from_ymd_opt(year, month, day)?,
            None => nearest(today, month, day)?,
        };
        let mut last = start;
        let after = if tokens
            .get(to)
            .is_some_and(|token| token.is_mark('~') || token.is_mark('-'))
        {
            Some(to + 1)
        } else {
            longest(&self.to, tokens, to).map(|(_, end)| end)
        };
        if let Some(after) = after {
            let end = month_day(after).or_else(|| {
                let day = tokens.get(after)?.number()?;
                word(after + 1, &CJK_DAY).then_some((month, day.value, after + 2))
            });
            if let Some((end_month, end_day, end)) = end {
                let year = start.year() + i32::from(end_month < start.month());
                if let Some(date) = NaiveDate::from_ymd_opt(year, end_month, end_day)
                    && date > start
                {
                    (last, to) = (date, end);
                }
            }
        }
        Some(DateFound {
            first: start,
            last,
            weight: 2,
            from: at,
            to,
            needs_time: false,
        })
    }

    /// The month a word names, if it names one; a word of three letters or
    /// more may begin its name ("Sept"). With `month_first`, only a
    /// language that writes the month before the day counts.
    fn month(&self, token: &Token, month_first: bool) -> Option<u32> {
        let word = token.word()?;
        if (word == "may" && self.capital_may && !token.capital)
            || self.not_months.iter().any(|not| not == word)
        {
            return None;
        }
        let names = || {
            self.months
                .iter()
                .filter(move |(_, _, first)| *first || !month_first)
        };
        if let Some((_, month, _)) = names().find(|(name, _, _)| name == word) {
            return Some(*month);
        }
        if word.chars().count() < 3 {
            return None;
        }
        let mut months = names()
            .filter(|(name, _, _)| name.starts_with(word))
            .map(|(_, month, _)| *month);
        let month = months.next()?;
        months.all(|other| other == month).then_some(month)
    }

    /// A day of the month and what follows it: an ordinal, the dot German
    /// writes, and a span's last day.
    fn day_number(&self, tokens: &[Token], at: usize) -> Option<(u32, Option<u32>, usize)> {
        let day = tokens
            .get(at)?
            .number()
            .filter(|day| day.digits <= 2 && (1..=31).contains(&day.value))?;
        let after_day = |mut at: usize| {
            if joined(tokens, at)
                .and_then(Token::word)
                .is_some_and(|word| ORDINALS.contains(&word))
            {
                at += 1;
            }
            if joined(tokens, at).is_some_and(|token| token.is_mark('.')) {
                at += 1;
            }
            at
        };
        let to = after_day(at + 1);
        // "3–5" ends a span of days unless it's a span of hours, "3-5pm".
        let hours_follow = |at: usize| {
            let minutes = joined(tokens, at + 1)
                .and_then(Token::number)
                .is_some_and(|minutes| minutes.digits == 2);
            joined(tokens, at).is_some_and(|token| token.is_mark(':') || token.is_mark('.'))
                && minutes
                || longest(&self.periods_after, tokens, at).is_some()
                || longest(&self.hour_words, tokens, at).is_some()
                || longest(&self.loose_hour_words, tokens, at).is_some()
        };
        if tokens.get(to).is_some_and(|token| token.is_mark('-'))
            && let Some(last) = tokens
                .get(to + 1)
                .and_then(Token::number)
                .filter(|last| last.digits <= 2 && last.value > day.value && last.value <= 31)
            && !hours_follow(to + 2)
        {
            return Some((day.value, Some(last.value), after_day(to + 2)));
        }
        Some((day.value, None, to))
    }

    /// A year of four digits after a date, past a comma or filler words.
    fn year(&self, tokens: &[Token], mut at: usize) -> Option<(i32, usize)> {
        loop {
            at = skip_marks(tokens, at, &[',', '.']);
            match tokens.get(at).and_then(Token::word) {
                Some(word) if self.fillers.iter().any(|filler| filler == word) => at += 1,
                _ => break,
            }
        }
        let year = tokens.get(at)?.number().filter(|year| year.digits == 4)?;
        Some((year.value as i32, at + 1))
    }

    fn skip_fillers(&self, tokens: &[Token], mut at: usize) -> usize {
        while let Some(word) = tokens.get(at).and_then(Token::word)
            && self.fillers.iter().any(|filler| filler == word)
        {
            at += 1;
        }
        at
    }

    /// "22 October 2026", "22. Oktober", "3rd of March", "22 de octubre de
    /// 2026", "3–5 March".
    fn day_first(&self, tokens: &[Token], at: usize) -> Option<Written> {
        let (day, last_day, after) = self.day_number(tokens, at)?;
        let at_month = self.skip_fillers(tokens, after);
        let month = self.month(tokens.get(at_month)?, false)?;
        let mut to = skip_marks(tokens, at_month + 1, &['.']).min(at_month + 2);
        let year = self.year(tokens, to).map(|(year, end)| {
            to = end;
            year
        });
        Some(Written {
            day,
            month,
            year,
            last_day,
            to,
        })
    }

    /// "October 22, 2026", "Oct 22nd", "March 3–5".
    fn month_first(&self, tokens: &[Token], at: usize) -> Option<Written> {
        let month = self.month(tokens.get(at)?, true)?;
        let at_day = skip_marks(tokens, at + 1, &['.']).min(at + 2);
        let (day, last_day, mut to) = self.day_number(tokens, self.skip_fillers(tokens, at_day))?;
        let year = self.year(tokens, to).map(|(year, end)| {
            to = end;
            year
        });
        Some(Written {
            day,
            month,
            year,
            last_day,
            to,
        })
    }

    fn written(&self, tokens: &[Token], at: usize) -> Option<Written> {
        match (self.day_first(tokens, at), self.month_first(tokens, at)) {
            (Some(day_first), Some(month_first)) if month_first.to > day_first.to => {
                Some(month_first)
            }
            (Some(day_first), _) => Some(day_first),
            (None, month_first) => month_first,
        }
    }

    /// A date with its month's name, after an optional weekday ("Thu, 22
    /// Oct 2026"), and a span to another ("March 30 – April 2").
    fn named_date(&self, tokens: &[Token], at: usize, today: NaiveDate) -> Option<DateFound> {
        let start = longest(&self.weekdays, tokens, at)
            .or_else(|| longest(&self.short_weekdays, tokens, at))
            .map_or(at, |(_, end)| {
                self.skip_fillers(tokens, skip_marks(tokens, end, &[',', '.']))
            });
        let first = self.written(tokens, start)?;
        let joiner = if tokens
            .get(first.to)
            .is_some_and(|token| token.is_mark('-') || token.is_mark('~'))
        {
            Some(first.to + 1)
        } else {
            longest(&self.to, tokens, first.to).map(|(_, end)| end)
        };
        let second = joiner
            .filter(|_| first.last_day.is_none())
            .and_then(|at| self.written(tokens, at))
            .filter(|second| second.last_day.is_none());
        let year = first.year.or(second.and_then(|second| second.year));
        let start_date = match year {
            Some(year) => NaiveDate::from_ymd_opt(year, first.month, first.day)?,
            None => nearest(today, first.month, first.day)?,
        };
        let (mut last, mut to) = (start_date, first.to);
        if let Some(last_day) = first.last_day {
            last = start_date.with_day(last_day)?;
        } else if let Some(second) = second {
            let year = match second.year {
                Some(year) => year,
                None => start_date.year() + i32::from(second.month < start_date.month()),
            };
            if let Some(date) = NaiveDate::from_ymd_opt(year, second.month, second.day)
                && date > start_date
            {
                (last, to) = (date, second.to);
            }
        }
        Some(DateFound {
            first: start_date,
            last,
            weight: 2,
            from: at,
            to,
            needs_time: false,
        })
    }

    /// "today", "tomorrow", "übermorgen", but not Spanish "la mañana"
    /// (the morning) or German "Guten Morgen".
    fn relative_day(&self, tokens: &[Token], at: usize, today: NaiveDate) -> Option<DateFound> {
        let ((offset, capital_noun), to) = longest(&self.days, tokens, at)?;
        let token = &tokens[at];
        let word = token.word()?;
        let guarded: Vec<&str> = self
            .not_days_after
            .iter()
            .filter(|(day, _)| day == word)
            .map(|(_, earlier)| earlier.as_str())
            .collect();
        if !guarded.is_empty() {
            let earlier = at
                .checked_sub(1)
                .and_then(|index| tokens.get(index))
                .filter(|earlier| earlier.line == token.line)
                .and_then(Token::word);
            if earlier.is_some_and(|earlier| guarded.contains(&earlier)) {
                return None;
            }
            // A greeting: "Morgen!", "Morgen, Pat".
            let greeting = match tokens.get(to) {
                Some(next) if next.is_mark('!') => true,
                Some(next) if next.is_mark(',') => tokens
                    .get(to + 1)
                    .is_some_and(|name| name.capital && name.line == token.line),
                _ => false,
            };
            if token.starts_sentence && greeting {
                return None;
            }
        }
        if capital_noun && token.capital && !token.starts_sentence {
            return None;
        }
        let date = today + Duration::days(offset);
        Some(DateFound {
            first: date,
            last: date,
            weight: 1,
            from: at,
            to,
            needs_time: false,
        })
    }

    /// A weekday: "this Friday" in this week, "next Friday" and "Friday
    /// next week" in the next, and "Friday" alone on the next Friday, or
    /// the message's day when it's a Friday.
    fn weekday_date(&self, tokens: &[Token], at: usize, today: NaiveDate) -> Option<DateFound> {
        let first = self.first_weekday;
        let (date, to) = if let Some((weekday, to)) = longest(&self.next_weekday, tokens, at) {
            (in_week(today, weekday, first, 1), to)
        } else if let Some((weekday, to)) = longest(&self.this_weekday, tokens, at) {
            (in_week(today, weekday, first, 0), to)
        } else {
            let (weekday, to) = longest(&self.weekdays, tokens, at).or_else(|| {
                self.short_weekdays_alone
                    .then(|| longest(&self.short_weekdays, tokens, at))
                    .flatten()
            })?;
            let next_week_near = (at.saturating_sub(6)..at)
                .filter_map(|index| longest(&self.next_week, tokens, index))
                .any(|(_, end)| end <= at && at - end <= 2)
                || (to..to + 3).any(|index| longest(&self.next_week, tokens, index).is_some());
            if next_week_near {
                (in_week(today, weekday, first, 1), to)
            } else {
                (on_or_after(today, weekday), to)
            }
        };
        Some(DateFound {
            first: date,
            last: date,
            weight: 1,
            from: at,
            to,
            needs_time: false,
        })
    }
}

impl Lexicon {
    /// A time, or a range of two, with the zone written after it.
    fn time_at(&self, tokens: &[Token], at: usize) -> Option<TimeFound> {
        let (first, mut to) = self.clock_at(tokens, at)?;
        let mut start = first.minutes(first.period);
        let mut end = None;
        let joiner = if tokens
            .get(to)
            .is_some_and(|token| token.is_mark('-') || token.is_mark('~'))
        {
            Some(to + 1)
        } else {
            longest(&self.to, tokens, to).map(|(_, end)| end)
        };
        if let Some((second, after)) = joiner.and_then(|joiner| self.clock_at(tokens, joiner))
            && (first.definite || second.definite || (first.loose && second.loose))
        {
            const HALF_DAY: u32 = 12 * 60;
            // An end without a day period takes the other's, in the half of
            // the day that keeps the range in order: "2–4 pm", "11–1 pm",
            // "11 am – 1".
            let (from, until) = match (first.period, second.period) {
                (None, Some(period)) if !first.midnight => {
                    let until = second.end_minutes(Some(period));
                    let from = first.minutes(Some(period)).map(|from| match until {
                        Some(until) if from > until && from >= HALF_DAY => from - HALF_DAY,
                        _ => from,
                    });
                    (from, until)
                }
                (Some(period), None) if !second.midnight => {
                    let from = first.minutes(Some(period));
                    let until = second.minutes(Some(period)).map(|until| match from {
                        Some(from) if until <= from && until < HALF_DAY => until + HALF_DAY,
                        _ => until,
                    });
                    (from, until)
                }
                _ => (
                    first.minutes(first.period),
                    second.end_minutes(second.period),
                ),
            };
            if let (Some(from), Some(until)) = (from, until) {
                (start, end, to) = (Some(from), Some(until), after);
            }
        }
        if end.is_none() && !first.definite {
            return None;
        }
        let start = start?;
        if tokens
            .get(to)
            .and_then(Token::word)
            .is_some_and(|word| DURATIONS.contains(&word))
        {
            return None;
        }
        let (zone, to) = match self.zone_at(tokens, to) {
            Some((zone, end)) => (Some(zone), end),
            None => (None, to),
        };
        Some(TimeFound {
            start,
            end,
            zone,
            from: at,
            to,
        })
    }

    /// One time: "15:30", "3:30 pm", "3pm", "15 Uhr", "14h30", "午後3時",
    /// "下午3点半", "noon", or after a word for "at", "at 10". A bare hour
    /// comes back too, as one end of a range.
    fn clock_at(&self, tokens: &[Token], at: usize) -> Option<(Clock, usize)> {
        let mut index = at;
        let (mut after_at, mut english, mut capital_nouns) = (false, false, false);
        if tokens.get(index).is_some_and(|token| token.is_mark('@')) {
            (index, after_at, english) = (index + 1, true, true);
        } else if let Some(((is_english, nouns), end)) = longest(&self.at, tokens, index) {
            // Past the dot of an abbreviation, Danish "kl.".
            let end = skip_marks(tokens, end, &['.']).min(end + 1);
            (index, after_at, english, capital_nouns) = (end, true, is_english, nouns);
        }
        let noon = Clock {
            hour: 12,
            minute: 0,
            period: None,
            definite: true,
            loose: false,
            afternoon: false,
            midnight: false,
        };
        if let Some((_, end)) =
            longest(&self.noon, tokens, index).filter(|_| !hyphenated(tokens, index))
        {
            return Some((noon, end));
        }
        if let Some((_, end)) =
            longest(&self.midnight, tokens, index).filter(|_| !hyphenated(tokens, index))
        {
            return Some((
                Clock {
                    hour: 0,
                    midnight: true,
                    ..noon
                },
                end,
            ));
        }
        let mut period = None;
        if let Some((hours, end)) = longest(&self.periods_before, tokens, index) {
            (period, index) = (Some(hours), end);
        }
        let hour = tokens
            .get(index)?
            .number()
            .filter(|hour| hour.digits <= 2)?;
        let mut clock = Clock {
            hour: hour.value,
            minute: 0,
            period,
            definite: period.is_some(),
            loose: false,
            afternoon: false,
            midnight: false,
        };
        index += 1;
        let two_digits = |index: usize| {
            joined(tokens, index)
                .and_then(Token::number)
                .filter(|minute| minute.digits == 2)
        };
        let mut minutes = false;
        let mut dotted = false;
        if joined(tokens, index).is_some_and(|token| token.is_mark(':'))
            && let Some(minute) = two_digits(index + 1)
        {
            (clock.minute, minutes, index) = (minute.value, true, index + 2);
            // Seconds, which a meeting doesn't need.
            if joined(tokens, index).is_some_and(|token| token.is_mark(':'))
                && two_digits(index + 1).is_some()
            {
                index += 2;
            }
        } else if joined(tokens, index).is_some_and(|token| token.is_mark('.'))
            && let Some(minute) = two_digits(index + 1)
        {
            (clock.minute, minutes, dotted, index) = (minute.value, true, true, index + 2);
        }
        let mut hour_word = false;
        if let Some((_, end)) = longest(&self.hour_words, tokens, index) {
            (hour_word, index) = (true, end);
            // "3時30分", "3点半", "3시 30분", "3시 반".
            if !minutes {
                if let Some(minute) = tokens
                    .get(index)
                    .and_then(Token::number)
                    .filter(|minute| minute.digits <= 2)
                    && tokens
                        .get(index + 1)
                        .and_then(Token::word)
                        .is_some_and(|word| ["分", "분"].contains(&word))
                {
                    (clock.minute, minutes, index) = (minute.value, true, index + 2);
                } else if half_past(tokens, index) {
                    (clock.minute, minutes, index) = (30, true, index + 1);
                }
            }
            // "3時間" and "3시간" are three hours.
            if joined(tokens, index)
                .and_then(Token::word)
                .is_some_and(|word| ["間", "간"].contains(&word))
            {
                return None;
            }
        } else if let Some((_, end)) = longest(&self.loose_hour_words, tokens, index) {
            index = end;
            // "14h30", "14 h 30".
            if !minutes
                && let Some(minute) = tokens
                    .get(index)
                    .and_then(Token::number)
                    .filter(|minute| minute.digits == 2)
            {
                (clock.minute, minutes, index) = (minute.value, true, index + 1);
            }
            clock.loose = true;
            hour_word = minutes || after_at;
        }
        // A day period that fits the hour: German "16 Uhr am Freitag" is on
        // Friday, not in the morning.
        if clock.period.is_none()
            && let Some((hours, end)) = longest(&self.periods_after, tokens, index)
                .filter(|(hours, _)| hours.apply(clock.hour).is_some())
                .filter(|(hours, _)| !(hour_word && matches!(hours, Hours::Am | Hours::Pm)))
        {
            (clock.period, index) = (Some(hours), end);
        } else if clock.period.is_none()
            && let Some((_, end)) = longest(&self.noon, tokens, index)
        {
            // "12 noon".
            (clock.period, index) = (Some(Hours::Span(12, 13)), end);
        }
        // A dotted time is one only where the language writes them so, or
        // with something else that makes it one: "3.30 pm", "14.30 Uhr".
        if dotted && !(self.dotted_times || hour_word || clock.period.is_some() || after_at) {
            return None;
        }
        clock.definite |= hour_word || clock.period.is_some() || minutes;
        if after_at && !clock.definite {
            clock.definite = self.clause_ends(tokens, index)
                || (capital_nouns
                    && tokens
                        .get(index)
                        .is_some_and(|token| token.word().is_some() && !token.capital));
        }
        if clock.period.is_none() && !hour_word {
            clock.afternoon = english_afternoon(hour, english || self.twelve_hour);
        }
        if clock.minutes(clock.period).is_none() && !(clock.hour == 24 && clock.minute == 0) {
            return None;
        }
        if clock.hour == 24 {
            clock = Clock {
                hour: 0,
                midnight: true,
                ..clock
            };
        }
        Some((clock, index))
    }

    /// Whether a bare hour after a word for "at" ends there: "at 10." or
    /// "at 10 tomorrow", but not "at 10 people".
    fn clause_ends(&self, tokens: &[Token], at: usize) -> bool {
        let Some(token) = tokens.get(at) else {
            return true;
        };
        if token.line != tokens[at - 1].line {
            return true;
        }
        match &token.kind {
            // The dot of an ordinal, as in Czech "v 5. třídě" (in the fifth
            // grade), ends no sentence.
            Kind::Mark('.')
                if !token.spaced
                    && tokens.get(at + 1).is_some_and(|next| {
                        next.line == token.line && next.word().is_some() && !next.capital
                    }) =>
            {
                false
            }
            Kind::Mark(mark) => matches!(mark, ',' | '.' | ';' | '!' | '?' | ')' | '-' | '~'),
            Kind::Number(_) => false,
            Kind::Word(word) => {
                ["on", "in", "and", "or"].contains(&word.as_str())
                    || self.date_word(tokens, at)
                    || longest(&self.to, tokens, at).is_some()
            }
        }
    }

    /// Whether a date begins at `at` with a word: a month, a weekday, a
    /// relative day or next week.
    fn date_word(&self, tokens: &[Token], at: usize) -> bool {
        tokens
            .get(at)
            .is_some_and(|token| self.month(token, false).is_some())
            || longest(&self.weekdays, tokens, at).is_some()
            || longest(&self.short_weekdays, tokens, at).is_some()
            || longest(&self.days, tokens, at).is_some()
            || longest(&self.next_week, tokens, at).is_some()
            || longest(&self.next_weekday, tokens, at).is_some()
            || longest(&self.this_weekday, tokens, at).is_some()
    }

    /// The zone after a time: "CET", "(UTC+01:00)", "GMT-5", "+0200". A
    /// word in capitals that a date begins with, as "TODAY" in a subject in
    /// capitals, isn't one.
    fn zone_at(&self, tokens: &[Token], at: usize) -> Option<(String, usize)> {
        let bracketed = tokens.get(at).is_some_and(|token| token.is_mark('('));
        let mut index = at + usize::from(bracketed);
        let token = tokens.get(index)?;
        if token.line != tokens[at.saturating_sub(1)].line {
            return None;
        }
        let mut zone = String::new();
        match &token.kind {
            Kind::Word(word) if ["utc", "gmt", "ut"].contains(&word.as_str()) => {
                zone.push_str(&word.to_ascii_uppercase());
                index += 1;
                let sign = joined(tokens, index).and_then(|token| match token.kind {
                    Kind::Mark(sign @ ('+' | '-')) => Some(sign),
                    _ => None,
                });
                if let Some(sign) = sign
                    && let Some(hours) = joined(tokens, index + 1).and_then(Token::number)
                {
                    zone.push(sign);
                    zone.push_str(&format!("{:0width$}", hours.value, width = hours.digits));
                    index += 2;
                    if joined(tokens, index).is_some_and(|token| token.is_mark(':'))
                        && let Some(minutes) = joined(tokens, index + 1).and_then(Token::number)
                    {
                        zone.push_str(&format!(":{:02}", minutes.value));
                        index += 2;
                    }
                }
            }
            Kind::Word(word)
                if token.upper
                    && word.is_ascii()
                    && (2..=5).contains(&word.len())
                    && !self.date_word(tokens, index) =>
            {
                zone.push_str(&word.to_ascii_uppercase());
                index += 1;
            }
            Kind::Mark(sign @ ('+' | '-')) if token.spaced || bracketed => {
                let offset = joined(tokens, index + 1)?
                    .number()
                    .filter(|offset| offset.digits == 4)?;
                zone.push(*sign);
                zone.push_str(&format!("{:04}", offset.value));
                index += 2;
            }
            _ => return None,
        }
        if bracketed {
            if !tokens.get(index).is_some_and(|token| token.is_mark(')')) {
                return None;
            }
            index += 1;
        }
        Some((zone, index))
    }
}

/// Whether the word at `at` after an hour word is half past it: "半", or
/// Korean "반" alone or before a particle, as in "3시 반에", but not the
/// start of another word, as in "3시 반드시" (surely at three).
fn half_past(tokens: &[Token], at: usize) -> bool {
    // 에 (at), 부터 (from), 까지 (until), 쯤 (about), 이 and 입니다 (is),
    // and 으로 (to).
    const PARTICLES: [&str; 7] = ["에", "부터", "까지", "쯤", "이", "입니다", "으로"];
    match tokens.get(at).and_then(Token::word) {
        Some("半") => true,
        Some("반") => {
            // The syllables joined after it, enough for the longest particle.
            let rest: String = (at + 1..at + 4)
                .map_while(|index| joined(tokens, index).and_then(Token::word))
                .take_while(|word| word.chars().all(is_hangul))
                .collect();
            rest.is_empty() || PARTICLES.iter().any(|particle| rest.starts_with(particle))
        }
        _ => false,
    }
}

/// An hour from 1 to 6 written with one digit and no day period, which
/// English mail means in the afternoon: "at 3:30" is not at night.
fn english_afternoon(hour: Number, english: bool) -> bool {
    english && hour.digits == 1 && (1..=6).contains(&hour.value)
}

/// Whether the word at `at` ends a hyphenated word, as "midi" does in
/// French "après-midi" (afternoon).
fn hyphenated(tokens: &[Token], at: usize) -> bool {
    at >= 2
        && !tokens[at].spaced
        && tokens[at - 1].is_mark('-')
        && !tokens[at - 1].spaced
        && tokens[at - 2].word().is_some()
}

/// The date the message most likely proposes, with its time: a date
/// written out before a relative one, one with a time before one without,
/// then the subject's, then the first.
fn choose(
    tokens: &[Token],
    dates: &[DateFound],
    times: &[TimeFound],
    sent: NaiveDateTime,
    local: &dyn Fn(i64) -> Option<NaiveDateTime>,
) -> Option<FoundTime> {
    let today = sent.date();
    let latest = today + Duration::days(MOST_DAYS_AHEAD);
    let candidates: Vec<(&DateFound, Option<&TimeFound>)> = dates
        .iter()
        .enumerate()
        .filter(|(_, date)| (today..=latest).contains(&date.first))
        .map(|(index, date)| (date, nearest_time(tokens, dates, index, times)))
        .filter(|(date, time)| !date.needs_time || time.is_some())
        .collect();
    let best = candidates.iter().max_by_key(|(date, time)| {
        (
            date.weight + if time.is_some() { 2 } else { 0 },
            tokens[date.from].subject,
            std::cmp::Reverse(date.from),
        )
    });
    if let Some((date, time)) = best {
        // A time given with the same day elsewhere: "Friday" in the subject,
        // "Friday at 3pm" in the text.
        let time = time.or_else(|| {
            candidates
                .iter()
                .find(|(other, time)| other.first == date.first && time.is_some())
                .and_then(|(_, time)| *time)
        });
        return resolve(date.first, date.last, time, local);
    }
    // A time alone is on the message's day, or the next if it was past.
    let time = times
        .iter()
        .min_by_key(|time| (!tokens[time.from].subject, time.from))?;
    let on = |day: NaiveDate| match resolve(day, day, Some(time), local)? {
        found @ FoundTime::At { .. } => Some(found),
        // Without its zone, nothing is left to go by.
        FoundTime::Days { .. } => None,
    };
    match on(today)? {
        FoundTime::At { start, .. } if start <= sent => on(today.succ_opt()?),
        found => Some(found),
    }
}

/// The time written nearest the date `dates[index]`, after it or before it
/// on its line, or first on the next line, as a "Time:" line under a "Date:"
/// line, when no other date stands between them.
fn nearest_time<'t>(
    tokens: &[Token],
    dates: &[DateFound],
    index: usize,
    times: &'t [TimeFound],
) -> Option<&'t TimeFound> {
    let date = &dates[index];
    let line = tokens[date.from].line;
    // Dates and times are in the order of the text and don't overlap.
    let next_date = dates.get(index + 1).map_or(usize::MAX, |next| next.from);
    let previous_date = index
        .checked_sub(1)
        .map_or(0, |previous| dates[previous].to);
    let after_at = times.partition_point(|time| time.from < date.to);
    let after = times
        .get(after_at)
        .filter(|time| time.to <= next_date)
        .and_then(|time| {
            let time_line = tokens[time.from].line;
            if time_line == line {
                Some((time.from - date.to, time))
            } else {
                // The next line, at most three tokens in.
                let starts_line = (time.from.saturating_sub(3)..=time.from).any(|at| {
                    tokens[at].line == line + 1
                        && (at == 0 || tokens[at - 1].line != tokens[at].line)
                });
                (line > 0 && time_line == line + 1 && starts_line).then_some((NEAR, time))
            }
        });
    let before = after_at
        .checked_sub(1)
        .map(|at| &times[at])
        .filter(|time| time.from >= previous_date && tokens[time.from].line == line)
        .map(|time| (date.from - time.to, time));
    after
        .into_iter()
        .map(|(distance, time)| (distance, false, time))
        .chain(before.map(|(distance, time)| (distance, true, time)))
        .filter(|(distance, _, _)| *distance <= NEAR)
        .min_by_key(|(distance, before, _)| (*distance, *before))
        .map(|(_, _, time)| time)
}

/// The found days at the time, in local time when its zone is written.
fn resolve(
    first: NaiveDate,
    last: NaiveDate,
    time: Option<&TimeFound>,
    local: &dyn Fn(i64) -> Option<NaiveDateTime>,
) -> Option<FoundTime> {
    let days = FoundTime::Days { first, last };
    let Some(time) = time else {
        return Some(days);
    };
    let clock = |minutes: u32| NaiveTime::from_hms_opt(minutes / 60, minutes % 60, 0);
    let start = first.and_time(clock(time.start)?);
    let end = match time.end {
        Some(end) => {
            let day = if last > first {
                last
            } else if end <= time.start || end >= 24 * 60 {
                first.succ_opt()?
            } else {
                first
            };
            Some(day.and_time(clock(end % (24 * 60))?))
        }
        None => None,
    };
    let offset = match time.zone.as_deref().map(|zone| written_zone(zone, start)) {
        Some(Some(WrittenZone::Offset(offset))) => offset,
        // A time in an unknown zone is no time to put in a calendar.
        Some(Some(WrittenZone::Ambiguous)) => return Some(days),
        _ => {
            return Some(FoundTime::At { start, end });
        }
    };
    let to_local = |wall: NaiveDateTime| {
        let utc = wall - Duration::seconds(offset.into());
        local(utc.and_utc().timestamp())
    };
    Some(FoundTime::At {
        start: to_local(start)?,
        end: match end {
            Some(end) => Some(to_local(end)?),
            None => None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::super::{English, HourCycle, JoinKey, MonthForm, PatternKey, Vocabulary};
    use super::*;

    /// A language's names from CLDR 49, with the patterns its catalog in
    /// lang/ has.
    struct Cldr {
        months: [&'static str; 12],
        abbreviated_months: [&'static str; 12],
        weekdays: [&'static str; 7],
        abbreviated_weekdays: [&'static str; 7],
        day_periods: (&'static str, &'static str),
        patterns: &'static [(PatternKey, &'static str)],
    }

    impl Vocabulary for Cldr {
        fn month(&self, form: MonthForm, month: u32) -> String {
            let names = match form {
                MonthForm::Abbreviated => &self.abbreviated_months,
                MonthForm::Wide | MonthForm::Standalone => &self.months,
            };
            names[month as usize - 1].to_owned()
        }

        fn weekday(&self, abbreviated: bool, days_from_monday: u32) -> String {
            let names = if abbreviated {
                &self.abbreviated_weekdays
            } else {
                &self.weekdays
            };
            names[days_from_monday as usize].to_owned()
        }

        fn day_period(&self, pm: bool) -> String {
            if pm {
                self.day_periods.1
            } else {
                self.day_periods.0
            }
            .to_owned()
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
            English.join(key)
        }
    }

    const ARABIC: Cldr = Cldr {
        months: [
            "يناير",
            "فبراير",
            "مارس",
            "أبريل",
            "مايو",
            "يونيو",
            "يوليو",
            "أغسطس",
            "سبتمبر",
            "أكتوبر",
            "نوفمبر",
            "ديسمبر",
        ],
        abbreviated_months: [
            "يناير",
            "فبراير",
            "مارس",
            "أبريل",
            "مايو",
            "يونيو",
            "يوليو",
            "أغسطس",
            "سبتمبر",
            "أكتوبر",
            "نوفمبر",
            "ديسمبر",
        ],
        weekdays: [
            "الاثنين",
            "الثلاثاء",
            "الأربعاء",
            "الخميس",
            "الجمعة",
            "السبت",
            "الأحد",
        ],
        abbreviated_weekdays: [
            "الاثنين",
            "الثلاثاء",
            "الأربعاء",
            "الخميس",
            "الجمعة",
            "السبت",
            "الأحد",
        ],
        day_periods: ("ص", "م"),
        patterns: &[
            (PatternKey::Date, "dd\u{200f}/MM\u{200f}/y"),
            (PatternKey::ShortDate, "d\u{200f}/M\u{200f}/y"),
            (PatternKey::Time12, "h:mm a"),
        ],
    };

    const GERMAN: Cldr = Cldr {
        months: [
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
        ],
        abbreviated_months: [
            "Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.", "Nov.",
            "Dez.",
        ],
        weekdays: [
            "Montag",
            "Dienstag",
            "Mittwoch",
            "Donnerstag",
            "Freitag",
            "Samstag",
            "Sonntag",
        ],
        abbreviated_weekdays: ["Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa.", "So."],
        day_periods: ("AM", "PM"),
        patterns: &[
            (PatternKey::Date, "d. MMM y"),
            (PatternKey::ShortDate, "dd.MM.yy"),
        ],
    };

    const FRENCH: Cldr = Cldr {
        months: [
            "janvier",
            "février",
            "mars",
            "avril",
            "mai",
            "juin",
            "juillet",
            "août",
            "septembre",
            "octobre",
            "novembre",
            "décembre",
        ],
        abbreviated_months: [
            "janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.",
            "nov.", "déc.",
        ],
        weekdays: [
            "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche",
        ],
        abbreviated_weekdays: ["lun.", "mar.", "mer.", "jeu.", "ven.", "sam.", "dim."],
        day_periods: ("AM", "PM"),
        patterns: &[
            (PatternKey::Date, "d MMM y"),
            (PatternKey::ShortDate, "dd/MM/y"),
        ],
    };

    const SPANISH: Cldr = Cldr {
        months: [
            "enero",
            "febrero",
            "marzo",
            "abril",
            "mayo",
            "junio",
            "julio",
            "agosto",
            "septiembre",
            "octubre",
            "noviembre",
            "diciembre",
        ],
        abbreviated_months: [
            "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
        ],
        weekdays: [
            "lunes",
            "martes",
            "miércoles",
            "jueves",
            "viernes",
            "sábado",
            "domingo",
        ],
        abbreviated_weekdays: ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"],
        day_periods: ("a. m.", "p. m."),
        patterns: &[
            (PatternKey::Date, "d MMM y"),
            (PatternKey::ShortDate, "d MMM y"),
        ],
    };

    const JAPANESE: Cldr = Cldr {
        months: [
            "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月",
        ],
        abbreviated_months: [
            "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月",
        ],
        weekdays: [
            "月曜日",
            "火曜日",
            "水曜日",
            "木曜日",
            "金曜日",
            "土曜日",
            "日曜日",
        ],
        abbreviated_weekdays: ["月", "火", "水", "木", "金", "土", "日"],
        day_periods: ("午前", "午後"),
        patterns: &[
            (PatternKey::Date, "y/M/d"),
            (PatternKey::ShortDate, "y/M/d"),
            (PatternKey::Time12, "a h:mm"),
        ],
    };

    const CHINESE: Cldr = Cldr {
        months: [
            "一月",
            "二月",
            "三月",
            "四月",
            "五月",
            "六月",
            "七月",
            "八月",
            "九月",
            "十月",
            "十一月",
            "十二月",
        ],
        abbreviated_months: [
            "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月",
        ],
        weekdays: [
            "星期一",
            "星期二",
            "星期三",
            "星期四",
            "星期五",
            "星期六",
            "星期日",
        ],
        abbreviated_weekdays: ["周一", "周二", "周三", "周四", "周五", "周六", "周日"],
        day_periods: ("上午", "下午"),
        patterns: &[
            (PatternKey::Date, "y年M月d日"),
            (PatternKey::ShortDate, "y/M/d"),
            (PatternKey::Time12, "ah:mm"),
        ],
    };

    const RUSSIAN: Cldr = Cldr {
        months: [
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
        ],
        abbreviated_months: [
            "янв.",
            "февр.",
            "мар.",
            "апр.",
            "мая",
            "июн.",
            "июл.",
            "авг.",
            "сент.",
            "окт.",
            "нояб.",
            "дек.",
        ],
        weekdays: [
            "понедельник",
            "вторник",
            "среда",
            "четверг",
            "пятница",
            "суббота",
            "воскресенье",
        ],
        abbreviated_weekdays: ["пн", "вт", "ср", "чт", "пт", "сб", "вс"],
        day_periods: ("AM", "PM"),
        patterns: &[
            (PatternKey::Date, "d MMM y 'г'."),
            (PatternKey::ShortDate, "dd.MM.y"),
        ],
    };

    const DUTCH: Cldr = Cldr {
        months: [
            "januari",
            "februari",
            "maart",
            "april",
            "mei",
            "juni",
            "juli",
            "augustus",
            "september",
            "oktober",
            "november",
            "december",
        ],
        abbreviated_months: [
            "jan", "feb", "mrt", "apr", "mei", "jun", "jul", "aug", "sep", "okt", "nov", "dec",
        ],
        weekdays: [
            "maandag",
            "dinsdag",
            "woensdag",
            "donderdag",
            "vrijdag",
            "zaterdag",
            "zondag",
        ],
        abbreviated_weekdays: ["ma", "di", "wo", "do", "vr", "za", "zo"],
        day_periods: ("a.m.", "p.m."),
        patterns: &[
            (PatternKey::Date, "d MMM y"),
            (PatternKey::ShortDate, "d MMM y"),
        ],
    };

    const PORTUGUESE: Cldr = Cldr {
        months: [
            "janeiro",
            "fevereiro",
            "março",
            "abril",
            "maio",
            "junho",
            "julho",
            "agosto",
            "setembro",
            "outubro",
            "novembro",
            "dezembro",
        ],
        abbreviated_months: [
            "jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.",
            "dez.",
        ],
        weekdays: [
            "segunda-feira",
            "terça-feira",
            "quarta-feira",
            "quinta-feira",
            "sexta-feira",
            "sábado",
            "domingo",
        ],
        abbreviated_weekdays: ["seg.", "ter.", "qua.", "qui.", "sex.", "sáb.", "dom."],
        day_periods: ("AM", "PM"),
        patterns: &[
            (PatternKey::Date, "d 'de' MMM 'de' y"),
            (PatternKey::ShortDate, "dd/MM/y"),
        ],
    };

    const CZECH: Cldr = Cldr {
        // The months on their own, as the catalog has them in dates too.
        months: [
            "leden",
            "únor",
            "březen",
            "duben",
            "květen",
            "červen",
            "červenec",
            "srpen",
            "září",
            "říjen",
            "listopad",
            "prosinec",
        ],
        abbreviated_months: [
            "led", "úno", "bře", "dub", "kvě", "čvn", "čvc", "srp", "zář", "říj", "lis", "pro",
        ],
        weekdays: [
            "pondělí",
            "úterý",
            "středa",
            "čtvrtek",
            "pátek",
            "sobota",
            "neděle",
        ],
        abbreviated_weekdays: ["po", "út", "st", "čt", "pá", "so", "ne"],
        day_periods: ("dop.", "odp."),
        patterns: &[
            (PatternKey::Date, "d MMM y"),
            (PatternKey::ShortDate, "d MMM y"),
        ],
    };

    const KOREAN: Cldr = Cldr {
        months: [
            "1월", "2월", "3월", "4월", "5월", "6월", "7월", "8월", "9월", "10월", "11월", "12월",
        ],
        abbreviated_months: [
            "1월", "2월", "3월", "4월", "5월", "6월", "7월", "8월", "9월", "10월", "11월", "12월",
        ],
        weekdays: [
            "월요일",
            "화요일",
            "수요일",
            "목요일",
            "금요일",
            "토요일",
            "일요일",
        ],
        abbreviated_weekdays: ["월", "화", "수", "목", "금", "토", "일"],
        day_periods: ("오전", "오후"),
        patterns: &[
            (PatternKey::Date, "y년 M월 d일"),
            (PatternKey::ShortDate, "y. M. d."),
            (PatternKey::Time12, "a h:mm"),
        ],
    };

    fn day(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn at(year: i32, month: u32, date: u32, hour: u32, minute: u32) -> NaiveDateTime {
        day(year, month, date).and_hms_opt(hour, minute, 0).unwrap()
    }

    /// Thursday, 10 December 2026, 09:00.
    fn sent() -> NaiveDateTime {
        at(2026, 12, 10, 9, 0)
    }

    fn utc(timestamp: i64) -> Option<NaiveDateTime> {
        chrono::DateTime::from_timestamp(timestamp, 0).map(|time| time.naive_utc())
    }

    fn english() -> DateFormats {
        DateFormats::english(HourCycle::TwentyFour)
    }

    fn found(
        formats: &DateFormats,
        language: &str,
        subject: &str,
        body: &str,
    ) -> Option<FoundTime> {
        find(formats, language, subject, body, sent(), &utc)
    }

    fn read(formats: &DateFormats, language: &str, text: &str) -> Option<FoundTime> {
        found(formats, language, "", text)
    }

    fn days(first: NaiveDate, last: NaiveDate) -> Option<FoundTime> {
        Some(FoundTime::Days { first, last })
    }

    fn on(date: NaiveDate) -> Option<FoundTime> {
        days(date, date)
    }

    fn time(start: NaiveDateTime, end: Option<NaiveDateTime>) -> Option<FoundTime> {
        Some(FoundTime::At { start, end })
    }

    #[test]
    fn arabic_mail_reads_both_numbering_systems_and_optional_marks() {
        let arabic = DateFormats::from_vocabulary(&ARABIC, HourCycle::Twelve);
        for text in [
            "غدًا الساعة ٢:٣٠ م",
            "غدا الساعة 2:30 م",
            "١١\u{200f}/١٢\u{200f}/٢٠٢٦ الساعة ١٤:٣٠",
            "١١ ديسمبر ٢٠٢٦ في الساعة ٢:٣٠ بعد الظهر",
            "١١ ديسمبر، ٢٠٢٦، الساعة ١٤:٣٠؟",
            "۲۰۲۶-۱۲-۱۱ ۱۴:۳۰",
        ] {
            assert_eq!(
                read(&arabic, "ar", text),
                time(at(2026, 12, 11, 14, 30), None),
                "{text}"
            );
        }
        assert_eq!(
            read(&arabic, "ar", "بعد الغد الساعة ٩:٣٠ صباحا إلى ١١:٠٠ صباحًا"),
            time(at(2026, 12, 12, 9, 30), Some(at(2026, 12, 12, 11, 0)))
        );
        assert_eq!(read(&arabic, "ar", "المبلغ ١٬٢٣٤٫٥٦"), None);
        // A numeric date remains readable on an English UI, which would
        // read 5/1 as May 1.
        for (text, expected) in [
            ("Meeting ٢٠٢٦-١٢-١١ at ١٤:٣٠", at(2026, 12, 11, 14, 30)),
            ("Meeting ٥/١/٢٠٢٧ at ١٤:٣٠", at(2027, 1, 5, 14, 30)),
            ("Meeting ٠١/٠٢ at ١٤:٣٠", at(2027, 2, 1, 14, 30)),
            ("Meeting ۵/۱/۲۰۲۷ at ۱۴:۳۰", at(2027, 1, 5, 14, 30)),
            ("Meeting 5/1/2027 at 14:30", at(2027, 5, 1, 14, 30)),
        ] {
            assert_eq!(read(&english(), "en", text), time(expected, None), "{text}");
        }
        // The 2nd and the 27th of the tenth month of 1405 are in December
        // and January.
        for text in ["۱۴۰۵/۱۰/۲", "۰۵/۱۰/۲۷", "شنبه ۲۷/۱۰"] {
            assert_eq!(read(&english(), "en", text), None, "{text}");
        }
    }

    #[test]
    fn english_mail_gives_its_day_and_time() {
        let english = english();
        for (text, expected) in [
            (
                "Lunch tomorrow at 1pm?",
                time(at(2026, 12, 11, 13, 0), None),
            ),
            // Afternoon, as English means "at 3:30".
            (
                "Can we meet Friday at 3:30?",
                time(at(2026, 12, 11, 15, 30), None),
            ),
            (
                "Meeting on December 15, 2026 from 2pm to 3:30pm.",
                time(at(2026, 12, 15, 14, 0), Some(at(2026, 12, 15, 15, 30))),
            ),
            (
                "Thu, Dec 17 2-4pm works",
                time(at(2026, 12, 17, 14, 0), Some(at(2026, 12, 17, 16, 0))),
            ),
            (
                "11-1pm on Dec 18",
                time(at(2026, 12, 18, 11, 0), Some(at(2026, 12, 18, 13, 0))),
            ),
            (
                "Saturday 10pm-1am",
                time(at(2026, 12, 12, 22, 0), Some(at(2026, 12, 13, 1, 0))),
            ),
            (
                "Friday from 10am until midnight",
                time(at(2026, 12, 11, 10, 0), Some(at(2026, 12, 12, 0, 0))),
            ),
            ("noon tomorrow", time(at(2026, 12, 11, 12, 0), None)),
            (
                "Standup @ 9:15 tomorrow",
                time(at(2026, 12, 11, 9, 15), None),
            ),
            (
                "See you on 12/22 at 10:00",
                time(at(2026, 12, 22, 10, 0), None),
            ),
            (
                "Starts 2026-12-17T14:00",
                time(at(2026, 12, 17, 14, 0), None),
            ),
            ("Thursday, 17 Dec", on(day(2026, 12, 17))),
            ("on the 17th of December", on(day(2026, 12, 17))),
            ("Due 12/17/26", on(day(2026, 12, 17))),
            (
                "The workshop runs March 3–5.",
                days(day(2027, 3, 3), day(2027, 3, 5)),
            ),
            (
                "Offsite March 30 – April 2",
                days(day(2027, 3, 30), day(2027, 4, 2)),
            ),
            ("May 5", on(day(2027, 5, 5))),
            // The one after the message, and not one before it.
            (
                "Deadline was Dec 1. Let's talk Dec 16.",
                on(day(2026, 12, 16)),
            ),
            ("MEETING TODAY AT 3PM", time(at(2026, 12, 10, 15, 0), None)),
            // A time on the line under its date.
            (
                "Date: Thursday, December 17, 2026\nTime: 2:00 PM - 3:00 PM",
                time(at(2026, 12, 17, 14, 0), Some(at(2026, 12, 17, 15, 0))),
            ),
            ("The call takes 1:30 hours on Friday", on(day(2026, 12, 11))),
            (
                "Thursday, Dec 17, 3-5pm",
                time(at(2026, 12, 17, 15, 0), Some(at(2026, 12, 17, 17, 0))),
            ),
            // Half an hour, not the 2nd of January.
            (
                "Can we do 1/2 hour at 3pm?",
                time(at(2026, 12, 10, 15, 0), None),
            ),
            // A time with only an ambiguous zone leaves nothing to go by.
            ("Call at 3pm CST", None),
        ] {
            assert_eq!(read(&english, "en", text), expected, "{text:?}");
        }
    }

    #[test]
    fn numbers_that_may_not_be_dates_need_a_time_or_weekday() {
        let english = english();
        for text in [
            "We scored 3/4 of the goals",
            "Version 1.2.26 is out",
            "Call 555-1234",
            "Server 192.168.1.10",
            "Valid until 31.12.2099",
            "We met on Dec 1",
            "you may 5 times",
            "at 10 people joined",
            "It was 3.5 stars",
            "",
        ] {
            assert_eq!(read(&english, "en", text), None, "{text:?}");
        }
        assert_eq!(
            read(&english, "en", "Thu 12/17"),
            on(day(2026, 12, 17)),
            "a weekday makes it a date"
        );
    }

    #[test]
    fn weekdays_count_from_the_message() {
        let english = english();
        for (text, expected) in [
            ("Monday", day(2026, 12, 14)),
            // The message's own day.
            ("Thursday", day(2026, 12, 10)),
            ("this Friday", day(2026, 12, 11)),
            ("next Monday", day(2026, 12, 14)),
            ("next Friday", day(2026, 12, 18)),
            ("Friday next week", day(2026, 12, 18)),
            ("next week, on Tuesday", day(2026, 12, 15)),
        ] {
            assert_eq!(read(&english, "en", text), on(expected), "{text:?}");
        }
        // "next Monday" is in the next week, which starts as the reader's
        // weeks do.
        let sunday = at(2026, 12, 13, 9, 0);
        let next_monday =
            |formats: &DateFormats| find(formats, "en", "", "next Monday", sunday, &utc);
        assert_eq!(next_monday(&english), on(day(2026, 12, 14)));
        assert_eq!(
            next_monday(&english.clone().with_first_weekday(Weekday::Sun)),
            on(day(2026, 12, 21))
        );
    }

    #[test]
    fn a_time_alone_is_the_next_after_the_message() {
        let english = english();
        assert_eq!(
            read(&english, "en", "Can you call me at 4:30?"),
            time(at(2026, 12, 10, 16, 30), None)
        );
        assert_eq!(
            read(&english, "en", "The call at 8:00 is fine"),
            time(at(2026, 12, 11, 8, 0), None)
        );
        // On a 12-hour clock, as in the US, "3:30" alone is in the afternoon.
        let twelve = DateFormats::english(HourCycle::Twelve);
        assert_eq!(
            read(&twelve, "en", "Thursday 3:30"),
            time(at(2026, 12, 10, 15, 30), None)
        );
    }

    #[test]
    fn the_subject_and_a_time_win() {
        let english = english();
        assert_eq!(
            found(&english, "en", "Party on Dec 20", "RSVP by Dec 15"),
            on(day(2026, 12, 20))
        );
        assert_eq!(
            found(
                &english,
                "en",
                "Lunch Friday?",
                "Friday at 1pm works for me"
            ),
            time(at(2026, 12, 11, 13, 0), None)
        );
        assert_eq!(
            read(&english, "en", "Dec 15 or maybe Dec 16 at 2pm"),
            time(at(2026, 12, 16, 14, 0), None)
        );
    }

    #[test]
    fn zones_turn_into_local_time_unless_ambiguous() {
        let english = english();
        // 9:00 in Los Angeles is 17:00 UTC.
        assert_eq!(
            read(&english, "en", "Call at 9am PT tomorrow"),
            time(at(2026, 12, 11, 17, 0), None)
        );
        let plus_one = |timestamp: i64| utc(timestamp + 3600);
        assert_eq!(
            find(
                &english,
                "en",
                "",
                "Call tomorrow 15:00 (UTC+2)",
                sent(),
                &plus_one
            ),
            time(at(2026, 12, 11, 14, 0), None)
        );
        assert_eq!(
            find(
                &english,
                "en",
                "",
                "Call tomorrow 15:00 CET",
                sent(),
                &plus_one
            ),
            time(at(2026, 12, 11, 15, 0), None)
        );
        // China or the American Central zone.
        assert_eq!(
            read(&english, "en", "Call at 3pm CST tomorrow"),
            on(day(2026, 12, 11))
        );
        // Capitals that name no zone.
        assert_eq!(
            read(&english, "en", "Friday 10:00 CEO sync"),
            time(at(2026, 12, 11, 10, 0), None)
        );
    }

    #[test]
    fn german_mail() {
        let german = DateFormats::from_vocabulary(&GERMAN, HourCycle::TwentyFour);
        for (text, expected) in [
            (
                "Treffen am 22.12. um 15 Uhr",
                time(at(2026, 12, 22, 15, 0), None),
            ),
            (
                "Können wir uns morgen um 10 treffen?",
                time(at(2026, 12, 11, 10, 0), None),
            ),
            (
                "Termin: Donnerstag, 17. Dezember 2026, 14:00–15:30 Uhr",
                time(at(2026, 12, 17, 14, 0), Some(at(2026, 12, 17, 15, 30))),
            ),
            (
                "Guten Morgen Pat, heute um 15 Uhr?",
                time(at(2026, 12, 10, 15, 0), None),
            ),
            (
                "nächsten Montag um 9 Uhr",
                time(at(2026, 12, 14, 9, 0), None),
            ),
            ("Montag nächste Woche", on(day(2026, 12, 14))),
            (
                "von 14 bis 16 Uhr am Freitag",
                time(at(2026, 12, 11, 14, 0), Some(at(2026, 12, 11, 16, 0))),
            ),
            ("übermorgen", on(day(2026, 12, 12))),
            (
                "um 3 Uhr nachmittags am 18.12.2026",
                time(at(2026, 12, 18, 15, 0), None),
            ),
            ("Morgen, Pat!", None),
            (
                "Morgen, 10 Uhr im Büro",
                time(at(2026, 12, 11, 10, 0), None),
            ),
            ("am Morgen", None),
            ("Wir senken den Preis um 10 Prozent", None),
            // English mail still reads.
            (
                "Lunch tomorrow at 1pm?",
                time(at(2026, 12, 11, 13, 0), None),
            ),
        ] {
            assert_eq!(read(&german, "de", text), expected, "{text:?}");
        }
    }

    #[test]
    fn french_spanish_italian_and_portuguese_mail() {
        let french = DateFormats::from_vocabulary(&FRENCH, HourCycle::TwentyFour);
        for (text, expected) in [
            (
                "Réunion jeudi prochain à 14h30",
                time(at(2026, 12, 17, 14, 30), None),
            ),
            (
                "rendez-vous demain à midi",
                time(at(2026, 12, 11, 12, 0), None),
            ),
            ("cet après-midi", None),
            (
                "le 1er décembre 2027 de 9h à 11h",
                time(at(2027, 12, 1, 9, 0), Some(at(2027, 12, 1, 11, 0))),
            ),
            ("Pause de 2h vendredi", on(day(2026, 12, 11))),
        ] {
            assert_eq!(read(&french, "fr", text), expected, "{text:?}");
        }
        let spanish = DateFormats::from_vocabulary(&SPANISH, HourCycle::TwentyFour);
        for (text, expected) in [
            (
                "Nos vemos mañana por la mañana a las 9",
                time(at(2026, 12, 11, 9, 0), None),
            ),
            (
                "el próximo lunes a las 10 de la mañana",
                time(at(2026, 12, 14, 10, 0), None),
            ),
            (
                "pasado mañana a las 5 de la tarde",
                time(at(2026, 12, 12, 17, 0), None),
            ),
            ("el 3 de marzo de 2027", on(day(2027, 3, 3))),
            // This morning, not tomorrow.
            ("esta mañana", None),
        ] {
            assert_eq!(read(&spanish, "es", text), expected, "{text:?}");
        }
        let italian = DateFormats::english(HourCycle::TwentyFour);
        assert_eq!(
            read(&italian, "it", "domani alle 15"),
            time(at(2026, 12, 11, 15, 0), None)
        );
        let portuguese = DateFormats::from_vocabulary(&PORTUGUESE, HourCycle::TwentyFour);
        for (text, expected) in [
            (
                "Reunião na próxima segunda-feira às 15h",
                time(at(2026, 12, 14, 15, 0), None),
            ),
            (
                "dia 22 de dezembro às 9h30",
                time(at(2026, 12, 22, 9, 30), None),
            ),
            ("ao meio-dia de amanhã", time(at(2026, 12, 11, 12, 0), None)),
        ] {
            assert_eq!(read(&portuguese, "pt_BR", text), expected, "{text:?}");
        }
    }

    #[test]
    fn japanese_and_chinese_mail() {
        let japanese = DateFormats::from_vocabulary(&JAPANESE, HourCycle::TwentyFour);
        for (text, expected) in [
            (
                "明日の14時から16時まで",
                time(at(2026, 12, 11, 14, 0), Some(at(2026, 12, 11, 16, 0))),
            ),
            ("12月22日（火）午後3時", time(at(2026, 12, 22, 15, 0), None)),
            ("来週の月曜日", on(day(2026, 12, 14))),
            ("来週月曜日の10時半", time(at(2026, 12, 14, 10, 30), None)),
            ("2027年1月8日", on(day(2027, 1, 8))),
            ("３時間の会議", None),
        ] {
            assert_eq!(read(&japanese, "ja", text), expected, "{text:?}");
        }
        let chinese = DateFormats::from_vocabulary(&CHINESE, HourCycle::TwentyFour);
        for (text, expected) in [
            ("下周一下午3点开会", time(at(2026, 12, 14, 15, 0), None)),
            ("12月22日下午3点半", time(at(2026, 12, 22, 15, 30), None)),
            ("周五晚上7点", time(at(2026, 12, 11, 19, 0), None)),
            (
                "2026年12月24日至26日",
                days(day(2026, 12, 24), day(2026, 12, 26)),
            ),
            ("明天上午10:00", time(at(2026, 12, 11, 10, 0), None)),
        ] {
            assert_eq!(read(&chinese, "zh_Hans", text), expected, "{text:?}");
        }
    }

    #[test]
    fn russian_dutch_danish_and_turkish_mail() {
        let russian = DateFormats::from_vocabulary(&RUSSIAN, HourCycle::TwentyFour);
        for (text, expected) in [
            (
                "Встреча в пятницу в 15:00",
                time(at(2026, 12, 11, 15, 0), None),
            ),
            ("22 декабря в 7 вечера", time(at(2026, 12, 22, 19, 0), None)),
            ("завтра в 10", time(at(2026, 12, 11, 10, 0), None)),
            ("в следующую среду", on(day(2026, 12, 16))),
        ] {
            assert_eq!(read(&russian, "ru", text), expected, "{text:?}");
        }
        let dutch = DateFormats::from_vocabulary(&DUTCH, HourCycle::TwentyFour);
        for (text, expected) in [
            (
                "volgende week maandag om 14.00 uur",
                time(at(2026, 12, 14, 14, 0), None),
            ),
            ("goede morgen", None),
            ("het duurt 2 uur", None),
        ] {
            assert_eq!(read(&dutch, "nl", text), expected, "{text:?}");
        }
        let english = english();
        assert_eq!(
            read(&english, "da", "i morgen kl. 14.30"),
            time(at(2026, 12, 11, 14, 30), None)
        );
        assert_eq!(
            read(&english, "da", "Friday kl. 9"),
            time(at(2026, 12, 11, 9, 0), None)
        );
        assert_eq!(
            read(&english, "tr", "yarın saat 15:00"),
            time(at(2026, 12, 11, 15, 0), None)
        );
    }

    #[test]
    fn czech_mail() {
        let czech = DateFormats::from_vocabulary(&CZECH, HourCycle::TwentyFour);
        for (text, expected) in [
            (
                "Schůzka zítra ve 14:30",
                time(at(2026, 12, 11, 14, 30), None),
            ),
            (
                "Sejdeme se v pondělí 14. 12. v 10 hodin",
                time(at(2026, 12, 14, 10, 0), None),
            ),
            (
                "Termín: 22. prosince 2026 od 9:00 do 11:30",
                time(at(2026, 12, 22, 9, 0), Some(at(2026, 12, 22, 11, 30))),
            ),
            ("dne 17. 12. 2026", on(day(2026, 12, 17))),
            (
                "příští středu ve 3 odpoledne",
                time(at(2026, 12, 16, 15, 0), None),
            ),
            ("tento pátek v poledne", time(at(2026, 12, 11, 12, 0), None)),
            ("v pátek příští týden", on(day(2026, 12, 18))),
            ("ve středu", on(day(2026, 12, 16))),
            ("pozítří", on(day(2026, 12, 12))),
            (
                "Konference 1.–3. března",
                days(day(2027, 3, 1), day(2027, 3, 3)),
            ),
            // "pro" (for) and "Pro" aren't December.
            ("Mám 20 pro vás", None),
            ("Nový iPhone 15 Pro", None),
            // An ordinal and two hours aren't times.
            ("v 5. třídě", None),
            ("trvá 2 hodiny", None),
            // English mail still reads.
            (
                "Lunch tomorrow at 1pm?",
                time(at(2026, 12, 11, 13, 0), None),
            ),
        ] {
            assert_eq!(read(&czech, "cs", text), expected, "{text:?}");
        }
    }

    #[test]
    fn korean_mail() {
        let korean = DateFormats::from_vocabulary(&KOREAN, HourCycle::TwentyFour);
        for (text, expected) in [
            ("내일 오후 3시에 회의", time(at(2026, 12, 11, 15, 0), None)),
            (
                "12월 22일(화) 오후 2시 30분",
                time(at(2026, 12, 22, 14, 30), None),
            ),
            (
                "다음 주 월요일 오전 10시",
                time(at(2026, 12, 14, 10, 0), None),
            ),
            ("다음 수요일", on(day(2026, 12, 16))),
            ("2027년 1월 8일", on(day(2027, 1, 8))),
            (
                "일시: 2026. 12. 22. 14:00",
                time(at(2026, 12, 22, 14, 0), None),
            ),
            // The month first, as Korean writes it: January 12, not
            // December 1.
            ("1. 12.(화) 오후 3시", time(at(2027, 1, 12, 15, 0), None)),
            (
                "12월 24일부터 26일까지",
                days(day(2026, 12, 24), day(2026, 12, 26)),
            ),
            (
                "금요일 오후 2시부터 4시까지",
                time(at(2026, 12, 11, 14, 0), Some(at(2026, 12, 11, 16, 0))),
            ),
            ("금요일 오후 3시 반에", time(at(2026, 12, 11, 15, 30), None)),
            // "반드시" (surely) is no half hour.
            (
                "내일 오후 3시 반드시 참석",
                time(at(2026, 12, 11, 15, 0), None),
            ),
            ("모레 저녁 7시", time(at(2026, 12, 12, 19, 0), None)),
            ("3시간 회의", None),
        ] {
            assert_eq!(read(&korean, "ko", text), expected, "{text:?}");
        }
    }

    #[test]
    fn day_periods_follow_cldr_hours() {
        assert_eq!(Hours::Span(18, 22).apply(7), Some(19));
        assert_eq!(Hours::Span(4, 12).apply(9), Some(9));
        // Midday ends at 13:00, but "1 o'clock midday" is just after it.
        assert_eq!(Hours::Span(12, 13).apply(1), Some(13));
        // Night spans midnight.
        assert_eq!(Hours::Span(22, 4).apply(2), Some(2));
        assert_eq!(Hours::Span(22, 4).apply(11), Some(23));
        assert_eq!(Hours::Pm.apply(12), Some(12));
        assert_eq!(Hours::Am.apply(12), Some(0));
        assert_eq!(Hours::Pm.apply(13), None);
    }

    #[test]
    fn long_or_odd_text_stays_quick_and_safe() {
        let english = english();
        let started = std::time::Instant::now();
        let numbers = "1/2/3.4:5 - 6 at 7 Monday May ".repeat(4000);
        let _ = read(&english, "en", &numbers);
        let wide = "日".repeat(10_000);
        assert_eq!(read(&english, "en", &wide), None);
        let busy = "Monday 10:00, Dec 17 at 3pm; ".repeat(2000);
        assert!(read(&english, "en", &busy).is_some());
        assert_eq!(cut("aé", 2), "a");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}
