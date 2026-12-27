//! The form of the LDAP server that an account finds people on
//! (ui/components/directory-server-fields.slint).

use crate::DirectoryServerForm;
use flectar_mail_core::directory_server::DirectoryServer;

/// A new server's form, with the usual port of LDAP over TLS.
pub(super) fn blank() -> DirectoryServerForm {
    DirectoryServerForm {
        port: "636".into(),
        ..Default::default()
    }
}

pub(super) fn form(server: &DirectoryServer) -> DirectoryServerForm {
    DirectoryServerForm {
        host: server.host.as_str().into(),
        port: server.port.to_string().into(),
        starttls: server.starttls,
        base: server.base.as_str().into(),
        user: server.user.as_str().into(),
        password: server.password.as_str().into(),
    }
}

/// The server that the form describes. A port that is no port is 0, which
/// the core turns down.
pub(super) fn typed(form: &DirectoryServerForm) -> DirectoryServer {
    DirectoryServer {
        host: form.host.as_str().into(),
        port: form.port.trim().parse().unwrap_or(0),
        starttls: form.starttls,
        base: form.base.as_str().into(),
        user: form.user.as_str().into(),
        password: form.password.as_str().into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_and_its_server_say_the_same() {
        let server = DirectoryServer {
            host: "ldap.corp.example".into(),
            port: 389,
            starttls: true,
            base: "dc=corp,dc=example".into(),
            user: "uid=ann".into(),
            password: "secret".into(),
        };
        assert!(typed(&form(&server)) == server);
    }

    #[test]
    fn only_a_port_is_taken_for_one() {
        for (text, port) in [(" 3269 ", 3269), ("", 0), ("ldaps", 0), ("70000", 0)] {
            let form = DirectoryServerForm {
                port: text.into(),
                ..blank()
            };
            assert_eq!(typed(&form).port, port, "{text}");
        }
        assert_eq!(typed(&blank()).port, 636);
    }
}
