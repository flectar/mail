//! The capital letters that Apple gives the titles of menus, which the app's
//! own titles don't have.

/// A title as menus have it on Apple's systems, in the language of the app:
/// Apple capitalizes the words of one in English, Brazilian Portuguese and
/// Turkish, and writes it like a sentence in the other languages.
#[cfg(any(target_os = "macos", uikit_look))]
pub(crate) fn title(text: &str) -> String {
    match crate::number_format::language() {
        language @ ("en" | "pt_BR" | "tr") => title_case(text, language),
        _ => text.to_owned(),
    }
}

/// A title with the capital letters that menus have: "Mark as read" is
/// "Mark as Read". Short words between others stay as they are, and so does one
/// that the choice after the dots follows, as in "Move to…". An address stays
/// as it is written.
fn title_case(title: &str, language: &str) -> String {
    let small_words: &[&str] = match language {
        "pt_BR" => &[
            "a", "ao", "aos", "as", "com", "como", "da", "das", "de", "do", "dos", "e", "em", "na",
            "nas", "no", "nos", "o", "os", "ou", "para", "por", "à", "às",
        ],
        "tr" => &["ve", "veya"],
        _ => &[
            "a", "an", "and", "as", "at", "by", "for", "in", "of", "on", "or", "the", "to", "with",
        ],
    };
    let words: Vec<_> = title.split(' ').collect();
    let last = words.len() - 1;
    let capitalized = |(index, word): (usize, &&str)| {
        let small = small_words.contains(&word.trim_end_matches('…'));
        let between = index > 0 && (index < last || word.ends_with('…'));
        if small && between || word.contains(['@', '/']) {
            return (*word).to_owned();
        }
        let mut letters = word.chars();
        match letters.next() {
            // Turkish has an i with its dot in capitals too.
            Some('i') if language == "tr" => format!("İ{}", letters.as_str()),
            Some(first) => first.to_uppercase().chain(letters).collect(),
            None => String::new(),
        }
    };
    words
        .iter()
        .enumerate()
        .map(capitalized)
        .collect::<Vec<String>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_get_apples_capitals() {
        for (language, title, menu) in [
            ("en", "New message", "New Message"),
            ("en", "Mark as read", "Mark as Read"),
            ("en", "Bring all to front", "Bring All to Front"),
            ("en", "Add or edit link", "Add or Edit Link"),
            ("en", "Move to…", "Move to…"),
            (
                "en",
                "Rename label in ana@example.com",
                "Rename Label in ana@example.com",
            ),
            ("en", "Zoom in", "Zoom In"),
            ("en", "Hide Flectar Mail", "Hide Flectar Mail"),
            ("en", "", ""),
            ("pt_BR", "Fechar janela", "Fechar Janela"),
            (
                "pt_BR",
                "Marcar mensagem como lida",
                "Marcar Mensagem como Lida",
            ),
            ("pt_BR", "Alinhar à direita", "Alinhar à Direita"),
            (
                "pt_BR",
                "Copiar endereço de e-mail",
                "Copiar Endereço de E-mail",
            ),
            ("tr", "Pencereyi kapat", "Pencereyi Kapat"),
            ("tr", "Okundu olarak işaretle", "Okundu Olarak İşaretle"),
            (
                "tr",
                "Adı ve e-posta adresini kopyala",
                "Adı ve E-posta Adresini Kopyala",
            ),
        ] {
            assert_eq!(title_case(title, language), menu);
        }
    }
}
