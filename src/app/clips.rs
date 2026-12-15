//! The clip use case: the clip sessions of the wake word on the satellites.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use jiff::Timestamp;
use tokio::sync::Mutex;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use crate::domain::dialog;
use crate::domain::speaker;
use crate::domain::speech::Utterance;
use crate::domain::state::EntityId;
use crate::domain::state_cache::StateCache;
use crate::ports::Clip;
use crate::ports::ClipSession;
use crate::ports::ClipStore;
use crate::ports::Clips;
use crate::ports::Clock;
use crate::ports::Refusal;
use crate::ports::Satellite;

/// One ask of the wake word in a clip session.
#[derive(Clone, Debug, PartialEq)]
pub struct Prompt {
    /// The satellite entity.
    pub satellite: String,
    /// The number of the session.
    pub number: u64,
    /// The turn of the session.
    pub turn: u64,
}

/// What an answer in a live clip session did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipAnswer {
    /// The session asks for the next clip.
    Next,
    /// A cancel phrase ended the session.
    Cancelled,
}

/// The clip session of one satellite.
struct Session {
    /// The `person` entity of the speaker.
    person: EntityId,
    /// The number of the session.
    number: u64,
    /// The number of answers so far.
    turn: u64,
    /// The number of stored clips.
    clips: u64,
    /// The end time of the last ask, or `None` while the ask waits or runs.
    waiting: Option<Timestamp>,
}

/// Keeps the clip sessions of the satellites and stores each answer as a clip.
pub struct ClipDesk {
    /// The store of the clips.
    store: Arc<dyn ClipStore>,
    /// The time of an event.
    clock: Arc<dyn Clock>,
    /// The hot cache, which has the satellites and the people.
    cache: watch::Receiver<StateCache>,
    /// The time after the end of an ask that ends its session: `dialog.timeout_s`.
    timeout_s: u64,
    /// The cancel phrases: `dialog.cancel`.
    cancel: Vec<String>,
    /// The prompts to ask.
    prompts: UnboundedSender<Prompt>,
    /// The number of the next session.
    next: AtomicU64,
    /// The sessions by satellite.
    sessions: Mutex<BTreeMap<String, Session>>,
}

