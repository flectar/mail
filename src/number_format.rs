//! Numbers written the way the UI language writes them, as CLDR has it:
//! "4,812" in English, "4.812" in German, "4 812" in Russian, and prices
//! such as "€4.50" in English and "4,50 €" in Spanish.

use crate::Numbers;
use crate::ui_language::{language_and_region, regional_locale};
use i_slint_core::mirroring::{is_right_to_left, track_direction};
use i_slint_core::translations;
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Digits {
    #[default]
    Latin,
    ArabicIndic,
}

impl Digits {
    fn digit(self, ascii: char) -> char {
        match self {
            Self::Latin => ascii,
            Self::ArabicIndic => ascii
                .to_digit(10)
                .and_then(|digit| char::from_u32('٠' as u32 + digit))
                .unwrap_or(ascii),
        }
    }

    /// Only call this on numeric fields. Literals and identifiers stay intact.
    pub(crate) fn localize(self, number: String) -> String {
        match self {
            Self::Latin => number,
            Self::ArabicIndic => number.chars().map(|ch| self.digit(ch)).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Grouping {
    separator: char,
    /// Numbers with fewer digits stay ungrouped.
    min_digits: usize,
}

const ENGLISH: Grouping = Grouping {
    separator: ',',
    min_digits: 4,
};

/// How a language writes an amount of money: CLDR's standard currency
/// pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Money {
    decimal: char,
    /// The currency symbol comes before the number.
    symbol_first: bool,
    /// Between the symbol and the number.
    space: &'static str,
}

const ENGLISH_MONEY: Money = Money {
    decimal: '.',
    symbol_first: true,
    space: "",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NumberFormat {
    language: &'static str,
    grouping: Grouping,
    money: Money,
    digits: Digits,
    date_digits: Digits,
}

thread_local! {
    static CURRENT: Cell<NumberFormat> = const { Cell::new(NumberFormat {
        language: "en", grouping: ENGLISH, money: ENGLISH_MONEY,
        digits: Digits::Latin, date_digits: Digits::Latin,
    }) };
}

/// CLDR 49, numbers.json. A single Arabic catalog serves regions with
/// different digits and separators. A Unicode nu preference takes precedence.
fn arabic_symbols(
    preference: &str,
    locales: impl IntoIterator<Item = String>,
) -> (Digits, char, char) {
    let mut region = None;
    let mut numbering = None;
    for locale in std::iter::once(preference.to_owned()).chain(locales) {
        let (language, country) = language_and_region(Some(&locale));
        if language != "ar" {
            continue;
        }
        let tag = locale
            .split(['.', '@'])
            .next()
            .unwrap_or_default()
            .replace('_', "-")
            .to_ascii_lowercase();
        if let Some((_, extensions)) = tag.split_once("-u-") {
            let mut keys = extensions.split('-').take_while(|key| key.len() != 1);
            if keys.any(|key| key == "nu") {
                numbering = numbering.or(match keys.next() {
                    Some("arab") => Some(Digits::ArabicIndic),
                    Some("latn") => Some(Digits::Latin),
                    _ => None,
                });
            }
        }
        if country.is_some() {
            region = country;
            break;
        }
    }
    let region = region.as_deref().unwrap_or_default();
    let default = match region {
        "BH" | "DJ" | "EG" | "ER" | "IL" | "IQ" | "JO" | "KM" | "KW" | "LB" | "MR" | "OM"
        | "PS" | "QA" | "SA" | "SD" | "SO" | "SS" | "SY" | "TD" | "YE" => Digits::ArabicIndic,
        _ => Digits::Latin,
    };
    match numbering.unwrap_or(default) {
        Digits::ArabicIndic => (Digits::ArabicIndic, '٬', '٫'),
        Digits::Latin if matches!(region, "DZ" | "LB" | "LY" | "MA" | "MR" | "TN") => {
            (Digits::Latin, '.', ',')
        }
        Digits::Latin => (Digits::Latin, ',', '.'),
    }
}

impl NumberFormat {
    fn new(language: &'static str, preference: &str) -> Self {
        if language != "ar" {
            return Self {
                language,
                grouping: grouping(language),
                money: money_format(language),
                digits: Digits::Latin,
                date_digits: Digits::Latin,
            };
        }
        let symbols = |category| {
            arabic_symbols(
                preference,
                regional_locale(category)
                    .into_iter()
                    .chain(crate::platform::system_languages()),
            )
        };
        let (digits, separator, decimal) = symbols("LC_NUMERIC");
        Self {
            language,
            grouping: Grouping {
                separator,
                min_digits: 4,
            },
            money: Money {
                decimal,
                symbol_first: false,
                space: "\u{a0}",
            },
            digits,
            date_digits: symbols("LC_TIME").0,
        }
    }
}

fn grouping(language: &str) -> Grouping {
    match language {
        // Spanish groups only from five digits on.
        "es" => Grouping {
            separator: '.',
            min_digits: 5,
        },
        "da" | "de" | "it" | "nl" | "pt_BR" | "tr" => Grouping {
            separator: '.',
            min_digits: 4,
        },
        "cs" | "fr" | "ru" => Grouping {
            separator: '\u{a0}',
            min_digits: 4,
        },
        _ => ENGLISH,
    }
}

fn money_format(language: &str) -> Money {
    match language {
        "cs" | "da" | "de" | "es" | "fr" | "it" | "ru" => Money {
            decimal: ',',
            symbol_first: false,
            space: "\u{a0}",
        },
        "nl" | "pt_BR" => Money {
            decimal: ',',
            symbol_first: true,
            space: "\u{a0}",
        },
        "tr" => Money {
            decimal: ',',
            symbol_first: true,
            space: "",
        },
        _ => ENGLISH_MONEY,
    }
}

/// The symbol `language` writes for `currency`, an upper-case ISO 4217
/// code, as CLDR has it; `None` where it writes the code.
fn currency_symbol(language: &str, currency: &str) -> Option<&'static str> {
    Some(match (currency, language) {
        ("EUR", _) => "€",
        ("USD", "da" | "it") => return None,
        ("USD", "ar" | "cs" | "es" | "ko" | "nl" | "pt_BR" | "zh_Hans") => "US$",
        ("USD", "fr") => "$US",
        ("USD", _) => "$",
        ("GBP", "es") => return None,
        ("GBP", "ar") => "UK£",
        ("GBP", "fr") => "£GB",
        ("GBP", _) => "£",
        ("JPY", "es" | "fr" | "it") => return None,
        ("JPY", "ar" | "cs" | "da" | "ko" | "nl" | "pt_BR" | "zh_Hans") => "JP¥",
        ("EGP", "ar") => "ج.م.\u{200f}",
        ("MAD", "ar") => "د.م.\u{200f}",
        ("JPY", "ja") => "￥",
        ("JPY", _) => "¥",
        _ => return None,
    })
}

/// Digits after the decimal point in an amount Stripe gives in the
/// currency's smallest unit.
fn minor_digits(currency: &str) -> u32 {
    // Stripe's zero-decimal currencies, but for UGX, which it still counts
    // in hundredths, as it does ISK.
    const NONE: [&str; 15] = [
        "BIF", "CLP", "DJF", "GNF", "JPY", "KMF", "KRW", "MGA", "PYG", "RWF", "VND", "VUV", "XAF",
        "XOF", "XPF",
    ];
    const THREE: [&str; 6] = ["BHD", "JOD", "KWD", "LYD", "OMR", "TND"];
    if NONE.contains(&currency) {
        0
    } else if THREE.contains(&currency) {
        3
    } else {
        2
    }
}

/// Keep the selected catalog and the original regional preference separate.
pub(crate) fn set_language(language: &'static str, preference: &str) {
    let format = NumberFormat::new(language, preference);
    if CURRENT.replace(format) != format {
        translations::set_count_digits(format.digits.digit('0'));
        // Another region can write the same texts with other numbers.
        translations::mark_all_translations_dirty();
    }
}

/// Lets the numbers in `.slint` code follow the language.
pub(crate) fn install(numbers: &Numbers<'_>) {
    numbers.on_count(|value| {
        translations::track_translations();
        count(u64::try_from(value).unwrap_or(0)).into()
    });
    numbers.on_more(|value| {
        translations::track_translations();
        track_direction();
        more(u64::try_from(value).unwrap_or(0)).into()
    });
    numbers.on_digits(|number| {
        translations::track_translations();
        match CURRENT.get().digits {
            Digits::Latin => number,
            digits => digits.localize(number.into()).into(),
        }
    });
}

pub(crate) fn region_changed(preference: &str) -> bool {
    let current = CURRENT.get();
    current.language == "ar" && current != NumberFormat::new(current.language, preference)
}

pub(crate) fn date_digits() -> Digits {
    CURRENT.get().date_digits
}

/// The digits of a notification's counts, and those of its dates.
#[cfg(any(test, background_engine))]
pub(crate) fn notification_digits(language: &'static str, preference: &str) -> (Digits, Digits) {
    let format = NumberFormat::new(language, preference);
    (format.digits, format.date_digits)
}

/// The UI language, as [`set_language`] last set it: a bundled
/// translation's code.
pub(crate) fn language() -> &'static str {
    CURRENT.get().language
}

/// An amount of money the way the UI language writes it: "€4.50" in
/// English, "4,50 €" in Spanish, "€ 4,50" in Dutch. `amount` is in the
/// currency's smallest unit, as Stripe counts it, and `currency` is its ISO
/// 4217 code. A whole amount leaves its decimals out, as price tags do.
pub(crate) fn money(amount: u64, currency: &str) -> String {
    let currency = currency.to_ascii_uppercase();
    let locale = CURRENT.get();
    let language = locale.language;
    let format = locale.money;
    let digits = minor_digits(&currency);
    let unit = 10u64.pow(digits);
    let mut number = count(amount / unit);
    if !amount.is_multiple_of(unit) {
        number.push(format.decimal);
        number.push_str(&locale.digits.localize(format!(
            "{:0width$}",
            amount % unit,
            width = digits as usize
        )));
    }
    let symbol = currency_symbol(language, &currency).unwrap_or(&currency);
    // A code such as "CHF" keeps a space from the number, as CLDR's
    // currency spacing has it.
    let space = match format.space {
        "" if format.symbol_first && symbol.ends_with(char::is_alphabetic) => "\u{a0}",
        "" if !format.symbol_first && symbol.starts_with(char::is_alphabetic) => "\u{a0}",
        space => space,
    };
    if language == "ar" {
        // CLDR's standard Arabic currency pattern starts with a right-to-left mark.
        format!("\u{200f}{number}{space}{symbol}")
    } else if format.symbol_first {
        format!("{symbol}{space}{number}")
    } else {
        format!("{number}{space}{symbol}")
    }
}

/// A count, such as of messages, with its digits grouped.
pub(crate) fn count(value: u64) -> String {
    let digits = value.to_string();
    let locale = CURRENT.get();
    let grouping = locale.grouping;
    if digits.len() < grouping.min_digits {
        return locale.digits.localize(digits);
    }
    let mut text = String::with_capacity(digits.len() + digits.len() / 3 * 2);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(grouping.separator);
        }
        text.push(locale.digits.digit(digit));
    }
    text
}

