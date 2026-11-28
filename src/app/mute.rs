//! The mute use case: the mute requests of the satellites.

use std::sync::Mutex;

use rand::rngs::StdRng;
use tokio::sync::watch;

use crate::domain::decide::Decision;
use crate::domain::mute;
use crate::domain::mute::MuteRequest;
use crate::domain::responses::Pools;
use crate::domain::state_cache::StateCache;

/// Decides the mute requests with the hot cache.
pub struct MuteDesk {
    /// The hot cache, which has the mute switches.
    cache: watch::Receiver<StateCache>,
}

impl MuteDesk {
    /// A desk on the hot cache `cache`.
    #[must_use]
    pub fn new(cache: watch::Receiver<StateCache>) -> Self {
        Self { cache }
    }

    /// The reply to `request` from `satellite` with `pools` and `rng`: the `switch.turn_on` call
    /// on the mute switch of the satellite in the current hot cache, else a `failure` reply.
    ///
    /// # Panics
    ///
    /// A holder of the lock of `rng` panicked.
    #[must_use]
    pub fn decide(
        &self,
        request: &MuteRequest,
        satellite: Option<&str>,
        pools: &Pools,
        rng: &Mutex<StdRng>,
    ) -> Decision {
        let plan = mute::plan(request, &self.cache.borrow(), satellite);
        let rng = &mut rng.lock().expect("no lock holder panics");
        mute::answer(&plan, request, pools, rng)
    }
}
