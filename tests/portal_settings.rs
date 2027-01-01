//! The desktop's settings as Slint's backend asks the portal for them while the app prepares its
//! window (patches/slint-winit, 0057). The portal is played by a service on a bus that only the
//! test uses.
#![cfg(linux_desktop)]
#![allow(unexpected_cfgs)] // slint_nightly_test, which only Slint's crates declare

use futures::StreamExt;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use zbus::connection::Builder;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};

#[path = "../crates/i-slint-backend-winit/portal_settings.rs"]
mod portal_settings;
use portal_settings::{Answers, Key, ask_ahead};

const PATH: &str = "/org/freedesktop/portal/desktop";
const SCHEME: Key = ("org.freedesktop.appearance", "color-scheme");
const FONT: Key = ("org.gnome.desktop.interface", "font-name");
const LIMIT: Duration = Duration::from_secs(20);

/// Starts no services of the system's, as a session's own bus would.
const CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC
 "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>"#;

/// A bus that ends with the test.
struct Bus {
    daemon: Child,
    address: String,
    _config: tempfile::NamedTempFile,
}

impl Bus {
    fn start() -> Self {
        let config = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(config.path(), CONFIG).unwrap();
        let mut daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.path().display()))
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is installed");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            daemon,
            address: address.trim().to_owned(),
            _config: config,
        }
    }

    fn with(&self, portal: impl zbus::object_server::Interface) -> zbus::Connection {
        zbus::block_on(async {
            Builder::address(self.address.as_str())?
                .name("org.freedesktop.portal.Desktop")?
                .serve_at(PATH, portal)?
                .build()
                .await
        })
        .unwrap()
    }

    fn ask(&self, keys: &[Key]) -> futures::channel::oneshot::Receiver<zbus::Result<Answers>> {
        let address = self.address.clone();
        ask_ahead(move || Builder::address(address.as_str()), keys.to_vec()).unwrap()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

fn value(key: (&str, &str)) -> zbus::fdo::Result<OwnedValue> {
    let value = match key {
        SCHEME => Value::from(1_u32),
        FONT => Value::from("Cantarell 11"),
        _ => return Err(zbus::fdo::Error::Failed("no such setting".into())),
    };
    Ok(value.try_to_owned().unwrap())
}

/// A portal that counts the questions it was asked, and answers them unless it's `silent`.
#[derive(Clone, Default)]
struct Portal {
    asked: Arc<AtomicUsize>,
    silent: bool,
}

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl Portal {
    async fn read_one(&self, namespace: &str, key: &str) -> zbus::fdo::Result<OwnedValue> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.silent {
            std::future::pending::<()>().await;
        }
        value((namespace, key))
    }

    #[zbus(signal)]
    async fn setting_changed(
        emitter: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Value<'_>,
    ) -> zbus::Result<()>;
}

/// A portal from before version 1.15, whose answers are wrapped once more.
struct OldPortal;

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl OldPortal {
    fn read(&self, namespace: &str, key: &str) -> zbus::fdo::Result<OwnedValue> {
        let value = Value::Value(Box::new(value((namespace, key))?.into()));
        Ok(value.try_to_owned().unwrap())
    }
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < LIMIT, "waited for too long");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The answers as the event loop finds them, without having helped to get them.
fn found(mut asked: futures::channel::oneshot::Receiver<zbus::Result<Answers>>) -> Answers {
    let mut answers = None;
    wait_until(|| {
        answers = asked.try_recv().unwrap();
        answers.is_some()
    });
    answers.unwrap().unwrap()
}

#[test]
fn the_answers_are_there_before_the_event_loop_turns() {
    let bus = Bus::start();
    let _portal = bus.with(Portal::default());
    let values = found(bus.ask(&[SCHEME, ("org.example", "missing"), FONT])).values;
    assert_eq!(values.len(), 3);
    let scheme = values[0].as_ref().unwrap();
    assert_eq!(scheme.downcast_ref::<u32>().unwrap(), 1);
    assert!(values[1].is_none());
    let font = values[2].as_ref().unwrap();
    assert_eq!(font.downcast_ref::<&str>().unwrap(), "Cantarell 11");
}

#[test]
fn an_old_portal_answers_as_well() {
    let bus = Bus::start();
    let _portal = bus.with(OldPortal);
    let values = found(bus.ask(&[SCHEME])).values;
    let scheme = values[0].as_ref().unwrap();
    assert_eq!(scheme.downcast_ref::<u32>().unwrap(), 1);
}

#[test]
fn a_missing_portal_or_bus_ends_the_wait() {
    let bus = Bus::start();
    assert!(found(bus.ask(&[SCHEME])).values[0].is_none());
    let nowhere = ask_ahead(|| Builder::address("unix:path=/nonexistent"), vec![SCHEME]);
    assert!(zbus::block_on(nowhere.unwrap()).unwrap().is_err());
}

/// The backend shows its windows after a while without the answers.
#[test]
fn a_portal_that_never_answers_keeps_only_the_answers_waiting() {
    let bus = Bus::start();
    let portal = Portal {
        silent: true,
        ..Portal::default()
    };
    let _portal = bus.with(portal.clone());
    let mut asked = bus.ask(&[SCHEME]);
    wait_until(|| portal.asked.load(Ordering::SeqCst) == 1);
    std::thread::sleep(Duration::from_millis(100));
    assert!(asked.try_recv().unwrap().is_none());
}

#[test]
fn a_change_after_the_answers_waits_for_the_event_loop() {
    let bus = Bus::start();
    let portal = Portal::default();
    let service = bus.with(portal.clone());
    let mut asked = bus.ask(&[SCHEME]);
    let mut answers = None;
    wait_until(|| {
        answers = asked.try_recv().unwrap();
        answers.is_some()
    });
    zbus::block_on(async {
        let emitter = SignalEmitter::new(&service, PATH)?;
        Portal::setting_changed(&emitter, SCHEME.0, SCHEME.1, Value::from(2_u32)).await
    })
    .unwrap();
    // Long enough for it to arrive while nobody looks.
    std::thread::sleep(Duration::from_millis(100));
    let mut changes = answers.unwrap().unwrap().changes;
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || tell.send(zbus::block_on(changes.next())));
    let change = told.recv_timeout(LIMIT).unwrap().unwrap();
    let (namespace, key, value) = change
        .body()
        .deserialize::<(String, String, OwnedValue)>()
        .unwrap();
    assert_eq!((namespace.as_str(), key.as_str()), SCHEME);
    assert_eq!(value.downcast_ref::<u32>().unwrap(), 2);
}
