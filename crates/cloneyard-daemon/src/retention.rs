//! Retention: once a day the daemon drops the hook events and telemetry of days that ended too long ago.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::Retention;
use crate::handoff::REST;
use crate::node::Node;

const DAY: Duration = Duration::from_hours(24);

/// Drops what `retention` no longer keeps, at once and then every day.
pub(crate) async fn drop_old(node: Arc<Node>, retention: Retention) {
    while let Some(day) = first_kept(retention, SystemTime::now()) {
        let rest = match drop_before(&node, day).await {
            Ok(dropped) => {
                if dropped > 0 {
                    tracing::info!(
                        rows = dropped,
                        "dropped the hook events and telemetry older than {} days",
                        retention.days
                    );
                }
                DAY
            }
            Err(error) => {
                tracing::error!(
                    error = format!("{error:#}"),
                    "cannot drop old hook events and telemetry, trying again in {} minutes",
                    REST.as_secs() / 60
                );
                REST
            }
        };
        tokio::time::sleep(rest).await;
    }
}

/// Drops everything from before day `day`, a part at a time, so the database's other work gets its turn in between.
async fn drop_before(node: &Node, day: i64) -> anyhow::Result<usize> {
    let mut dropped = 0;
    loop {
        match node.store.drop_before(day).await? {
            0 => return Ok(dropped),
            more => dropped += more,
        }
    }
}

/// The first day that `retention` keeps at `now`, counted from the Unix epoch in UTC, or `None` when it keeps every day.
fn first_kept(retention: Retention, now: SystemTime) -> Option<i64> {
    if retention.days == 0 {
        return None;
    }
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let today = i64::try_from(since.as_secs() / DAY.as_secs()).unwrap_or(i64::MAX);
    Some(today - i64::from(retention.days))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::{DAY, first_kept};
    use crate::config::Retention;

    #[test]
    fn keeps_whole_days_back_from_today_and_every_day_with_0() {
        let kept = |days, now| first_kept(Retention { days }, UNIX_EPOCH + now);
        let midnight = 20_818 * DAY;
        let last_second = Duration::from_secs(86_399);

        assert_eq!(kept(30, midnight), Some(20_788));
        assert_eq!(kept(30, midnight + last_second), Some(20_788));
        assert_eq!(kept(30, midnight + DAY), Some(20_789));
        assert_eq!(kept(0, midnight), None);
    }
}
