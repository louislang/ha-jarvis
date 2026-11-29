//! The mute use case: the mute requests of the satellites and the end of their timed mutes.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use jiff::SignedDuration;
use jiff::Timestamp;
use rand::rngs::StdRng;
use serde_json::Map;
use tokio::sync::watch;

use crate::domain::decide::Decision;
use crate::domain::mute;
use crate::domain::mute::Mute;
use crate::domain::mute::MuteRequest;
use crate::domain::mute::Plan;
use crate::domain::responses::Pools;
use crate::domain::state::EntityId;
use crate::domain::state::ServiceCall;
use crate::domain::state_cache::StateCache;
use crate::ports::Clock;
use crate::ports::Home;
use crate::ports::MuteStore;

/// The longest wait for the hot cache to show the state of a mute switch call.
pub const MUTE_WAIT: Duration = Duration::from_secs(5);

/// Decides the mute requests with the hot cache, and unmutes at the end of a timed mute.
pub struct MuteDesk {
    /// The house, which unmutes the switches.
    home: Arc<dyn Home>,
    /// The time of a request.
    clock: Arc<dyn Clock>,
    /// The hot cache, which has the mute switches.
    cache: watch::Receiver<StateCache>,
    /// The timed mutes by satellite.
    mutes: tokio::sync::Mutex<BTreeMap<String, Mute>>,
    /// True while a local training run holds the desk.
    held: watch::Sender<bool>,
    /// The store of the timed mutes.
    store: Arc<dyn MuteStore>,
}

impl MuteDesk {
    /// A desk on `home`, `clock`, the hot cache `cache` and the timed mutes of `store`, each with
    /// its end. Logs a failed load and starts with no mutes.
    pub async fn new(
        home: Arc<dyn Home>,
        clock: Arc<dyn Clock>,
        cache: watch::Receiver<StateCache>,
        store: Arc<dyn MuteStore>,
    ) -> Arc<Self> {
        let loaded = store.load().await.unwrap_or_else(|error| {
            tracing::warn!("the timed mutes did not load: {error:#}");
            Vec::new()
        });
        let mutes = loaded
            .iter()
            .map(|mute| (mute.satellite.clone(), mute.clone()));
        let desk = Arc::new(Self {
            home,
            clock,
            cache,
            mutes: tokio::sync::Mutex::new(mutes.collect()),
            held: watch::Sender::new(false),
            store,
        });
        for mute in loaded {
            tokio::spawn(Arc::clone(&desk).end(mute));
        }
        desk
    }

    /// The reply to `request` from `satellite` with `pools` and `rng`: the `switch.turn_on` call
    /// on the mute switch of the satellite in the current hot cache, else a `failure` reply. Also
    /// the call of a `Mute` plan, which ends at the time now plus its seconds.
    ///
    /// # Panics
    ///
    /// A holder of the lock of `rng` panicked.
    #[must_use]
    pub fn decide(
        self: &Arc<Self>,
        request: &MuteRequest,
        satellite: Option<&str>,
        pools: &Pools,
        rng: &Mutex<StdRng>,
    ) -> (Decision, Option<MuteCall>) {
        let plan = mute::plan(request, &self.cache.borrow(), satellite);
        let rng = &mut rng.lock().expect("no lock holder panics");
        let decision = mute::answer(&plan, request, pools, rng);
        let call = match (plan, satellite) {
            (Plan::Mute { switch, seconds }, Some(satellite)) => Some(MuteCall {
                desk: Arc::clone(self),
                satellite: satellite.to_owned(),
                switch,
                end: seconds
                    .map(|seconds| self.clock.now() + SignedDuration::from_secs(seconds.into())),
            }),
            _ => None,
        };
        (decision, call)
    }

    /// Holds the desk for a local training run, after the end that unmutes now. No end unmutes
    /// until the `Hold` drops.
    pub async fn hold(self: &Arc<Self>) -> Hold {
        let _mutes = self.mutes.lock().await;
        self.held.send_replace(true);
        Hold {
            desk: Arc::clone(self),
        }
    }

    /// Keeps the mute of `satellite` on `switch` until `end` once the hot cache shows `switch`
    /// `on`, in place of the mute of the satellite, saves the mutes and starts its end. A mute with
    /// no `end` removes the mute of the satellite and saves the mutes. Logs a switch that the hot cache does not show `on`
    /// within `MUTE_WAIT`, and keeps nothing.
    async fn started(
        self: &Arc<Self>,
        satellite: String,
        switch: EntityId,
        end: Option<Timestamp>,
    ) {
        let Some(updated) = self.shown(&switch, "on").await else {
            tracing::warn!("the mute switch {} did not turn on", switch.0);
            return;
        };
        let mut mutes = self.mutes.lock().await;
        let Some(end) = end else {
            mutes.remove(&satellite);
            self.save(&mutes).await;
            return;
        };
        let mute = Mute {
            satellite,
            switch,
            end,
            updated,
        };
        mutes.insert(mute.satellite.clone(), mute.clone());
        self.save(&mutes).await;
        tokio::spawn(Arc::clone(self).end(mute));
    }