/// How many more there are than a list shows, as in "+3". The plus is on the
/// left of Latin digits and on the right of Arabic ones, for which CLDR's
/// signs have a mark in front.
pub(crate) fn more(value: u64) -> String {
    let mark = match CURRENT.get().digits {
        Digits::ArabicIndic => "\u{61c}",
        Digits::Latin if is_right_to_left() => "\u{200e}",
        Digits::Latin => "",
    };
    format!("{mark}+{}", count(value))
}

/// A size in bytes the way the UI language writes it: "2.4 GB" in English,
/// "2,4 GB" in German, "2,4 Go" in French. Units step by 1024, and a size
/// keeps one decimal below 100 of its unit unless it's whole.
pub(crate) fn bytes(value: u64) -> String {
    let locale = CURRENT.get();
    // CLDR's short digital units, and the space before them.
    let (units, space): ([&str; 5], &str) = match locale.language {
        "ar" => (["بايت", "كيلوبايت", "م.ب", "غ.ب", "تيرابايت"], "\u{a0}"),
        "fr" => (["o", "ko", "Mo", "Go", "To"], "\u{a0}"),
        "ru" => (["Б", "кБ", "МБ", "ГБ", "ТБ"], "\u{a0}"),
        "ko" => (["byte", "kB", "MB", "GB", "TB"], ""),
        _ => (["B", "kB", "MB", "GB", "TB"], "\u{a0}"),
    };
    let mut amount = value as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit < units.len() - 1 {
        amount /= 1024.0;
        unit += 1;
    }
    let tenths = (amount * 10.0).round() as u64;
    let number = if unit == 0 || amount >= 100.0 || tenths.is_multiple_of(10) {
        count(amount.round() as u64)
    } else {
        format!(
            "{}{}{}",
            count(tenths / 10),
            locale.money.decimal,
            locale.digits.localize((tenths % 10).to_string())
        )
    };
    format!("{number}{space}{}", units[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_language(language: &'static str) {
        super::set_language(language, language);
    }

    #[test]
    fn one_arabic_catalog_preserves_regional_numbers() {
        super::set_language("ar", "ar-MA");
        assert_eq!(language(), "ar");
        assert_eq!(count(1_234_567), "1.234.567");
        assert_eq!(money(123_456, "eur"), "\u{200f}1.234,56\u{a0}€");
        assert_eq!(money(405, "MAD"), "\u{200f}4,05\u{a0}د.م.\u{200f}");
        assert_eq!(bytes(1536), "1,5\u{a0}كيلوبايت");
        assert!(!region_changed("ar_MA.UTF-8"));
        assert!(region_changed("ar-EG"));
        let sentence = || translations::format_translation("{n}", &[] as &[&str], 12);
        assert_eq!(sentence(), "12");
        super::set_language("ar", "ar_EG.UTF-8");
        assert_eq!(language(), "ar");
        assert_eq!(sentence(), "١٢");
        assert_eq!(count(0), "٠");
        assert_eq!(count(1_234_567), "١٬٢٣٤٬٥٦٧");
        assert_eq!(money(123_456, "eur"), "\u{200f}١٬٢٣٤٫٥٦\u{a0}€");
        assert_eq!(money(405, "EGP"), "\u{200f}٤٫٠٥\u{a0}ج.م.\u{200f}");
        assert_eq!(money(500, "JPY"), "\u{200f}٥٠٠\u{a0}JP¥");
        assert_eq!(money(400, "USD"), "\u{200f}٤\u{a0}US$");
        assert_eq!(bytes(1536), "١٫٥\u{a0}كيلوبايت");
        super::set_language("en", "ar-EG");
        assert_eq!(sentence(), "12");
        assert_eq!(count(1234), "1,234");
        assert_eq!(date_digits(), Digits::Latin);
    }

    #[test]
    fn arabic_uses_the_matching_region_and_respects_numbering_overrides() {
        let egypt = (Digits::ArabicIndic, '٬', '٫');
        let morocco = (Digits::Latin, '.', ',');
        let latin = (Digits::Latin, ',', '.');
        let system = || ["en-US".to_owned(), "ar-Arab-EG".to_owned()];
        assert_eq!(arabic_symbols("system", system()), egypt);
        assert_eq!(arabic_symbols("ar", system()), egypt);
        assert_eq!(arabic_symbols("ar", ["ar-MA".to_owned()]), morocco);
        assert_eq!(arabic_symbols("ar", []), latin);
        assert_eq!(arabic_symbols("ar-AE", system()), latin);
        assert_eq!(arabic_symbols("ar-MA", system()), morocco);
        assert_eq!(arabic_symbols("ar-EG-u-nu-latn", []), latin);
        assert_eq!(arabic_symbols("ar-MA-u-ca-gregory-nu-arab", []), egypt);
        assert_eq!(arabic_symbols("ar-u-nu-latn", system()), latin);
        assert_eq!(arabic_symbols("ar-LB-u-nu-latn", []), morocco);
    }

    #[test]
    fn a_plus_stands_where_the_language_writes_it() {
        // From left to right as a screen shows them, alone and after a name.
        let shown = |more: &str| {
            let line = format!("\u{200f}Ada {}", translations::isolate(more));
            [more, &line].map(|text| {
                let bidi = unicode_bidi::BidiInfo::new(text, None);
                let paragraph = &bidi.paragraphs[0];
                let line = bidi.reorder_line(paragraph, paragraph.range.clone());
                flectar_mail_core::mime::without_bidi_controls(&line).into_owned()
            })
        };
        set_language("en");
        assert_eq!(more(3), "+3");
        assert_eq!(more(1234), "+1,234");
        i_slint_core::mirroring::with_direction(true, || {
            assert_eq!(shown(&more(12)), ["+12", "+12 Ada"]);
            super::set_language("ar", "ar-MA");
            assert_eq!(more(12), "\u{200e}+12");
            assert_eq!(shown(&more(12)), ["+12", "+12 Ada"]);
            super::set_language("ar", "ar-EG");
            assert_eq!(more(12), "\u{61c}+١٢");
            assert_eq!(shown(&more(12)), ["١٢+", "١٢+ Ada"]);
        });
        set_language("en");
    }

    #[test]
    fn digits_are_grouped_as_the_language_writes_them() {
        set_language("en");
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(4812), "4,812");
        assert_eq!(count(1_234_567), "1,234,567");
        set_language("de");
        assert_eq!(count(1000), "1.000");
        set_language("es");
        assert_eq!(count(4812), "4812");
        assert_eq!(count(48_120), "48.120");
        set_language("ru");
        assert_eq!(count(4812), "4\u{a0}812");
        set_language("zh_Hans");
        assert_eq!(count(1_000_000), "1,000,000");
        set_language("pt_BR");
        assert_eq!(count(4812), "4.812");
        set_language("cs");
        assert_eq!(count(4812), "4\u{a0}812");
        set_language("ko");
        assert_eq!(count(4812), "4,812");
    }

    #[test]
    fn prices_are_written_the_way_the_language_writes_them() {
        set_language("en");
        assert_eq!(money(400, "eur"), "€4");
        assert_eq!(money(450, "EUR"), "€4.50");
        assert_eq!(money(4805, "usd"), "$48.05");
        assert_eq!(money(400, "chf"), "CHF\u{a0}4");
        assert_eq!(money(123_456, "eur"), "€1,234.56");
        set_language("es");
        assert_eq!(money(450, "eur"), "4,50\u{a0}€");
        assert_eq!(money(450, "usd"), "4,50\u{a0}US$");
        assert_eq!(money(400, "gbp"), "4\u{a0}GBP");
        set_language("ru");
        assert_eq!(money(333, "eur"), "3,33\u{a0}€");
        set_language("nl");
        assert_eq!(money(450, "eur"), "€\u{a0}4,50");
        set_language("tr");
        assert_eq!(money(450, "eur"), "€4,50");
        set_language("fr");
        assert_eq!(money(450, "usd"), "4,50\u{a0}$US");
        set_language("ja");
        assert_eq!(money(500, "jpy"), "￥500");
        set_language("pt_BR");
        assert_eq!(money(450, "eur"), "€\u{a0}4,50");
        assert_eq!(money(4805, "usd"), "US$\u{a0}48,05");
        assert_eq!(money(500, "jpy"), "JP¥\u{a0}500");
        set_language("cs");
        assert_eq!(money(450, "eur"), "4,50\u{a0}€");
        assert_eq!(money(4805, "usd"), "48,05\u{a0}US$");
        set_language("ko");
        assert_eq!(money(4805, "usd"), "US$48.05");
        assert_eq!(money(500, "jpy"), "JP¥500");
        // Units without decimals, and with three.
        set_language("en");
        assert_eq!(money(500, "jpy"), "¥500");
        assert_eq!(money(4500, "kwd"), "KWD\u{a0}4.500");
        assert_eq!(money(4000, "kwd"), "KWD\u{a0}4");
        // Stripe still counts Ugandan shillings in hundredths.
        assert_eq!(money(500_000, "ugx"), "UGX\u{a0}5,000");
        // A language without a translation of its own writes as English.
        set_language("xx");
        assert_eq!(money(450, "eur"), "€4.50");
    }

    #[test]
    fn sizes_are_written_the_way_the_language_writes_them() {
        set_language("en");
        assert_eq!(bytes(512), "512\u{a0}B");
        assert_eq!(bytes(2_576_980_378), "2.4\u{a0}GB");
        assert_eq!(bytes(10 * 1024 * 1024 * 1024), "10\u{a0}GB");
        assert_eq!(bytes(150 * 1024 * 1024), "150\u{a0}MB");
        set_language("de");
        assert_eq!(bytes(2_576_980_378), "2,4\u{a0}GB");
        set_language("fr");
        assert_eq!(bytes(2_576_980_378), "2,4\u{a0}Go");
        set_language("ru");
        assert_eq!(bytes(1536), "1,5\u{a0}кБ");
        set_language("cs");
        assert_eq!(bytes(2_576_980_378), "2,4\u{a0}GB");
        set_language("ko");
        assert_eq!(bytes(512), "512byte");
        assert_eq!(bytes(2_576_980_378), "2.4GB");
        set_language("en");
    }
}