impl ClipDesk {
    /// A desk with no sessions on `store` and `clock`, with the dialog timeout `timeout_s`, the
    /// cancel phrases `cancel`, the sender of `prompts` and the hot cache `cache`.
    #[must_use]
    pub fn new(
        store: Arc<dyn ClipStore>,
        clock: Arc<dyn Clock>,
        cache: watch::Receiver<StateCache>,
        timeout_s: u64,
        cancel: Vec<String>,
        prompts: UnboundedSender<Prompt>,
    ) -> Self {
        Self {
            store,
            clock,
            cache,
            timeout_s,
            cancel,
            prompts,
            next: AtomicU64::new(0),
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    /// Starts a session of `satellite` and `person` in place of an earlier session of the
    /// satellite, and sends its prompt.
    ///
    /// # Errors
    ///
    /// `Invalid` when the hot cache has no such satellite or person. No session starts.
    pub async fn start(&self, satellite: &str, person: EntityId) -> Result<(), Refusal> {
        self.check(satellite, &person)?;
        let mut sessions = self.sessions.lock().await;
        let number = self.next.fetch_add(1, Ordering::SeqCst);
        let session = Session {
            person,
            number,
            turn: 0,
            clips: 0,
            waiting: None,
        };
        sessions.insert(satellite.to_owned(), session);
        self.ask(satellite, number, 0);
        Ok(())
    }

    /// Refuses a satellite or a person that the hot cache does not have, and names the value.
    fn check(&self, satellite: &str, person: &EntityId) -> Result<(), Refusal> {
        let cache = self.cache.borrow();
        let mut satellites = satellites(&cache).into_iter();
        let mut people = speaker::people(&cache).into_iter();
        if !satellites.any(|known| known.satellite.0 == satellite) {
            return Err(Refusal::Invalid(format!("{satellite} is not a satellite")));
        }
        if !people.any(|known| known.entity == *person) {
            return Err(Refusal::Invalid(format!("{} is not a person", person.0)));
        }
        Ok(())
    }

    /// The satellites of the hot cache and the live sessions. A session that is not live leaves.
    pub async fn view(&self) -> Clips {
        let mut sessions = self.sessions.lock().await;
        sessions.retain(|_, session| self.live(session, self.clock.now()));
        let live = sessions.iter().map(|(satellite, session)| ClipSession {
            satellite: EntityId(satellite.clone()),
            person: session.person.clone(),
            clips: session.clips,
        });
        Clips {
            satellites: satellites(&self.cache.borrow()),
            sessions: live.collect(),
        }
    }

    /// True when the session of the satellite of `prompt` has its number and turn, and waits for
    /// no answer.
    pub async fn current(&self, prompt: &Prompt) -> bool {
        asking(&mut *self.sessions.lock().await, prompt).is_some()
    }

    /// Applies the `result` of the ask of `prompt` while `prompt` is current: a success starts the
    /// wait for the answer, and an error ends the session.
    pub async fn asked(&self, prompt: &Prompt, result: anyhow::Result<()>) {
        let mut sessions = self.sessions.lock().await;
        let Some(session) = asking(&mut sessions, prompt) else {
            return;
        };
        match result {
            Ok(()) => session.waiting = Some(self.clock.now()),
            Err(error) => {
                sessions.remove(&prompt.satellite);
                tracing::warn!("the clip prompt on {} failed: {error:#}", prompt.satellite);
            }
        }
    }

    /// Applies the answer `text` with its `utterance` to the live session of `satellite`, or gives
    /// `None` without one. A cancel phrase ends the session. Else the desk stores the audio as a
    /// clip and asks again.
    pub async fn answer(
        &self,
        satellite: &str,
        text: &str,
        utterance: Option<Utterance>,
    ) -> Option<ClipAnswer> {
        let mut sessions = self.sessions.lock().await;
        let now = self.clock.now();
        let session = sessions.get_mut(satellite)?;
        if !self.live(session, now) {
            sessions.remove(satellite);
            return None;
        }
        if dialog::is_cancel(text, &self.cancel) {
            sessions.remove(satellite);
            return Some(ClipAnswer::Cancelled);
        }
        let clip = Clip {
            time: now,
            satellite: EntityId(satellite.to_owned()),
            person: session.person.clone(),
            transcript: text.to_owned(),
        };
        self.keep(session, clip, utterance).await;
        session.turn += 1;
        session.waiting = None;
        self.ask(satellite, session.number, session.turn);
        Some(ClipAnswer::Next)
    }

    /// Ends the session of `satellite`.
    pub async fn stop(&self, satellite: &str) {
        self.sessions.lock().await.remove(satellite);
    }

    /// True when `session` waits for its ask, or its ask ended `timeout_s` or less before `now`.
    fn live(&self, session: &Session, now: Timestamp) -> bool {
        let timeout = i128::from(self.timeout_s) * 1_000_000_000;
        session
            .waiting
            .is_none_or(|ended| now.as_nanosecond() - ended.as_nanosecond() <= timeout)
    }

    /// Stores `clip` with the audio of `utterance` and counts it in `session`. Logs a failed store
    /// and an answer without an utterance.
    async fn keep(&self, session: &mut Session, clip: Clip, utterance: Option<Utterance>) {
        let Some(utterance) = utterance else {
            tracing::info!("the clip answer on {} has no audio", clip.satellite.0);
            return;
        };
        match self.store.add(clip, utterance.audio).await {
            Ok(()) => session.clips += 1,
            Err(error) => tracing::warn!("the clip did not store: {error:#}"),
        }
    }

    /// Sends the prompt of the turn `turn` of the session `number` of `satellite`.
    fn ask(&self, satellite: &str, number: u64, turn: u64) {
        let prompt = Prompt {
            satellite: satellite.to_owned(),
            number,
            turn,
        };
        let _ = self.prompts.send(prompt);
    }
}

/// Each `assist_satellite` entity of `cache` with its name, in entity ID order.
fn satellites(cache: &StateCache) -> Vec<Satellite> {
    let entities = cache.entities.iter();
    let entities =
        entities.filter(|entity| StateCache::in_domain(&entity.entity_id.0, "assist_satellite"));
    let mut satellites: Vec<Satellite> = entities
        .map(|entity| Satellite {
            satellite: entity.entity_id.clone(),
            name: entity.name.clone(),
        })
        .collect();
    satellites.sort_by(|first, second| first.satellite.0.cmp(&second.satellite.0));
    satellites
}

/// The session in `sessions` of the satellite of `prompt` while the ask of `prompt` waits or runs.
fn asking<'sessions>(
    sessions: &'sessions mut BTreeMap<String, Session>,
    prompt: &Prompt,
) -> Option<&'sessions mut Session> {
    let session = sessions.get_mut(&prompt.satellite)?;
    let current = (session.number, session.turn) == (prompt.number, prompt.turn);
    (current && session.waiting.is_none()).then_some(session)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::domain::speech::Audio;
    use crate::testing::fakes;
    use crate::testing::fakes::FakeClipStore;
    use crate::testing::fakes::SetClock;