    /// Saves `mutes` in the store. Logs a failed save.
    async fn save(&self, mutes: &BTreeMap<String, Mute>) {
        let mutes: Vec<Mute> = mutes.values().cloned().collect();
        if let Err(error) = self.store.save(&mutes).await {
            tracing::warn!("the timed mutes did not save: {error:#}");
        }
    }

    /// Waits until the hot cache has a state of the switch of `mute`, until the end of `mute` and
    /// until no run holds the desk. Then, under the lock, removes and saves `mute` while its
    /// satellite still has it, and unmutes its switch when `unmutes` gives true.
    async fn end(self: Arc<Self>, mute: Mute) {
        let switch = mute.switch.0.as_str();
        _ = self
            .cache
            .clone()
            .wait_for(|cache| cache.states.contains_key(switch))
            .await;
        let left = self.clock.now().duration_until(mute.end);
        tokio::time::sleep(Duration::try_from(left).unwrap_or_default()).await;
        let mut held = self.held.subscribe();
        let mut mutes = loop {
            _ = held.wait_for(|held| !held).await;
            let mutes = self.mutes.lock().await;
            if !*held.borrow() {
                break mutes;
            }
        };
        if mutes.get(&mute.satellite) != Some(&mute) {
            return;
        }
        mutes.remove(&mute.satellite);
        self.save(&mutes).await;
        let unmutes = mute::unmutes(&mute, &self.cache.borrow());
        if unmutes {
            self.unmute(&mute.switch).await;
        }
    }

    /// Calls `switch.turn_off` on `switch`, then waits until the hot cache shows it `off`, for at
    /// most `MUTE_WAIT`. Logs a failed call.
    async fn unmute(&self, switch: &EntityId) {
        let call = ServiceCall {
            domain: "switch".to_owned(),
            service: "turn_off".to_owned(),
            target: vec![switch.0.clone()],
            data: Map::new(),
            return_response: false,
        };
        match self.home.call(call).await {
            Ok(_) => {
                self.shown(switch, "off").await;
            }
            Err(error) => tracing::warn!("the unmute of {} failed: {error:#}", switch.0),
        }
    }

    /// The `last_updated` of `switch` once the hot cache shows it in `state`, or `None` after
    /// `MUTE_WAIT`.
    async fn shown(&self, switch: &EntityId, state: &str) -> Option<Timestamp> {
        let mut cache = self.cache.clone();
        let shown = cache.wait_for(|cache| updated(cache, switch, state).is_some());
        let shown = tokio::time::timeout(MUTE_WAIT, shown).await.ok()?.ok()?;
        updated(&shown, switch, state)
    }
}

/// The `last_updated` of `switch` in `cache` when its state is `state`.
fn updated(cache: &StateCache, switch: &EntityId, state: &str) -> Option<Timestamp> {
    let shown = cache.states.get(switch.0.as_str())?;
    (shown.state == state).then_some(shown.last_updated)
}

/// The `switch.turn_on` call of a `Mute` plan.
pub struct MuteCall {
    /// The desk that keeps the mute.
    desk: Arc<MuteDesk>,
    /// The satellite of the request.
    satellite: String,
    /// The mute switch of the satellite.
    switch: EntityId,
    /// The end of a timed mute.
    end: Option<Timestamp>,
}

impl MuteCall {
    /// The result of `call`, which makes the call. After a success, the desk keeps the mute.
    ///
    /// # Errors
    ///
    /// `call` fails.
    pub async fn made(self, call: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
        let made = call.await;
        if made.is_ok() {
            let Self {
                desk,
                satellite,
                switch,
                end,
            } = self;
            desk.started(satellite, switch, end).await;
        }
        made
    }
}

/// The hold of a local training run on a mute desk. Its drop lets the ends unmute.
#[must_use]
pub struct Hold {
    /// The held desk.
    desk: Arc<MuteDesk>,
}

