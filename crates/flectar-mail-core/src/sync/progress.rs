//! Ends a check that stands still. Each request to a server has a time limit
//! of its own, but a check also waits for what has none, such as the device's
//! store of sign-ins. It may take as long as it needs while it gets on: only
//! one in which nothing happened for [`LIMIT`] ends, and the log says where.

use crate::error::{CoreError, Result};
use crate::net::timeouts;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

/// How long a check may stand still. More than one request takes with a new
/// sign-in and another try, for a server that takes the standard time.
const LIMIT: Duration = Duration::from_secs(10 * 60);

/// Where a check is.
#[derive(Clone, Copy)]
struct Place {
    step: &'static str,
    folder_id: Option<i64>,
    /// When it last got on. None while it does what has a limit of its own.
    since: Option<Instant>,
}

tokio::task_local! {
    static PLACE: Arc<Mutex<Place>>;
}

fn change(with: impl FnOnce(&mut Place)) {
    // Nobody watches work outside a check.
    let _ = PLACE.try_with(|place| with(&mut place.lock().unwrap_or_else(PoisonError::into_inner)));
}

/// The check begins `step`, in the folder with the id `folder_id` if it is
/// about one.
pub(crate) fn at(step: &'static str, folder_id: Option<i64>) {
    change(|place| {
        *place = Place {
            step,
            folder_id,
            since: Some(Instant::now()),
        }
    });
}

/// The check got on, as with an answer from the server.
pub(crate) fn moved() {
    change(|place| place.since = place.since.map(|_| Instant::now()));
}

/// Runs `work`, which sets limits of its own and may take long, such as a
/// large download. Within such work it changes nothing.
pub(crate) async fn own_limits<F: Future>(work: F) -> F::Output {
    let mut before = None;
    change(|place| before = place.since.take());
    let done = work.await;
    change(|place| place.since = before.map(|_| Instant::now()));
    done
}

/// Runs `work` of the account's check, and ends it once it stands still.
pub(crate) async fn watched<T>(
    account_id: i64,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let limit = timeouts::scaled(LIMIT);
    let place = Arc::new(Mutex::new(Place {
        step: "signing in",
        folder_id: None,
        since: Some(Instant::now()),
    }));
    let stood_still = async {
        loop {
            let now = *place.lock().unwrap_or_else(PoisonError::into_inner);
            let end = now.since.unwrap_or_else(Instant::now) + limit;
            if end <= Instant::now() {
                return now;
            }
            tokio::time::sleep_until(end).await;
        }
    };
    tokio::select! {
        biased;
        done = PLACE.scope(Arc::clone(&place), work) => done,
        Place { step, folder_id, .. } = stood_still => {
            tracing::warn!(account_id, step, folder_id, "a check stood still and was ended");
            Err(CoreError::Network(format!("the check for new mail stood still ({step})")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALMOST: Duration = Duration::from_secs(9 * 60);

    #[tokio::test(start_paused = true)]
    async fn a_check_ends_where_it_stands_still() {
        let started = Instant::now();
        let check = watched(1, async {
            at("reading the folders", None);
            tokio::time::sleep(ALMOST).await;
            at("reading a folder", Some(3));
            std::future::pending::<Result<()>>().await
        });
        let error = check.await.unwrap_err().to_string();
        assert!(error.contains("(reading a folder)"), "{error}");
        assert_eq!(started.elapsed().as_secs(), (ALMOST + LIMIT).as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_check_that_gets_on_goes_to_its_end() {
        let check = watched(1, async {
            at("reading a folder", Some(3));
            for _ in 0..20 {
                tokio::time::sleep(ALMOST).await;
                moved();
            }
            own_limits(tokio::time::sleep(3 * LIMIT)).await;
            tokio::time::sleep(ALMOST).await;
            Ok(7)
        });
        assert_eq!(check.await.unwrap(), 7);
    }

    #[tokio::test(start_paused = true)]
    async fn work_with_limits_of_its_own_keeps_them_to_its_end() {
        let check = watched(1, async {
            own_limits(async {
                own_limits(tokio::time::sleep(LIMIT)).await;
                tokio::time::sleep(3 * LIMIT).await;
            })
            .await;
            std::future::pending::<Result<()>>().await
        });
        let started = Instant::now();
        assert!(check.await.is_err());
        // It is watched again after all of it.
        assert_eq!(started.elapsed(), 5 * LIMIT);
    }

    #[tokio::test(start_paused = true)]
    async fn an_account_that_waits_longer_for_its_server_gets_longer() {
        let slow = Duration::from_secs(60);
        let check = timeouts::scope(slow, async {
            watched(1, async {
                tokio::time::sleep(LIMIT + ALMOST).await;
                Ok(())
            })
            .await
        });
        assert!(check.await.is_ok());
    }
}
