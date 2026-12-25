//! What signs of the system wake, on a clock that only the tests move.
use super::*;
use std::sync::atomic::{AtomicU8, Ordering};
use tokio::sync::mpsc;

fn addresses(last: u8) -> Addresses {
    Addresses {
        v4: (last != 0).then(|| Ipv4Addr::new(198, 51, 100, last).into()),
        v6: None,
    }
}

fn available(available: bool) -> Report {
    Report {
        available: Some(available),
        ..Report::default()
    }
}

/// A device whose address ends in `address`, or that has none at 0.
struct Device {
    connectivity: Arc<Connectivity>,
    address: Arc<AtomicU8>,
    front: watch::Sender<bool>,
    woken: mpsc::UnboundedReceiver<(Verdict, bool)>,
}

impl Device {
    async fn start(address: u8) -> Self {
        let connectivity = Arc::new(Connectivity::default());
        let address = Arc::new(AtomicU8::new(address));
        let (front, in_front) = watch::channel(true);
        let (wake, woken) = mpsc::unbounded_channel();
        let (running, now) = (connectivity.clone(), address.clone());
        tokio::spawn(async move {
            running
                .run(
                    in_front,
                    move || addresses(now.load(Ordering::SeqCst)),
                    move |verdict, unmetered| {
                        let _ = wake.send((verdict, unmetered));
                    },
                )
                .await;
        });
        tokio::task::yield_now().await;
        Self {
            connectivity,
            address,
            front,
            woken,
        }
    }

    fn report(&self, report: Report) {
        self.connectivity.report(report, false, false);
    }

    /// The device joins the network where its address ends in `address`, or
    /// leaves it at 0.
    fn joins(&self, address: u8) {
        self.address.store(address, Ordering::SeqCst);
        self.report(available(address != 0));
    }

    /// What wakes the accounts within `seconds`.
    async fn within(&mut self, seconds: u64) -> Vec<Verdict> {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        std::iter::from_fn(|| self.woken.try_recv().ok())
            .map(|(verdict, _)| verdict)
            .collect()
    }
}

#[tokio::test(start_paused = true)]
async fn the_network_s_return_wakes_the_accounts_within_seconds() {
    let mut device = Device::start(1).await;
    device.joins(0);
    assert_eq!(device.within(60).await, []);
    device.joins(1);
    assert_eq!(device.within(2).await, [Verdict::Returned]);
    // Nothing goes on by itself.
    assert_eq!(device.within(24 * 3600).await, []);
}

#[tokio::test(start_paused = true)]
async fn an_app_started_without_a_network_hears_of_the_first() {
    let mut device = Device::start(0).await;
    device.joins(1);
    assert_eq!(device.within(2).await, [Verdict::Returned]);
}

#[tokio::test(start_paused = true)]
async fn another_network_counts_as_a_return_and_the_rest_as_a_change() {
    let mut device = Device::start(1).await;
    // The same as before, such as a route more.
    device.joins(1);
    assert_eq!(device.within(400).await, [Verdict::Changed]);
    // Another address.
    device.joins(2);
    assert_eq!(device.within(400).await, [Verdict::Returned]);
    // The same address on another network, by the system's own number.
    let on = |network| Report {
        network: Some(network),
        ..available(true)
    };
    device.report(on(7));
    assert_eq!(device.within(400).await, [Verdict::Changed]);
    device.report(on(8));
    assert_eq!(device.within(400).await, [Verdict::Returned]);
    // Away and back between two looks.
    device.report(available(false));
    device.report(available(true));
    assert_eq!(device.within(400).await, [Verdict::Returned]);
}

/// A first address of another kind leaves the connections there are alone.
#[test]
fn an_address_more_is_no_return() {
    let v6 = Some(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2).into());
    let more = Addresses { v6, ..addresses(1) };
    assert!(!more.lost(addresses(1)));
    assert!(addresses(1).lost(more));
}

/// A service that manages none of the computer's connections says that there
/// is no network, though there is one.
#[tokio::test(start_paused = true)]
async fn a_system_that_never_saw_a_network_is_not_believed() {
    let mut device = Device::start(1).await;
    device.report(available(false));
    assert_eq!(device.within(400).await, [Verdict::Changed]);
}

#[tokio::test(start_paused = true)]
async fn waking_waits_for_the_network() {
    let mut device = Device::start(1).await;
    device.connectivity.woke();
    assert_eq!(device.within(2).await, [Verdict::Returned]);

    // The network is there a while after the device woke, and nothing tells.
    tokio::time::sleep(Duration::from_secs(3600)).await;
    device.address.store(0, Ordering::SeqCst);
    device.connectivity.woke();
    assert_eq!(device.within(5).await, []);
    device.address.store(1, Ordering::SeqCst);
    assert_eq!(device.within(10).await, [Verdict::Returned]);
}

/// That there is a network is what the system said before the sleep, so the
/// accounts wait for an address.
#[tokio::test(start_paused = true)]
async fn waking_does_not_take_the_network_from_before_for_granted() {
    let mut device = Device::start(1).await;
    device.joins(1);
    device.within(3600).await;
    device.address.store(0, Ordering::SeqCst);
    device.connectivity.woke();
    assert_eq!(device.within(5).await, []);
    device.address.store(1, Ordering::SeqCst);
    assert_eq!(device.within(10).await, [Verdict::Returned]);

    // Where no address was ever found, the system's word counts.
    let mut device = Device::start(0).await;
    device.report(available(true));
    device.within(3600).await;
    device.connectivity.woke();
    assert_eq!(device.within(2).await, [Verdict::Returned]);
}

/// A connection that comes and goes every few seconds wakes the accounts ever
/// less often, and its last return is never lost.
#[tokio::test(start_paused = true)]
async fn a_flapping_network_wakes_the_accounts_ever_less_often() {
    let mut device = Device::start(1).await;
    let mut woken = 0;
    for _ in 0..360 {
        device.joins(0);
        woken += device.within(4).await.len();
        device.joins(1);
        woken += device.within(6).await.len();
    }
    // An hour of it: 5, 10, 20 seconds and so on to five minutes.
    assert!((10..=20).contains(&woken), "{woken}");
    device.joins(0);
    device.within(5).await;
    device.joins(1);
    assert_eq!(device.within(301).await, [Verdict::Returned]);

    // After a quiet time a return wakes them at once again, and time asleep
    // is quiet too.
    device.within(1).await;
    crate::net::sleep_for(Duration::from_secs(8 * 3600));
    device.connectivity.woke();
    assert_eq!(device.within(2).await, [Verdict::Returned]);
}

#[tokio::test(start_paused = true)]
async fn an_app_behind_others_waits_until_it_is_in_front() {
    let mut device = Device::start(1).await;
    device.front.send_replace(false);
    device.joins(0);
    device.joins(2);
    assert_eq!(device.within(30).await, []);
    device.front.send_replace(true);
    assert_eq!(device.within(2).await, [Verdict::Returned]);

    // Back after a moment, nothing happened. After longer, the system may
    // have ended its connections.
    device.within(600).await;
    device.front.send_replace(false);
    device.within(10).await;
    device.front.send_replace(true);
    assert_ne!(device.within(400).await, [Verdict::Returned]);
    device.front.send_replace(false);
    device.within(1).await;
    crate::net::sleep_for(Duration::from_secs(300));
    device.within(1).await;
    device.front.send_replace(true);
    assert_eq!(device.within(2).await, [Verdict::Returned]);
}
