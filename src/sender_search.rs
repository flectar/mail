//! "Find mail from this sender" in the menus of a list row and of a message's
//! sender (#1927). It fills in the main window's search field as someone would
//! type it and leaves the cursor there, so they can go on with more words.

use super::*;

pub(super) fn attach(reader: &ReaderRef) {
    let host = reader.host();
    reader.global::<SenderSearch>().on_find(move |address| {
        if let Some(reader) = host.upgrade() {
            reader.raise_main();
            find(reader.app(), &address);
        }
    });
}

/// The search for mail from `address`. Quotes, parentheses and spaces, which
/// an address can have before its `@`, end a word of a search, so each part
/// between them is looked for.
fn query(address: &str) -> String {
    address
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '(' | ')'))
        .filter(|part| !part.is_empty())
        .map(|part| format!("from:{part}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn find(app: &AppWindow, address: &str) {
    let query = query(address);
    if query.is_empty() {
        return;
    }
    app.set_search_query(query.as_str().into());
    app.global::<SenderSearch>().set_filled(true);
    if app.get_active_view() == "mail" {
        let commands = app.global::<MenuCommands>();
        commands.set_command("search".into());
        commands.set_asked(commands.get_asked().wrapping_add(1));
    } else {
        // The mail view goes to the field as it comes.
        app.set_active_view("mail".into());
    }
    app.invoke_search_changed(query.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_becomes_a_search_for_its_sender() {
        assert_eq!(query("ana@example.com"), "from:ana@example.com");
        assert_eq!(query("ana+shop@example.com"), "from:ana+shop@example.com");
        assert_eq!(
            query("\"ana maria\"@example.com"),
            "from:ana from:maria from:@example.com"
        );
        assert_eq!(query(" "), "");
    }
}
