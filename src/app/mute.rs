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
use crate::domain::state_cache;
use crate::domain::state_cache::StateCache;
use crate::ports::Clock;
use crate::ports::Home;
use crate::ports::Muted;
use crate::ports::Refusal;
use crate::ports::RowStore;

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
    store: Arc<dyn RowStore<Vec<Mute>>>,
}

impl MuteDesk {
    /// A desk on `home`, `clock`, the hot cache `cache` and the timed mutes of `store`, each with
    /// its end. Logs a failed load and starts with no mutes.
    pub async fn new(
        home: Arc<dyn Home>,
        clock: Arc<dyn Clock>,
        cache: watch::Receiver<StateCache>,
        store: Arc<dyn RowStore<Vec<Mute>>>,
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

    /// The satellites that the hot cache shows muted, each with its name and the end of its timed
    /// voice mute while that end still unmutes.
    pub async fn ends(&self) -> Vec<Muted> {
        let mutes = self.mutes.lock().await;
        let cache = self.cache.borrow();
        let satellites = state_cache::muted(&cache);
        let entities = cache.entities.iter();
        let entities = entities.filter(|entity| satellites.contains(&entity.entity_id));
        let ends = entities.map(|entity| Muted {
            satellite: entity.entity_id.clone(),
            name: entity.name.clone(),
            until: mutes
                .get(&entity.entity_id.0)
                .filter(|mute| mute::unmutes(mute, &cache))
                .map(|mute| mute.end),
        });
        ends.collect()
    }

    /// Turns off the mute switch of `satellite` as [`Self::unmute`] does, under the lock of `hold`.
    /// The changed `last_updated` ends a timed mute of the satellite without a second call.
    ///
    /// # Errors
    ///
    /// `Missing` when the satellite has no mute switch, `Busy` while a training run holds the desk.
    pub async fn release(&self, satellite: &str) -> Result<(), Refusal> {
        let switch = state_cache::mute_switch(&self.cache.borrow(), satellite);
        let switch = switch.ok_or(Refusal::Missing)?;
        let _mutes = self.mutes.lock().await;
        if *self.held.borrow() {
            return Err(Refusal::Busy);
        }
        self.unmute(&switch).await;
        Ok(())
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
    use std::mem;
    use std::path::Path;

    use anyhow::Context as _;
    use futures::channel::oneshot;
    use quint_connect::Driver;
    use quint_connect::State as ModelState;
    use quint_connect::Step;
    use quint_connect::quint_run;
    use quint_connect::switch;
    use rand::SeedableRng;
    use serde::Deserialize;
    use tokio::runtime::Runtime;

    use super::*;
    use crate::domain::state::State;
    use crate::testing::fakes;
    use crate::testing::fakes::FakeClock;
    use crate::testing::fakes::FakeHome;
    use crate::testing::fakes::FakeRowStore;
    use crate::testing::fakes::SetClock;

    /// A desk on a `FakeHome`, `store` and the hot cache `cache`, with the clock `second`s after
    /// the Unix epoch.
    async fn on_store(
        store: &Arc<FakeRowStore<Vec<Mute>>>,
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
        let store = Arc::new(FakeRowStore::default());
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

    /// AC-20.11-2. A hold waits for a running release, and a release after the hold is `Busy`.
    #[tokio::test(start_paused = true)]
    async fn ac_20_11_2_a_release_and_a_hold_exclude_each_other() -> anyhow::Result<()> {
        let (home, _cache, desk) = desk().await;
        let (gate, releasing, holding) = (home.delay(), Arc::clone(&desk), Arc::clone(&desk));
        let kitchen = "assist_satellite.carson_kitchen";
        let release = tokio::spawn(async move { releasing.release(kitchen).await });
        tokio::task::yield_now().await;
        let hold = tokio::spawn(async move { holding.hold().await });
        tokio::task::yield_now().await;
        assert!(!hold.is_finished(), "the hold waits for the release");
        _ = gate.send(());
        assert_eq!(release.await?, Ok(()));
        let _hold = hold.await?;
        assert_eq!(desk.release(kitchen).await, Err(Refusal::Busy));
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
        let store: Arc<FakeRowStore<Vec<Mute>>> = Arc::default();
        store.value.lock().expect("no test panics").push(mute);
        let (home, cache, _desk) = on_store(&store, StateCache::default(), 3600).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(home.calls(), []);
        cache.send_replace(StateCache::load(fakes::house()));
        fakes::switch_kitchen(&cache, "on", 1);
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(home.calls(), [kitchen_off()]);
        Ok(())
    }

    /// The model satellites, their satellites and their mute switches.
    const SATELLITES: [(&str, &str, &str); 2] = [
        (
            "s1",
            "assist_satellite.carson_kitchen",
            "switch.carson_kitchen_mute_microphones",
        ),
        (
            "s2",
            "assist_satellite.carson_office",
            "switch.carson_office_mute_microphones",
        ),
    ];

    /// The virtual time of one model tick.
    const TICK: i64 = 60;

    /// The model state of `mute.qnt` that the conformance test compares.
    #[derive(Debug, Deserialize, PartialEq)]
    struct MuteModel {
        /// True for each model satellite whose switch is `on`.
        on: BTreeMap<String, bool>,
        /// The end tick of the timed mute of each model satellite.
        #[serde(deserialize_with = "live_ends")]
        mute: BTreeMap<String, i64>,
    }

    /// A timed mute of the model.
    #[derive(Deserialize)]
    struct ModelMute {
        /// False for no mute.
        live: bool,
        /// The end tick.
        end: i64,
    }

    /// The end tick of each live mute of the model.
    fn live_ends<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<String, i64>, D::Error> {
        let mutes: BTreeMap<String, ModelMute> = BTreeMap::deserialize(deserializer)?;
        let live = mutes.into_iter().filter(|(_, mute)| mute.live);
        Ok(live
            .map(|(satellite, mute)| (satellite, mute.end))
            .collect())
    }

    impl ModelState<MuteDriver> for MuteModel {
        /// The switches of the hot cache and the timed mutes of the desk.
        fn from_driver(driver: &MuteDriver) -> anyhow::Result<Self> {
            let mutes = driver.desk.mutes.try_lock()?;
            let (mut on, mut ends) = (BTreeMap::new(), BTreeMap::new());
            for (model, satellite, switch) in SATELLITES {
                on.insert(model.to_owned(), driver.is_on(switch));
                let end = mutes.get(satellite).map(|mute| mute.end.as_second() / TICK);
                ends.extend(end.map(|end| (model.to_owned(), end)));
            }
            Ok(Self { on, mute: ends })
        }
    }

    /// A paused runtime. Its drop ends the tasks of its desk.
    fn paused() -> Runtime {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_time().start_paused(true).build();
        runtime.expect("the runtime builds")
    }

    /// A desk in `runtime` on `home`, `clock`, `cache` and `store`.
    fn open(
        runtime: &Runtime,
        home: &Arc<FakeHome>,
        clock: &Arc<SetClock>,
        cache: &watch::Sender<StateCache>,
        store: &Arc<FakeRowStore<Vec<Mute>>>,
    ) -> Arc<MuteDesk> {
        let (home, clock, store) = (Arc::clone(home), Arc::clone(clock), Arc::clone(store));
        runtime.block_on(MuteDesk::new(home, clock, cache.subscribe(), store))
    }

    /// Replays `mute.qnt` against `MuteDesk`, as the conversation use case, as HA and as training.
    struct MuteDriver {
        /// The paused runtime of the desk. A restart replaces it.
        runtime: Runtime,
        /// The house, which records the calls and holds each mute call.
        home: Arc<FakeHome>,
        /// The time of the model tick.
        clock: Arc<SetClock>,
        /// The hot cache.
        cache: watch::Sender<StateCache>,
        /// The store of the timed mutes.
        store: Arc<FakeRowStore<Vec<Mute>>>,
        /// The desk.
        desk: Arc<MuteDesk>,
        /// The pools of the replies.
        pools: Pools,
        /// The gate of the held mute call of each model satellite.
        gates: BTreeMap<String, oneshot::Sender<()>>,
        /// The hold of the training run.
        hold: Option<Hold>,
        /// The switches that the training run turned `on`.
        trained: Vec<&'static str>,
        /// The model tick.
        now: i64,
        /// The `last_updated` second of the last switch change.
        stamp: i64,
        /// The number of calls that HA applied.
        seen: usize,
    }

    impl MuteDriver {
        /// A driver with both switches `off`, no calls and no mutes.
        fn new() -> Self {
            let catalog = crate::load_catalog(Path::new("intents.toml")).expect("a catalog");
            let pools = crate::load_pools(Path::new("responses.toml"), &catalog).expect("pools");
            let (runtime, home) = (paused(), Arc::new(FakeHome::default()));
            let clock = Arc::new(SetClock(Mutex::new(Timestamp::UNIX_EPOCH)));
            let (cache, _) = watch::channel(StateCache::load(fakes::house()));
            let store = Arc::new(FakeRowStore::default());
            let desk = open(&runtime, &home, &clock, &cache, &store);
            let mut driver = Self {
                runtime,
                home,
                clock,
                cache,
                store,
                desk,
                pools,
                gates: BTreeMap::new(),
                hold: None,
                trained: Vec::new(),
                now: 0,
                stamp: 0,
                seen: 0,
            };
            for (_, _, switch) in SATELLITES {
                driver.change(switch, "off");
            }
            driver
        }

        /// True when the hot cache shows `switch` `on`.
        fn is_on(&self, switch: &str) -> bool {
            self.cache.borrow().states[switch].state == "on"
        }

        /// Gives `switch` the state `state` with a new `last_updated` in the hot cache.
        fn change(&mut self, switch: &str, state: &str) {
            self.stamp += 1;
            let updated = Timestamp::from_second(self.stamp).expect("a time");
            self.cache.send_modify(|cache| {
                let mut changed = State::clone(&cache.states[switch]);
                (changed.state, changed.last_updated) = (state.to_owned(), updated);
                cache.states.insert(Arc::from(switch), Arc::new(changed));
            });
        }

        /// Runs the desk until each task waits, as HA turns `off` the switch of each
        /// `switch.turn_off` call.
        fn settle(&mut self) {
            loop {
                let wait = async { tokio::time::sleep(Duration::from_millis(1)).await };
                self.runtime.block_on(wait);
                let calls = self.home.calls();
                let offs = calls[self.seen..]
                    .iter()
                    .filter(|call| call.service == "turn_off");
                let switches: Vec<String> = offs.flat_map(|call| call.target.clone()).collect();
                self.seen = calls.len();
                if switches.is_empty() {
                    return;
                }
                for switch in switches {
                    if self.is_on(&switch) {
                        self.change(&switch, "off");
                    }
                }
            }
        }

        /// A mute request on the model satellite `model`, for `LENGTH` when `timed`. `FakeHome`
        /// holds its call.
        fn voice_mute(&mut self, model: &str, timed: bool) -> anyhow::Result<()> {
            let (_, satellite, _) = names(model);
            let request = MuteRequest {
                intent: "mute".to_owned(),
                duration: timed.then(|| "two minutes".to_owned()),
                transcript: String::new(),
            };
            let rng = Mutex::new(StdRng::seed_from_u64(1));
            let decided = self
                .desk
                .decide(&request, Some(satellite), &self.pools, &rng);
            let (
                Decision::Reply {
                    call: Some(call), ..
                },
                Some(mute),
            ) = decided
            else {
                anyhow::bail!("the mute of {model} made no call");
            };
            self.gates.insert(model.to_owned(), self.home.delay());
            let home = Arc::clone(&self.home);
            self.runtime
                .spawn(mute.made(async move { home.call(call).await.map(drop) }));
            self.settle();
            Ok(())
        }

        /// The held mute call of the model satellite `model` succeeds, and the switch is `on`.
        fn call_done(&mut self, model: &str) -> anyhow::Result<()> {
            let (_, _, switch) = names(model);
            if !self.is_on(switch) {
                self.change(switch, "on");
            }
            let gate = self.gates.remove(model).context("no held call")?;
            gate.send(())
                .map_err(|()| anyhow::anyhow!("the call of {model} ended"))?;
            self.settle();
            Ok(())
        }

        /// The held mute call of the model satellite `model` fails.
        fn call_failed(&mut self, model: &str) {
            self.gates.remove(model);
            self.settle();
        }

        /// A person flips the switch of the model satellite `model`.
        fn press(&mut self, model: &str) {
            let (_, _, switch) = names(model);
            let state = if self.is_on(switch) { "off" } else { "on" };
            self.change(switch, state);
            self.settle();
        }

        /// One tick of virtual time passes.
        fn tick(&mut self) {
            self.now += 1;
            *self.clock.0.lock().expect("no test panics") =
                Timestamp::from_second(self.now * TICK).expect("a time");
            let tick = Duration::from_secs(TICK.unsigned_abs());
            self.runtime
                .block_on(async { tokio::time::sleep(tick).await });
            self.settle();
        }

        /// A training run holds the desk and turns `on` each switch that is `off`.
        fn train_start(&mut self) {
            self.hold = Some(self.runtime.block_on(self.desk.hold()));
            for (_, _, switch) in SATELLITES {
                if !self.is_on(switch) {
                    self.change(switch, "on");
                    self.trained.push(switch);
                }
            }
            self.settle();
        }

        /// The training run turns `off` each switch that it turned `on`, then drops its hold.
        fn train_end(&mut self) {
            for switch in mem::take(&mut self.trained) {
                if self.is_on(switch) {
                    self.change(switch, "off");
                }
            }
            self.hold = None;
            self.settle();
        }

        /// A new desk on the same store. The held calls and the tasks of the old desk end.
        fn restart(&mut self) {
            self.runtime = paused();
            self.gates.clear();
            let (home, clock, cache) = (&self.home, &self.clock, &self.cache);
            self.desk = open(&self.runtime, home, clock, cache, &self.store);
            self.settle();
        }
    }

    /// The model name, the satellite and the mute switch of the model satellite `model`.
    fn names(model: &str) -> (&'static str, &'static str, &'static str) {
        let found = SATELLITES.into_iter().find(|names| names.0 == model);
        found.expect("a model satellite")
    }

    impl Driver for MuteDriver {
        type State = MuteModel;

        fn step(&mut self, step: &Step) -> anyhow::Result<()> {
            switch!(step {
                init => *self = Self::new(),
                voiceMute(s: String, timed: bool) => self.voice_mute(&s, timed)?,
                callDone(s: String) => self.call_done(&s)?,
                callFailed(s: String) => self.call_failed(&s),
                press(s: String) => self.press(&s),
                tick => self.tick(),
                trainStart => self.train_start(),
                trainEnd => self.train_end(),
                restart => self.restart(),
            })
        }
    }

    /// AC-20.10-1. `quint_run` replays 100 traces by default.
    #[quint_run(spec = "quint/mute.qnt", max_steps = 30, seed = "1")]
    fn ac_20_10_1_conformance() -> impl Driver {
        MuteDriver::new()
    }
}
