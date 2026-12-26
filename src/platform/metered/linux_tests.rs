//! The portal and NetworkManager, played by services on a bus that only the
//! test uses.

use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use zbus::object_server::SignalEmitter;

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

    fn builder(&self) -> zbus::connection::Builder<'_> {
        zbus::connection::Builder::address(self.address.as_str()).unwrap()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

struct Portal {
    available: bool,
    metered: bool,
}

#[zbus::interface(name = "org.freedesktop.portal.NetworkMonitor")]
impl Portal {
    fn get_available(&self) -> bool {
        self.available
    }

    fn get_metered(&self) -> bool {
        self.metered
    }

    #[zbus(signal, name = "changed")]
    async fn changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct Manager {
    state: u32,
    metered: u32,
    primary: &'static str,
}

#[zbus::interface(name = "org.freedesktop.NetworkManager")]
impl Manager {
    #[zbus(property)]
    fn state(&self) -> u32 {
        self.state
    }

    #[zbus(property)]
    fn metered(&self) -> u32 {
        self.metered
    }

    #[zbus(property)]
    fn primary_connection(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(self.primary).unwrap()
    }
}

async fn next(reports: &mut UnboundedReceiver<Report>) -> Report {
    tokio::time::timeout(Duration::from_secs(20), reports.recv())
        .await
        .expect("a report")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_portal_tells_of_the_network() {
    const PATH: &str = "/org/freedesktop/portal/desktop";
    let bus = Bus::start();
    let service = bus
        .builder()
        .name("org.freedesktop.portal.Desktop")
        .unwrap()
        .serve_at(
            PATH,
            Portal {
                available: true,
                metered: false,
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    let session = bus.builder().build().await.unwrap();
    let (told, mut reports) = unbounded_channel();
    let following = tokio::spawn(async move {
        portal(&session, &move |report| {
            let _ = told.send(report);
        })
        .await
    });
    assert_eq!(next(&mut reports).await, answer(true, false, None));

    let portal = service
        .object_server()
        .interface::<_, Portal>(PATH)
        .await
        .unwrap();
    for (available, metered) in [(false, false), (true, true), (true, true)] {
        {
            let mut portal = portal.get_mut().await;
            portal.available = available;
            portal.metered = metered;
        }
        Portal::changed(portal.signal_emitter()).await.unwrap();
        assert_eq!(next(&mut reports).await, answer(available, metered, None));
    }
    following.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_portal_network_manager_tells() {
    let bus = Bus::start();
    let service = bus
        .builder()
        .name(NETWORK_MANAGER)
        .unwrap()
        .serve_at(
            NETWORK_MANAGER_PATH,
            Manager {
                state: 70,
                metered: 4,
                primary: "/org/freedesktop/NetworkManager/ActiveConnection/3",
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    let system = bus.builder().build().await.unwrap();
    assert!(!portal(&system, &|_| panic!("there is no portal")).await);

    let (told, mut reports) = unbounded_channel();
    let following = tokio::spawn(async move {
        network_manager(&system, &move |report| {
            let _ = told.send(report);
        })
        .await;
    });
    assert_eq!(next(&mut reports).await, answer(true, false, Some(3)));

    let manager = service
        .object_server()
        .interface::<_, Manager>(NETWORK_MANAGER_PATH)
        .await
        .unwrap();
    let emitter = manager.signal_emitter().clone();
    // Asleep, without a connection.
    {
        let mut manager = manager.get_mut().await;
        manager.state = 10;
        manager.primary = "/";
        manager.state_changed(&emitter).await.unwrap();
    }
    assert_eq!(next(&mut reports).await, answer(false, false, None));
    // And on a phone's hotspot.
    {
        let mut manager = manager.get_mut().await;
        manager.state = 70;
        manager.metered = 3;
        manager.primary = "/org/freedesktop/NetworkManager/ActiveConnection/4";
        manager.state_changed(&emitter).await.unwrap();
    }
    assert_eq!(next(&mut reports).await, answer(true, true, Some(4)));
    following.abort();
}

#[test]
fn no_network_says_nothing_of_the_cost() {
    assert_eq!(answer(false, true, None).metered, None);
    assert_eq!(answer(true, true, None).metered, Some(true));
}

/// Setting the clock cancels the timer as resuming does. Neither happens
/// here, so it only has to stay quiet.
#[tokio::test]
async fn a_computer_that_stays_awake_reports_no_waking() {
    let (told, mut woken) = unbounded_channel();
    let following = tokio::spawn(follow_waking(move || {
        let _ = told.send(());
    }));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!following.is_finished());
    assert!(woken.try_recv().is_err());
    following.abort();
}