    /// The Kitchen satellite.
    const KITCHEN: &str = "assist_satellite.carson_kitchen";

    /// The parts of a test.
    type Rig = (
        Arc<FakeClipStore>,
        Arc<SetClock>,
        ClipDesk,
        UnboundedReceiver<Prompt>,
    );

    /// A new store, a clock at 12:00:00, a desk on both with a timeout of 15 s and the cancel
    /// phrase "stop", and the receiver of its prompts.
    fn rig() -> Rig {
        let store = Arc::new(FakeClipStore::default());
        let clock = Arc::new(SetClock(StdMutex::new(at(0))));
        let (sender, prompts) = tokio::sync::mpsc::unbounded_channel();
        let cancel = vec!["stop".to_owned()];
        let cache = watch::channel(fakes::house_with_sam()).1;
        let desk = ClipDesk::new(store.clone(), clock.clone(), cache, 15, cancel, sender);
        (store, clock, desk, prompts)
    }

    /// The time `second` seconds after 12:00:00.
    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(43_200 + second).expect("a time")
    }

    /// Sets `clock` to `second` seconds after 12:00:00.
    fn set(clock: &SetClock, second: i64) {
        *clock.0.lock().expect("no test panics with the lock") = at(second);
    }

    /// The clips of `store` with their samples.
    fn clips(store: &FakeClipStore) -> Vec<(Clip, Vec<i16>)> {
        let clips = store.clips.lock().expect("a lock");
        let pairs = clips
            .iter()
            .map(|(clip, audio)| (clip.clone(), audio.samples.clone()));
        pairs.collect()
    }

    /// The answer `text` with three samples on `satellite`.
    async fn say(desk: &ClipDesk, satellite: &str, text: &str) -> Option<ClipAnswer> {
        let audio = Audio {
            samples: vec![3, -2, 1],
            rate: 16_000,
        };
        let utterance = Utterance {
            text: text.to_owned(),
            audio,
            time: at(0),
            voice_end: None,
        };
        desk.answer(satellite, text, Some(utterance)).await
    }

    /// The person `person.sam`.
    fn sam() -> EntityId {
        EntityId("person.sam".to_owned())
    }

    /// AC-23.1b-1.
    #[tokio::test]
    async fn ac_23_1b_1_an_answer_is_a_clip_and_asks_again() -> anyhow::Result<()> {
        let (store, _clock, desk, mut prompts) = rig();
        desk.start(KITCHEN, sam()).await.expect("a session");
        let first = prompts.try_recv()?;
        assert_eq!(first.satellite, KITCHEN);
        assert_eq!(say(&desk, KITCHEN, "Carson").await, Some(ClipAnswer::Next));
        let clip = Clip {
            time: at(0),
            satellite: EntityId(KITCHEN.to_owned()),
            person: sam(),
            transcript: "Carson".to_owned(),
        };
        assert_eq!(clips(&store), [(clip, vec![3, -2, 1])]);
        assert_eq!(prompts.try_recv()?, Prompt { turn: 1, ..first });
        Ok(())
    }

    /// AC-23.1b-2.
    #[tokio::test]
    async fn ac_23_1b_2_an_answer_after_the_timeout_is_no_clip() -> anyhow::Result<()> {
        let (store, clock, desk, mut prompts) = rig();
        let office = "assist_satellite.carson_office";
        for satellite in [KITCHEN, office] {
            desk.start(satellite, sam()).await.expect("a session");
            desk.asked(&prompts.try_recv()?, Ok(())).await;
        }
        set(&clock, 15);
        assert_eq!(say(&desk, KITCHEN, "Carson").await, Some(ClipAnswer::Next));
        set(&clock, 16);
        assert_eq!(say(&desk, office, "Carson").await, None);
        assert_eq!(say(&desk, office, "Carson").await, None);
        set(&clock, 86_400);
        assert_eq!(say(&desk, KITCHEN, "Carson").await, Some(ClipAnswer::Next));
        assert_eq!(clips(&store).len(), 2, "both Kitchen answers are clips");
        Ok(())
    }

    /// AC-23.1b-3.
    #[tokio::test]
    async fn ac_23_1b_3_a_cancel_phrase_ends_the_session() -> anyhow::Result<()> {
        let (store, _clock, desk, mut prompts) = rig();
        desk.start(KITCHEN, sam()).await.expect("a session");
        prompts.try_recv()?;
        let stop = say(&desk, KITCHEN, "stop").await;
        assert_eq!(stop, Some(ClipAnswer::Cancelled));
        assert_eq!(clips(&store), []);
        assert!(prompts.try_recv().is_err(), "a cancel sends no prompt");
        assert_eq!(say(&desk, KITCHEN, "Carson").await, None);
        Ok(())
    }

    /// AC-23.1b-4.
    #[tokio::test]
    async fn ac_23_1b_4_stop_and_a_failed_ask_end_the_session() -> anyhow::Result<()> {
        let (_store, _clock, desk, mut prompts) = rig();
        desk.start(KITCHEN, sam()).await.expect("a session");
        desk.stop(KITCHEN).await;
        assert_eq!(say(&desk, KITCHEN, "Carson").await, None);
        desk.start(KITCHEN, sam()).await.expect("a session");
        prompts.try_recv()?;
        let failed = Err(anyhow::anyhow!("no satellite"));
        desk.asked(&prompts.try_recv()?, failed).await;
        assert_eq!(say(&desk, KITCHEN, "Carson").await, None);
        let office = "assist_satellite.carson_office";
        assert_eq!(say(&desk, office, "Carson").await, None);
        Ok(())
    }

    /// AC-23.1b-5.
    #[tokio::test]
    async fn ac_23_1b_5_an_old_prompt_is_not_current() -> anyhow::Result<()> {
        let (_store, clock, desk, mut prompts) = rig();
        desk.start(KITCHEN, sam()).await.expect("a session");
        desk.start(KITCHEN, sam()).await.expect("a session");
        let (old, new) = (prompts.try_recv()?, prompts.try_recv()?);
        assert!(!desk.current(&old).await, "the first prompt is not current");
        desk.asked(&old, Ok(())).await;
        set(&clock, 86_400);
        assert_eq!(say(&desk, KITCHEN, "Carson").await, Some(ClipAnswer::Next));
        assert!(!desk.current(&new).await, "the answer ends its turn");
        assert!(desk.current(&prompts.try_recv()?).await, "a new turn");
        Ok(())
    }

    /// AC-23.1b-6.
    #[tokio::test]
    async fn ac_23_1b_6_an_answer_without_a_clip_asks_again() -> anyhow::Result<()> {
        let (store, _clock, desk, mut prompts) = rig();
        desk.start(KITCHEN, sam()).await.expect("a session");
        say(&desk, KITCHEN, "Carson").await;
        assert_eq!(
            desk.answer(KITCHEN, "Carson", None).await,
            Some(ClipAnswer::Next)
        );
        store.fail.store(true, Ordering::SeqCst);
        assert_eq!(say(&desk, KITCHEN, "Carson").await, Some(ClipAnswer::Next));
        assert_eq!(desk.sessions.lock().await[KITCHEN].clips, 1);
        let turns: Vec<u64> = (0..4)
            .map(|_| prompts.try_recv().map(|prompt| prompt.turn))
            .collect::<Result<_, _>>()?;
        assert_eq!(turns, [0, 1, 2, 3]);
        Ok(())
    }
}
