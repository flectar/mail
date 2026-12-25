//! "Text encoding" in a message's More menu: a message that names the wrong
//! encoding, or none, reads in the one the user picks
//! (`Core::body_in_encoding`). It lasts until the message opens again.

use super::*;
use crate::reader_host::{shown_conversation_message, with_messages};

struct Env {
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    static ENV: RefCell<Option<Rc<Env>>> = const { RefCell::new(None) };
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    ENV.set(Some(Rc::new(Env {
        state: Rc::clone(state),
        runtime: runtime.clone(),
    })));
    attach(&ReaderRef::main(app));
}

/// Read the message a reader shows again, from its menu.
pub(super) fn attach(reader: &ReaderRef) {
    let Some(env) = ENV.with_borrow(Clone::clone) else {
        return;
    };
    let host = reader.host();
    reader.global::<TextEncoding>().on_read_in(move |charset| {
        let charset = (!charset.is_empty()).then(|| charset.to_string());
        read_in(&host, &env, charset);
    });
}

fn read_in(host: &ReaderHost, env: &Rc<Env>, charset: Option<String>) {
    let key = host.key();
    let core = env
        .state
        .borrow()
        .core
        .as_ref()
        .map(CoreMailSource::account_preferences_core);
    let (Some(core), Some(id)) = (core, shown_conversation_message(&env.state, key)) else {
        return;
    };
    let task = env
        .runtime
        .spawn(async move { core.body_in_encoding(id, charset).await });
    let abort = task.abort_handle();
    let (host, env) = (host.clone(), Rc::clone(env));
    if slint::spawn_local(async move {
        let result = match task.await {
            Ok(result) => result.map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        let Some(reader) = host.upgrade() else {
            return;
        };
        let (text, html) = match result {
            Ok(body) => body,
            Err(error) => {
                crate::undo::tell(
                    reader.app(),
                    UiMessage::detail("Could not show the message: {}", error),
                );
                return;
            }
        };
        with_messages(&env.state, key, |messages| {
            if let Some(message) = messages
                .iter_mut()
                .find(|message| i64::from(message.id) == id)
            {
                message.html = Some(crate::mail::readable_message_html(
                    html.as_deref(),
                    text.as_deref(),
                    &message.preview,
                ));
                message.text = text;
            }
        });
        if shown_conversation_message(&env.state, key) == Some(id) {
            crate::reader_host::show_again(&reader, &env.state, &env.runtime);
        }
    })
    .is_err()
    {
        abort.abort();
    }
}