impl Drop for Hold {
    /// Lets the ends of the desk unmute.
    fn drop(&mut self) {
        self.desk.held.send_replace(false);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::testing::fakes;
    use crate::testing::fakes::FakeClock;
    use crate::testing::fakes::FakeHome;
    use crate::testing::fakes::FakeMuteStore;

    /// A desk on a `FakeHome`, `store` and the hot cache `cache`, with the clock `second`s after
    /// the Unix epoch.
    async fn on_store(
        store: &Arc<FakeMuteStore>,
        cache: StateCache,
        second: i64,
    ) -> (Arc<FakeHome>, watch::Sender<StateCache>, Arc<MuteDesk>) {
        let home = Arc::new(FakeHome::default());
        let (cache, receiver) = watch::channel(cache);
        let clock = Arc::new(FakeClock(Timestamp::from_second(second).expect("a time")));
        let store = Arc::clone(store) as _;
        let desk = MuteDesk::new(Arc::clone(&home) as _, clock, receiver, store).await;
        (home, cache, desk)
    }

    /// A desk on a `FakeHome`, an empty store and the reference house, with the clock at the
    /// Unix epoch.
    async fn desk() -> (Arc<FakeHome>, watch::Sender<StateCache>, Arc<MuteDesk>) {
        on_store(&Arc::default(), StateCache::load(fakes::house()), 0).await
    }

    /// The `switch.turn_off` call on the Kitchen mute switch.
    fn kitchen_off() -> ServiceCall {
        ServiceCall {
            domain: "switch".to_owned(),
            service: "turn_off".to_owned(),
            target: vec!["switch.carson_kitchen_mute_microphones".to_owned()],
            data: Map::new(),
            return_response: false,
        }
    }

    /// AC-20.8-2.
    #[tokio::test(start_paused = true)]
    async fn ac_20_8_2_a_person_wins_and_a_mute_without_duration_stays() -> anyhow::Result<()> {
        for duration in [Some("ten minutes"), None] {
            let (home, cache, desk) = desk().await;
            fakes::switch_kitchen(&cache, "on", 1);
            fakes::mute_kitchen(&desk, duration).await?;
            if duration.is_some() {
                fakes::switch_kitchen(&cache, "off", 60);
                fakes::switch_kitchen(&cache, "on", 120);
            }
            tokio::time::sleep(Duration::from_hours(24)).await;
            assert_eq!(home.calls(), [], "unmuted after {duration:?}");
        }
        Ok(())
    }

    /// AC-20.8-3.
    #[tokio::test(start_paused = true)]
    async fn ac_20_8_3_a_switch_that_stays_off_keeps_no_mute() -> anyhow::Result<()> {
        let log = tempfile::NamedTempFile::new()?;
        let _default = tracing::dispatcher::set_default(&fakes::log_dispatch(&log)?);
        let (home, cache, desk) = desk().await;
        fakes::mute_kitchen(&desk, Some("ten minutes")).await?;
        fakes::switch_kitchen(&cache, "on", 6);
        tokio::time::sleep(Duration::from_secs(3600)).await;
        let text = fs::read_to_string(log.path())?;
        assert!(text.contains(" WARN "), "the log is {text:?}");
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// AC-20.9-2.
    #[tokio::test(start_paused = true)]
    async fn ac_20_9_2_a_new_desk_ends_the_stored_mute() -> anyhow::Result<()> {
        let store = Arc::new(FakeMuteStore::default());
        let (_, cache, desk) = on_store(&store, StateCache::load(fakes::house()), 0).await;
        fakes::switch_kitchen(&cache, "on", 1);
        fakes::mute_kitchen(&desk, Some("ten minutes")).await?;
        let (home, _cache, _desk) = on_store(&store, cache.borrow().clone(), 120).await;
        tokio::time::sleep(Duration::from_millis(479_999)).await;
        assert_eq!(home.calls(), []);
        tokio::time::sleep(Duration::from_millis(2)).await;
        assert_eq!(home.calls(), [kitchen_off()]);
        Ok(())
    }

    /// AC-20.9-3.
    #[tokio::test(start_paused = true)]
    async fn ac_20_9_3_a_passed_end_unmutes_after_the_first_load() -> anyhow::Result<()> {
        let mute = Mute {
            satellite: "assist_satellite.carson_kitchen".to_owned(),
            switch: EntityId("switch.carson_kitchen_mute_microphones".to_owned()),
            end: Timestamp::from_second(600)?,
            updated: Timestamp::from_second(1)?,
        };
        let store = Arc::new(FakeMuteStore::default());
        store.mutes.lock().expect("no test panics").push(mute);
        let (home, cache, _desk) = on_store(&store, StateCache::default(), 3600).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(home.calls(), []);
        cache.send_replace(StateCache::load(fakes::house()));
        fakes::switch_kitchen(&cache, "on", 1);
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(home.calls(), [kitchen_off()]);
        Ok(())
    }
}
