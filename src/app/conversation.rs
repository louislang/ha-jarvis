//! The `handle` use case, dispatch of decisions, the announce queues, the pools task and the log
//! writer task.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::mem;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use arc_swap::ArcSwap;
use futures::FutureExt;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use jiff::Timestamp;
use rand::rngs::StdRng;
use serde_json::Map;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::task::JoinSet;

use crate::CurrentClassifier;
use crate::DialogConfig;
use crate::RunClassifier;
use crate::SpeakerConfig;
use crate::app::background::Answers;
use crate::app::background::Backfill;
use crate::app::background::Habits;
use crate::app::clips::ClipAnswer;
use crate::app::clips::ClipDesk;
use crate::app::clips::Prompt;
use crate::app::mute::MuteCall;
use crate::app::mute::MuteDesk;
use crate::app::plugins::Plugins;
use crate::app::speech::Committed;
use crate::app::speech::Utterances;
use crate::app::timers::Guard as TimerGuard;
use crate::app::timers::RING_INTERVAL;
use crate::app::timers::RINGS;
use crate::app::timers::Ring;
use crate::app::timers::TimerDesk;
use crate::app::training::Trigger;
use crate::domain::catalog::Catalog;
use crate::domain::catalog::Intent;
use crate::domain::catalog::Kind;
use crate::domain::decide;
use crate::domain::decide::AskCall;
use crate::domain::decide::Chosen;
use crate::domain::decide::Decision;
use crate::domain::decide::Job;
use crate::domain::decide::MediaItem;
use crate::domain::decide::PluginCall;
use crate::domain::decide::Question;
use crate::domain::decide::Request;
use crate::domain::decide::SearchResults;
use crate::domain::dialog;
use crate::domain::dialog::Dialog;
use crate::domain::dialog::Dialogs;
use crate::domain::dialog::Key;
use crate::domain::dialog::Pending;
use crate::domain::feedback::Action;
use crate::domain::feedback::Interaction;
use crate::domain::feedback::Route;
use crate::domain::feedback::Spoken;
use crate::domain::feedback::Tagged;
use crate::domain::intent;
use crate::domain::model::Prediction;
use crate::domain::model::Slot;
use crate::domain::mute::MuteRequest;
use crate::domain::responses;
use crate::domain::responses::Pools;
use crate::domain::responses::Response;
use crate::domain::select;
use crate::domain::speaker;
use crate::domain::speaker::PersonTrackers;
use crate::domain::speaker::Satellite;
use crate::domain::speaker::Signals;
use crate::domain::speaker::Speaker;
use crate::domain::speech::Audio;
use crate::domain::state::AreaId;
use crate::domain::state::EntityId;
use crate::domain::state::HomeConfig;
use crate::domain::state::ServiceCall;
use crate::domain::state_cache::StateCache;
use crate::domain::timers;
use crate::domain::timers::Mirror;
use crate::domain::timers::MirrorChange;
use crate::domain::timers::Timer;
use crate::domain::timers::TimerInput;
use crate::domain::training;
use crate::ports::Clock;
use crate::ports::Context;
use crate::ports::Handled;
use crate::ports::Home;
use crate::ports::InteractionLog;
use crate::ports::MediaLibrary;
use crate::ports::Reasoner;
use crate::ports::Step;
use crate::ports::Store;
use crate::ports::Title;
use crate::ports::Tool;
use crate::ports::VoiceProfiles;
use crate::ports::Work;

/// The wait from a Plezy play to the Select that accepts the "Open in Plezy" popup of tvOS. In
/// the live test, Select pressed Open 2 s to 3 s after the play.
const PLEZY_WAIT: Duration = Duration::from_secs(3);

/// The time after the last speech on a satellite during which Jarvis still does something there.
/// A reply plays after `handle` returns, so the time also covers a reply of a few seconds.
const SPOKE_WITHIN: Duration = Duration::from_secs(10);

/// The name of the System Two tool that plays a Plex title on the TV.
const PLAY_TOOL: &str = "play_on_tv";

/// The System Two tool that plays a movie or a show of the media library on the TV.
#[must_use]
pub fn play_tool() -> Tool {
    let description = "Plays a movie or a show of the Plex library on the TV. A show plays its \
                       next episode to watch.";
    Tool {
        name: PLAY_TOOL.to_owned(),
        description: description.to_owned(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": { "title": { "type": "string" } },
            "required": ["title"],
            "additionalProperties": false,
        }),
    }
}

/// One change to the pools, applied by the pools task.
pub type Change = Box<dyn FnOnce(Pools) -> Pools + Send>;

/// System Two, the time of its questions and the longest wait for each step of an answer.
#[derive(Clone)]
pub struct SystemTwo {
    /// The remote model.
    pub reasoner: Arc<dyn Reasoner>,
    /// The plugins that the remote model can call.
    pub plugins: Arc<Plugins>,
    /// The current time.
    pub clock: Arc<dyn Clock>,
    /// The longest wait for each step of an answer.
    pub timeout: Duration,
    /// The domains of the services and the targets that a call can have.
    pub allowed_domains: Vec<String>,
    /// The services that a call runs with `return_response`.
    pub read_services: Vec<String>,
    /// The services that a prefetch can call.
    pub prefetch_services: Vec<String>,
    /// The prefetched answers and the areas of the requests of the prefetch intents.
    pub answers: Arc<Answers>,
}

/// One `Home::assist` call of the mirror task.
#[derive(Clone)]
struct MirrorCall {
    /// The satellite of the mirror.
    satellite: String,
    /// The helper of the mirror.
    helper: String,
    /// The text of the call.
    text: String,
    /// What the call is.
    kind: CallKind,
}

/// What a mirror call is.
#[derive(Clone, Copy, PartialEq)]
enum CallKind {
    /// The cancel of the mirror at the end of its helper.
    End,
    /// The cancel of a mirror of an earlier run before a start.
    Replace,
    /// Another call.
    Other,
}

/// `queue` with the calls of the texts of `mirror` at `now`. A `Cancel` first removes each queued
/// call of its helper and satellite, and then goes ahead of each queued call that is not a
/// `Cancel`. The calls of another command go at the end.
fn queued(queue: &mut VecDeque<MirrorCall>, mirror: &Mirror, now: Timestamp) {
    let mut kind = match mirror.change {
        MirrorChange::Start(_) => CallKind::Replace,
        MirrorChange::Pause => CallKind::Other,
        MirrorChange::Cancel => CallKind::End,
    };
    let mut at = queue.len();
    if kind == CallKind::End {
        queue.retain(|call| call.helper != mirror.helper || call.satellite != mirror.satellite);
        at = queue
            .iter()
            .take_while(|call| call.kind == CallKind::End)
            .count();
    }
    let texts = timers::mirror_texts(&mirror.change, &mirror.helper, now);
    for text in texts {
        let (satellite, helper) = (mirror.satellite.clone(), mirror.helper.clone());
        let call = MirrorCall {
            satellite,
            helper,
            text,
            kind,
        };
        queue.insert(at, call);
        (at, kind) = (at + 1, CallKind::Other);
    }
}

/// The parts of the log of the requests, and the training trigger, which trains on its marks.
#[derive(Clone)]
pub struct Recorder {
    /// The committed utterances, which give the audio of a voice request.
    pub utterances: Arc<Utterances>,
    /// The sender to the log writer task.
    pub writer: UnboundedSender<Write>,
    /// The largest stored interaction ID at the start, or `None` without interactions.
    pub last_id: Option<u64>,
    /// The training trigger of a `train` request.
    pub trigger: Arc<Trigger>,
    /// The speaker identification of voice requests.
    pub speakers: Arc<Speakers>,
}

/// The voice profiles, the `[speaker]` settings and the overrides of speaker identification.
pub struct Speakers {
    /// The voice profiles of the people.
    pub voices: Arc<dyn VoiceProfiles>,
    /// The `[speaker]` section.
    pub config: SpeakerConfig,
    /// The `[[people]]` entries.
    pub people: Vec<PersonTrackers>,
    /// The `[[satellites]]` entries.
    pub satellites: Vec<Satellite>,
    /// The `[address]` table: the form of address of each person entity.
    pub addresses: BTreeMap<String, String>,
}

/// One message to the log writer task.
pub enum Write {
    /// Stores the interaction with its audio.
    Append(Box<Interaction>, Option<Audio>),
    /// Applies the change to the interaction with the ID.
    Update(u64, crate::ports::Change),
}

/// Starts the log writer task, which runs each message of its sender on `log` in order and logs a
/// failed write. Gives the sender and the task, which ends after the last message when every
/// sender drops.
#[must_use]
pub fn start_writer(log: Arc<dyn InteractionLog>) -> (UnboundedSender<Write>, JoinHandle<()>) {
    let (writer, mut messages) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        while let Some(write) = messages.recv().await {
            let written = match write {
                Write::Append(interaction, audio) => log.append(*interaction, audio).await,
                Write::Update(id, change) => log.update(id, change).await,
            };
            if let Err(error) = written {
                tracing::warn!("the log write failed: {error:#}");
            }
        }
    });
    (writer, task)
}

/// The guard of the call of a decision.
enum Guard {
    /// The guard of a timer call.
    Timer(TimerGuard),
    /// The `switch.turn_on` call of a mute.
    Mute(MuteCall),
}

impl Guard {
    /// The result of `call`, which makes the call of the decision, through the guard.
    async fn made(self, call: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
        match self {
            Self::Timer(guard) => guard.made(call).await,
            Self::Mute(mute) => mute.made(call).await,
        }
    }
}

/// The desks that decide the timer and the mute requests, and the clip sessions.
pub struct Desks {
    /// The timer table, which decides the timer requests.
    pub timers: Arc<TimerDesk>,
    /// The mute desk, which decides the mute requests.
    pub mutes: Arc<MuteDesk>,
    /// The clip desk, which keeps the answers of the clip sessions.
    pub clips: Arc<ClipDesk>,
}

/// Decides requests with System One and dispatches the decisions to the home, System Two, the
/// announce queues and the pools task.
#[derive(Clone)]
pub struct Conversation {
    /// The current pools.
    pools: Arc<ArcSwap<Pools>>,
    /// The use records and the backfills of the pools.
    backfill: Arc<Backfill>,
    /// The announce queues, their house and the hot cache.
    queues: Arc<Queues>,
    /// The random source of the response selection.
    rng: Arc<Mutex<StdRng>>,
    /// The System One model.
    classifier: Arc<CurrentClassifier>,
    /// The catalog of `intents.toml` and the active learned intents.
    catalog: Arc<ArcSwap<Catalog>>,
    /// The least top probability that System One acts on.
    threshold: f32,
    /// System Two.
    two: SystemTwo,
    /// The request habit model, in which each new spoken request counts.
    habits: Arc<Habits>,
    /// The log of the requests.
    recorder: Recorder,
    /// The ID of the next interaction.
    next_id: Arc<AtomicU64>,
    /// The movie and show titles of the media library, empty until the first refresh.
    titles: Arc<ArcSwap<Vec<Title>>>,
    /// The media library of the episode lookups, unset without the Plex plugin.
    library: Arc<OnceLock<Arc<dyn MediaLibrary>>>,
    /// The timer table, which decides the timer requests.
    timers: Arc<TimerDesk>,
    /// The mute desk, which decides the mute requests.
    mutes: Arc<MuteDesk>,
    /// The clip desk, which keeps the answers of the clip sessions.
    clips: Arc<ClipDesk>,
}

impl Conversation {
    /// Decides with `classifier`, `catalog` and `threshold`, and asks `two`. Dispatches to
    /// `queues`, their house and `backfill`, which records the uses of `pools`. Selects the
    /// responses with a random source seeded from the time of `two`. Records the requests in
    /// `habits` and in `recorder`, with IDs from the time of `two` in microseconds, above the
    /// stored IDs of `recorder`. Starts the training runs of `train` requests with the trigger of
    /// `recorder`. Gives the timer and the mute requests to `desks`.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "the use case connects each part of a request"
    )]
    pub fn new(
        pools: Arc<ArcSwap<Pools>>,
        backfill: Arc<Backfill>,
        queues: Arc<Queues>,
        classifier: Arc<CurrentClassifier>,
        catalog: Arc<ArcSwap<Catalog>>,
        threshold: f32,
        two: SystemTwo,
        habits: Arc<Habits>,
        recorder: Recorder,
        desks: Desks,
    ) -> Self {
        use rand::SeedableRng;
        let now = two.clock.now();
        let seed = now.as_millisecond().unsigned_abs();
        let stored = recorder.last_id.map_or(0, |id| id + 1);
        let next_id = now.as_microsecond().unsigned_abs().max(stored);
        let next_id = Arc::new(AtomicU64::new(next_id));
        Self {
            pools,
            backfill,
            queues,
            rng: Arc::new(Mutex::new(StdRng::seed_from_u64(seed))),
            classifier,
            catalog,
            threshold,
            two,
            habits,
            recorder,
            next_id,
            titles: Arc::new(ArcSwap::from_pointee(Vec::new())),
            library: Arc::default(),
            timers: desks.timers,
            mutes: desks.mutes,
            clips: desks.clips,
        }
    }

    /// The reply to the transcript `text` in `context` and its work. An answer in the live clip
    /// session of the satellite goes to the clip desk before any other step. An answer to the open
    /// dialog of the satellite, else of the conversation, can cancel it, fill it or ask again. A
    /// bare "stop" on a satellite where Jarvis does nothing pauses all music. Else the
    /// System One prediction of the normalized text in the area name of the satellite device, its
    /// decision and its dispatch, or the answer of a deferred job when `context` has no
    /// satellite. A question opens a dialog. A new request from a satellite counts in the habits.
    /// Sends the record of each request and each answer except a cancel to the log writer. An
    /// answer links to the first interaction of its dialog. A request from a satellite increases
    /// the generation of the satellite once, after it takes the dialog, so that the older answers
    /// on the satellite drop also when the request fails.
    ///
    /// # Errors
    ///
    /// The prediction fails. The error text is a `failure` answer.
    pub async fn handle(&self, text: &str, context: Context) -> anyhow::Result<Handled> {
        let (area, name) = self.area(context.device_id.as_deref());
        let heard = self.hear(text, &context, name.as_deref(), self.two.clock.now());
        if let Some(clipped) = self.clipped(&heard).await {
            return Ok(clipped);
        }
        self.request(text, &context, area, heard).await
    }

    /// The reply to the request `text` of `heard` in `context` from the area `area` and its work,
    /// as `handle` describes for a request that is no clip answer.
    ///
    /// # Errors
    ///
    /// The prediction fails. The error text is a `failure` answer.
    async fn request(
        &self,
        text: &str,
        context: &Context,
        area: Option<AreaId>,
        mut heard: Heard,
    ) -> anyhow::Result<Handled> {
        let satellite = context.satellite_id.clone();
        let key = satellite.or(context.conversation_id.clone()).map(Key);
        let open = self.take_dialog(key.clone(), &mut heard);
        heard.origin = self.origin(heard.satellite.as_deref(), heard.id);
        let voice = self.identify_voice(&mut heard, context).await;
        let (handled, logged) = self.respond(text, (key, open), area, &mut heard).await?;
        if let Some(logged) = logged {
            self.finish(heard, &handled, logged, voice);
        }
        Ok(handled)
    }

    /// The reply to `heard` as an answer in the live clip session of its satellite, with its
    /// utterance: empty text for a clip, or the `cancelled` reply. `None` without a session.
    async fn clipped(&self, heard: &Heard) -> Option<Handled> {
        let (satellite, text) = (heard.satellite.as_deref()?, &heard.transcript);
        let utterance = heard.utterance.as_ref();
        let utterance = utterance.map(|committed| committed.utterance.clone());
        match self.clips.answer(satellite, text, utterance).await? {
            ClipAnswer::Next => Some(Handled {
                text: String::new(),
                after: None,
            }),
            ClipAnswer::Cancelled => Some(self.cancel().0),
        }
    }

    /// Ends the logged reply `handled` to `heard` with its prediction and decision: writes the
    /// time of its speech on the satellite, its record and the speaker `voice` of the record.
    fn finish(
        &self,
        heard: Heard,
        handled: &Handled,
        (prediction, decided): (Prediction, Decided),
        voice: Option<Identified>,
    ) {
        self.queues.replied(heard.satellite.as_deref(), handled);
        let id = heard.id;
        self.append(heard, &prediction, decided);
        if let Some(identified) = voice {
            self.record_speaker(id, identified);
        }
    }

    /// Asks each prompt of `prompts` on its satellite in a task of its own, until the sender
    /// drops.
    pub async fn run_clips(&self, mut prompts: UnboundedReceiver<Prompt>) {
        while let Some(prompt) = prompts.recv().await {
            tokio::spawn(self.clone().prompt(prompt));
        }
    }

    /// Asks a `clip_prompt` text, with no use record, through the queue of the satellite of
    /// `prompt` with its current generation while `prompt` is current. Gives the result to the
    /// clip desk. A dropped item is a success.
    async fn prompt(self, prompt: Prompt) {
        let satellite = prompt.satellite.as_str();
        let generation = self.queues.generation(satellite);
        let text = self.selected("clip_prompt").text;
        let speak = async {
            if !self.clips.current(&prompt).await {
                return Ok(());
            }
            self.queues.home.ask(satellite, &text).await
        };
        let asked = self
            .queues
            .queued(satellite, generation, &text, speak.boxed());
        let result = asked.await;
        self.clips.asked(&prompt, result).await;
    }

    /// Runs the timer desk on `inputs` with a task for each new ring, which a drop aborts, and
    /// with the mirror task, which sends the mirror commands to HA.
    ///
    /// # Panics
    ///
    /// Never: the mirror task keeps its receiver until the desk drops the sender.
    pub async fn run_timers(&self, inputs: UnboundedReceiver<TimerInput>) {
        let mut rings = JoinSet::new();
        let ring = |helper, ring| {
            while rings.try_join_next().is_some() {}
            rings.spawn(self.clone().ring(helper, ring));
        };
        let (sender, mirrors) = tokio::sync::mpsc::unbounded_channel();
        let mirror = move |mirror| sender.send(mirror).expect("the mirror task runs");
        tokio::join!(self.timers.run(inputs, ring, mirror), self.mirror(mirrors));
        rings.detach_all();
    }

    /// Sends the queued calls of the mirror commands of `mirrors` through `Home::assist`, one at a
    /// time, until the sender drops. Before each call, moves the commands of the channel into the
    /// queue. Logs a failed call.
    async fn mirror(&self, mut mirrors: UnboundedReceiver<Mirror>) {
        let mut queue = VecDeque::new();
        loop {
            if queue.is_empty() {
                let Some(mirror) = mirrors.recv().await else {
                    return;
                };
                queued(&mut queue, &mirror, self.two.clock.now());
            }
            while let Ok(mirror) = mirrors.try_recv() {
                queued(&mut queue, &mirror, self.two.clock.now());
            }
            let Some(MirrorCall {
                satellite,
                text,
                kind,
                ..
            }) = queue.pop_front()
            else {
                continue;
            };
            let Err(error) = self.queues.home.assist(&satellite, &text).await else {
                continue;
            };
            // A start first cancels a mirror of an earlier run, which usually does not exist.
            if kind == CallKind::Replace {
                tracing::debug!("no mirror to cancel on {satellite}: {error:#}");
            } else {
                tracing::warn!("the mirror call \"{text}\" on {satellite} failed: {error:#}");
            }
        }
    }

    /// Announces the end of the timer of `ring` of `helper` on its satellite through its queue,
    /// `RINGS` times, each `RING_INTERVAL` after the start of the one before or when it ends,
    /// while the timer desk keeps the ring. Logs a failed announce.
    async fn ring(self, helper: String, ring: Ring) {
        let (timers, satellite) = (&self.timers, ring.satellite.as_str());
        for count in 0..RINGS {
            tokio::time::sleep_until(ring.start + RING_INTERVAL * count).await;
            if !timers.rings(&helper, ring.number).await {
                break;
            }
            let Some(text) = self.done(&ring.timer) else {
                break;
            };
            let generation = self.queues.generation(satellite);
            let speak = async {
                if !timers.rings(&helper, ring.number).await {
                    return Ok(());
                }
                self.queues.home.announce(satellite, &text).await
            };
            let announced = self
                .queues
                .queued(satellite, generation, &text, speak.boxed());
            if let Err(error) = announced.await {
                tracing::warn!("the ring on {satellite} failed: {error:#}");
            }
        }
        timers.end(&helper, ring.number).await;
    }

    /// The ring text of `timer` from the current pools. Records its use.
    fn done(&self, timer: &Timer) -> Option<String> {
        let chosen = {
            let pools = self.pools.load();
            let mut rng = self.rng.lock().expect("no lock holder panics");
            timers::done(timer, &pools, &mut rng)?
        };
        self.backfill.record_use(chosen.pool, chosen.index);
        Some(chosen.text)
    }

    /// The identification of the voice request `heard` in `context` with its embedding, which also
    /// sets the form of address of `heard`. `None` without an utterance, and after a failure of the
    /// embedding or of the voice profiles, which keeps the address of `heard`.
    async fn identify_voice(&self, heard: &mut Heard, context: &Context) -> Option<Identified> {
        let (id, committed) = (heard.id, heard.utterance.as_mut()?);
        let origin = (context.satellite_id.clone(), context.device_id.clone());
        let speakers = &self.recorder.speakers;
        let identified = speakers
            .identified(&self.queues.cache, origin, committed)
            .await;
        let identified = identified
            .inspect_err(|error| tracing::info!("no voice identification for {id}: {error:#}"))
            .ok()?;
        let found = identified.found.as_ref();
        heard.address = found.and_then(|found| speakers.addresses.get(&found.person.0).cloned());
        Some(identified)
    }

    /// The reply to `text` of `heard` with the dialog key `key` and its `open` dialog from the area
    /// `area`, as `handle` describes, and its record, except for a cancel.
    ///
    /// # Errors
    ///
    /// The prediction fails.
    async fn respond(
        &self,
        text: &str,
        (key, open): (Option<Key>, Option<(Dialog, Key)>),
        area: Option<AreaId>,
        heard: &mut Heard,
    ) -> anyhow::Result<Answered> {
        let routed = self.route(text, open, heard).await?;
        let (prediction, transcript, turn) = match routed {
            ControlFlow::Continue(routed) => routed,
            ControlFlow::Break(answered) => return Ok(answered),
        };
        if turn == Turn::New {
            heard.link = None;
        }
        let now = heard.time;
        let request = Request {
            transcript,
            area,
            now,
            address: heard.address.clone(),
        };
        let acted = self.act(&prediction, &request, key, heard, turn).await;
        let Some((handled, decided)) = acted else {
            return Ok(self.cancel());
        };
        Ok((handled, Some((prediction, decided))))
    }

    /// `text` in `context` from the area `name` at `now`, with a new interaction ID and, from a
    /// satellite, the utterance of `text` and whether Jarvis is busy there.
    fn hear(&self, text: &str, context: &Context, name: Option<&str>, now: Timestamp) -> Heard {
        let satellite = context.satellite_id.clone();
        let busy = satellite.as_deref().is_some_and(|id| self.queues.busy(id));
        // A typed request never gets voice audio.
        let utterance = satellite
            .as_ref()
            .and_then(|_| self.recorder.utterances.correlate(text));
        Heard {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            time: now,
            satellite,
            transcript: text.to_owned(),
            model_context: training::context_text(name),
            model: self.classifier.0.load_full(),
            utterance,
            link: None,
            address: self.address(context),
            origin: None,
            busy,
        }
    }

    /// The form of address of the speaker of a request in `context`, whom presence and proximity
    /// in the hot cache identify, without the voice embedding.
    fn address(&self, context: &Context) -> Option<String> {
        let speakers = &self.recorder.speakers;
        let origin = (context.satellite_id.clone(), context.device_id.clone());
        let signals = speakers.signals(&self.queues.cache.borrow(), origin, None);
        let found = speakers.identify(&signals)?;
        speakers.addresses.get(&found.person.0).cloned()
    }

    /// Sends the record of `heard` with `prediction` and `decided` to the log writer, with the
    /// audio of its utterance.
    fn append(&self, heard: Heard, prediction: &Prediction, decided: Decided) {
        let Decided {
            route,
            call,
            response,
        } = decided;
        let (audio, voice_end) = heard.utterance.map_or((None, None), |committed| {
            (
                Some(committed.utterance.audio),
                committed.utterance.voice_end,
            )
        });
        let interaction = Interaction {
            id: heard.id,
            time: heard.time,
            satellite: heard.satellite,
            slots: tagged(&prediction.slots, &intent::normalize(&heard.transcript)),
            transcript: heard.transcript,
            model_context: heard.model_context,
            model: heard.model.run.clone(),
            top_labels: prediction.ranked.iter().take(3).cloned().collect(),
            action: action(prediction, call.as_ref()),
            decision: route,
            service_calls: call.into_iter().collect(),
            responses: vec![response],
            latency_ms: latency_ms(voice_end, self.two.clock.now()),
            link: heard.link,
            marks: Vec::new(),
            speaker: None,
            source: None,
            embedded: false,
        };
        // A send fails only after the writer ended, at shutdown.
        let write = Write::Append(Box::new(interaction), audio);
        let _ = self.recorder.writer.send(write);
    }

    /// Sends the `Speaker` update of the voice request `id` with `identified` to the log writer,
    /// and spawns the enroll of its embedding when rule 5 allows it.
    fn record_speaker(&self, id: u64, identified: Identified) {
        let Identified {
            embedding,
            signals,
            found,
            voiced_ms,
        } = identified;
        let change = speaker_change(found.as_ref(), &embedding);
        // A send fails only after the writer ended, at shutdown.
        let _ = self.recorder.writer.send(Write::Update(id, change));
        let speakers = Arc::clone(&self.recorder.speakers);
        let enrollee = found.and_then(|found| speakers.enrollee(&signals, found, voiced_ms));
        let Some(person) = enrollee else {
            return;
        };
        tokio::spawn(async move {
            if let Err(error) = speakers.voices.enroll(&person, id, &embedding).await {
                tracing::info!("no voice enroll for {id}: {error:#}");
            }
        });
    }

    /// The open dialog of `key` at the time of `heard` and its key. The dialog map and the link
    /// map no longer have it. Its first interaction becomes the link of `heard`.
    fn take_dialog(&self, key: Option<Key>, heard: &mut Heard) -> Option<(Dialog, Key)> {
        let key = key?;
        let timeout = self.queues.dialog.timeout_s;
        // The dialog lock also guards the link, so one request takes both.
        let mut dialogs = self.queues.dialogs();
        let link = self.queues.take_link(&key);
        let dialog = dialogs.take(&key, heard.time, timeout)?;
        heard.link = link;
        Some((dialog, key))
    }

    /// The dispatch of the decision for `prediction` of `request` on the satellite of `heard`. A
    /// question opens a dialog for `key`. A new request from a satellite counts in the habits.
    /// Logs the request. Also the parts of its record that the decision gives. `None` when `timed`
    /// gives none.
    async fn act(
        &self,
        prediction: &Prediction,
        request: &Request,
        key: Option<Key>,
        heard: &Heard,
        turn: Turn,
    ) -> Option<(Handled, Decided)> {
        let (decision, guard) = self.timed(prediction, request, heard, turn).await?;
        let (mut decided, pending) = self.parts(&decision);
        let route = decided.route;
        self.record(prediction, route, heard, turn);
        let area = request.area.as_ref();
        let (handled, answer) = self.reply(decision, area, heard, key.clone(), guard).await;
        if let (Some(key), Some(pending)) = (key, pending) {
            self.open(key, pending, heard);
        }
        let (top, reply) = (prediction.ranked.first(), handled.text.as_str());
        let transcript = request.transcript.as_str();
        tracing::info!(transcript, ?top, ?route, reply, "handled");
        decided.response = answer.unwrap_or(decided.response);
        Some((handled, decided))
    }

    /// The decision for `prediction` of `request` (`started`) in `turn`, with a `Timer` as the
    /// decision of the timer desk for the satellite of `heard` at its time, and the guard of its
    /// call, and a `Mute` as the decision of the mute desk and its call (`muted`). `None` for a
    /// `Stop` turn whose decision is not a `Reply`.
    async fn timed(
        &self,
        prediction: &Prediction,
        request: &Request,
        heard: &Heard,
        turn: Turn,
    ) -> Option<(Decision, Option<Guard>)> {
        let decision = self.started(self.decide(prediction, request));
        if turn == Turn::Stop && !matches!(decision, Decision::Reply { .. }) {
            return None;
        }
        let request = match decision {
            Decision::Timer(request) => request,
            Decision::Mute(request) => return Some(self.muted(&request, heard).await),
            decision => return Some((decision, None)),
        };
        let (satellite, pools) = (heard.satellite.clone(), self.pools.load());
        let timers = &self.timers;
        let timed = timers.decide(&request, satellite, heard.time, &pools, &self.rng);
        let (decision, guard) = timed.await;
        Some((decision, guard.map(Guard::Timer)))
    }

    /// The decision of the mute desk for `request` on the satellite of `heard`, after it stops the
    /// rings there, and the guard of its call.
    async fn muted(&self, request: &MuteRequest, heard: &Heard) -> (Decision, Option<Guard>) {
        let satellite = heard.satellite.as_deref();
        if let Some(satellite) = satellite {
            self.timers.stop(satellite).await;
        }
        let pools = self.pools.load();
        let (decision, call) = self.mutes.decide(request, satellite, &pools, &self.rng);
        (decision, call.map(Guard::Mute))
    }

    /// `decision`, with a `Train` as a `Reply` with its reply when `voice` of the trigger starts a
    /// run, else with its `busy` reply.
    fn started(&self, decision: Decision) -> Decision {
        let Decision::Train { reply, busy } = decision else {
            return decision;
        };
        let reply = if self.recorder.trigger.voice() {
            reply
        } else {
            busy
        };
        Decision::Reply { reply, call: None }
    }

    /// Opens a dialog on `key` that waits for `pending`, asked at the time of `heard`, with the
    /// first interaction of the dialog of `heard`, else `heard` itself, as its first. Opens none
    /// when a newer request on the satellite of `heard` started, because its question drops.
    fn open(&self, key: Key, pending: Pending, heard: &Heard) {
        let mut dialogs = self.queues.dialogs();
        let current = |origin: &Origin| dialogs.generation(&key) == origin.generation;
        if !heard.origin.as_ref().is_none_or(current) {
            return;
        }
        self.queues.set_link(key.clone(), heard.first());
        dialogs.open(key, pending, heard.time);
    }

    /// The parts of the record that `decision` gives, with its reply, filler or question as the
    /// response, and the dialog that its question opens.
    fn parts(&self, decision: &Decision) -> (Decided, Option<Pending>) {
        let (route, call, chosen, pending) = match decision {
            Decision::Reply { reply, call } => (Route::Reply, call.clone(), reply, None),
            Decision::Defer {
                filler,
                job: Job::Fetch { .. },
            } => (Route::Fetch, None, filler, None),
            Decision::Defer {
                filler,
                job: Job::Llm(_),
            } => (Route::Llm, None, filler, None),
            Decision::Ask { question, pending } => {
                (Route::Ask, None, question, Some(pending.clone()))
            }
            Decision::Train { .. } | Decision::Timer(_) | Decision::Mute(_) => {
                unreachable!("replaced before dispatch")
            }
        };
        let response = self.spoken(chosen.clone());
        let decided = Decided {
            route,
            call,
            response,
        };
        (decided, pending)
    }

    /// Records the top intent of `prediction` at the time of `heard` in the habits when `heard` is
    /// a new request from a satellite and the decision of kind `route` does not defer to System
    /// Two.
    fn record(&self, prediction: &Prediction, route: Route, heard: &Heard, turn: Turn) {
        // Only a spoken request counts. Text from the HA UI has no satellite.
        let spoken = turn == Turn::New && heard.satellite.is_some();
        let top = prediction
            .ranked
            .first()
            .filter(|_| spoken && !matches!(route, Route::Llm));
        if let Some((intent, _)) = top {
            self.habits.observe(intent.clone(), heard.time);
        }
    }

    /// The reply to `text` as an answer to the `open` dialog and its key on the satellite of
    /// `heard` at its time: the `cancelled` reply to a cancel phrase, or a question again, with
    /// the prediction and the record parts of an unclear answer. Else the prediction to decide and
    /// its transcript: the filled intent of a `Slot` dialog, the `music_pause` of a bare "stop", or
    /// the System One prediction of `text` in the area of `heard`, and the kind of the turn.
    ///
    /// # Errors
    ///
    /// The prediction fails.
    async fn route(
        &self,
        text: &str,
        open: Option<(Dialog, Key)>,
        heard: &Heard,
    ) -> anyhow::Result<ControlFlow<Answered, (Prediction, String, Turn)>> {
        if let Some(cancelled) = self.cancelled(text, open.as_ref(), heard).await {
            return Ok(cancelled);
        }
        let Some((dialog, key)) = open else {
            return Ok(ControlFlow::Continue((
                self.predict(text, heard).await?,
                text.to_owned(),
                Turn::New,
            )));
        };
        if let Some((prediction, transcript)) = self.filled(&dialog, text) {
            return Ok(ControlFlow::Continue((
                prediction,
                transcript,
                Turn::Answer,
            )));
        }
        let prediction = self.predict(text, heard).await?;
        if self.is_clear(&prediction) {
            return Ok(ControlFlow::Continue((
                prediction,
                text.to_owned(),
                Turn::New,
            )));
        }
        let unclear = self.unclear(text, prediction, dialog, key, heard);
        Ok(ControlFlow::Break(unclear.await))
    }

    /// The reply to the unclear answer `text` of `heard` to `dialog` of `key`, and its record with
    /// `prediction`: for an `Llm` dialog, a filler and the System Two answer to the call of the
    /// dialog, or the answer itself without a satellite. Else a question again.
    async fn unclear(
        &self,
        text: &str,
        prediction: Prediction,
        dialog: Dialog,
        key: Key,
        heard: &Heard,
    ) -> Answered {
        let Pending::Llm {
            response_id,
            call_id,
        } = dialog.pending
        else {
            return self.ask_again(prediction, dialog, key, heard);
        };
        let thread = Thread {
            request: heard.origin.clone(),
            key: Some(key),
            first: heard.link,
            turns: dialog.turns,
            answers: Some(AskCall {
                response_id,
                call_id,
            }),
            address: heard.address.clone(),
        };
        if thread.request.is_some() {
            let after = self.llm(text.to_owned(), None, thread);
            let filler = self.spoken(self.chosen("filler"));
            return said(prediction, Route::Llm, filler, Some(after));
        }
        let answer = self.answer(text, None, &thread).await;
        let spoken = self.or_failure(answer.map(|all| unpooled(all.join(" "))));
        said(prediction, Route::Llm, spoken, None)
    }

    /// The `cancelled` reply to the cancel phrase `text` of `heard` (`cancel`). On a satellite, it
    /// stops the rings there, and a bare "stop" when Jarvis did nothing there continues as
    /// `music_pause`. Else it closes the `open` dialog, and needs one.
    async fn cancelled(
        &self,
        text: &str,
        open: Option<&(Dialog, Key)>,
        heard: &Heard,
    ) -> Option<ControlFlow<Answered, (Prediction, String, Turn)>> {
        if !dialog::is_cancel(text, &self.queues.dialog.cancel) {
            return None;
        }
        // `handle` closed the dialog of the satellite when it increased its generation.
        if let Some(satellite) = &heard.satellite {
            let stopped = self.timers.stop(satellite).await;
            if !(stopped || heard.busy || open.is_some()) && intent::normalize(text) == "stop" {
                let ranked = vec![("music_pause".to_owned(), 1.0)];
                let prediction = Prediction {
                    ranked,
                    slots: Vec::new(),
                };
                return Some(ControlFlow::Continue((
                    prediction,
                    text.to_owned(),
                    Turn::Stop,
                )));
            }
        } else {
            self.queues.dialogs().close(open?.1.clone());
        }
        Some(ControlFlow::Break(self.cancel()))
    }

    /// The `cancelled` reply, with no record.
    fn cancel(&self) -> Answered {
        let text = self.pick("cancelled");
        (Handled { text, after: None }, None)
    }

    /// The prediction of the normalized `text` in the model context of `heard` by the System One
    /// model of `heard`.
    ///
    /// # Errors
    ///
    /// The prediction fails. The error text is a `failure` answer.
    async fn predict(&self, text: &str, heard: &Heard) -> anyhow::Result<Prediction> {
        let (classifier, text) = (&heard.model.classifier, intent::normalize(text));
        let prediction = classifier.predict(&heard.model_context, &text).await;
        prediction.map_err(|error| {
            tracing::warn!("the prediction failed: {error:#}");
            anyhow::anyhow!(self.pick("failure"))
        })
    }

    /// True when the top label of `prediction` is not `unknown` and has at least the threshold.
    fn is_clear(&self, prediction: &Prediction) -> bool {
        let top = prediction.ranked.first();
        top.is_some_and(|(label, probability)| label != "unknown" && *probability >= self.threshold)
    }

    /// The intent of the `Slot` dialog `dialog` with probability 1 and the value that `text` fills
    /// in place of the missing slot, and the transcript of the dialog with "in" and the value. A
    /// `duration` dialog takes the normalized `text` when `timers::duration` reads it. `None` when
    /// the dialog has no choices or no choice fits.
    fn filled(&self, dialog: &Dialog, text: &str) -> Option<(Prediction, String)> {
        let Pending::Slot {
            intent,
            slots,
            missing,
            choices,
            transcript,
        } = &dialog.pending
        else {
            return None;
        };
        let similarity = self.queues.dialog.choice_similarity;
        let value = if missing == "duration" {
            Some(intent::normalize(text)).filter(|value| timers::duration(value).is_some())
        } else {
            dialog::fill(text, choices, similarity).filter(|_| !choices.is_empty())
        }?;
        let transcript = format!("{transcript} in {value}");
        let kept = slots.iter().filter(|slot| &slot.name != missing).cloned();
        let filled = Slot {
            name: missing.clone(),
            value,
        };
        let prediction = Prediction {
            ranked: vec![(intent.clone(), 1.0)],
            slots: kept.chain([filled]).collect(),
        };
        Some((prediction, transcript))
    }

    /// `dialog` of `key` with its question again (`asked_again`) on the satellite of `heard` at its
    /// time, in its queue with the generation of `heard`, or a `failure` answer at the turn limit
    /// or when the question does not render. Also its record with `prediction`.
    fn ask_again(
        &self,
        prediction: Prediction,
        dialog: Dialog,
        key: Key,
        heard: &Heard,
    ) -> Answered {
        let max_turns = self.queues.dialog.max_turns;
        let next = dialog::next_turn(dialog, max_turns, heard.time);
        let question = next.as_ref().and_then(|next| self.again(&next.pending));
        let (Some(next), Some(question)) = (next, question) else {
            return said(prediction, Route::Reply, self.failure(), None);
        };
        let generation = heard.origin.as_ref().map(|origin| origin.generation);
        self.queues.put(key, next, heard.link, generation);
        let request = heard.origin.clone();
        let response = self.spoken(question.clone());
        let (question, after) = self.ask(question, request);
        let (mut handled, logged) = said(prediction, Route::Ask, response, after);
        handled.text = question.text;
        (handled, logged)
    }

    /// The question again of the dialog that waits for `pending` (`asked_again`), or `None` when it
    /// does not render.
    fn again(&self, pending: &Pending) -> Option<Chosen> {
        let (pool, context) = asked_again(pending);
        let mut question = self.chosen(pool);
        question.text = responses::render(&question.text, &context).ok()?;
        Some(question)
    }

    /// The ID and the name of the area of the device `device` in the hot cache.
    fn area(&self, device: Option<&str>) -> (Option<AreaId>, Option<String>) {
        let cache = self.queues.cache.borrow();
        let Some(id) = device.and_then(|device| cache.area_of_device(device)) else {
            return (None, None);
        };
        let area = cache.areas.iter().find(|area| &area.area_id == id);
        (Some(id.clone()), area.map(|area| area.name.clone()))
    }

    /// The decision for `prediction` with its Plex title matched (`titled`) of `request`
    /// (`decided`), a `not_in_library` reply when the title has no match, a reply with the fresh
    /// prefetched answer of `prefetched` or `prefetched_fetch`.
    fn decide(&self, prediction: &Prediction, request: &Request) -> Decision {
        if let Some(text) = self.prefetched(prediction, request) {
            return stored_reply(text);
        }
        let catalog = &self.catalog.load();
        let Some(prediction) = self.titled(prediction, catalog) else {
            let reply = self.chosen("not_in_library");
            return Decision::Reply { reply, call: None };
        };
        let decision = self.decided(prediction, request, catalog);
        match self.prefetched_fetch(&decision, request) {
            Some(text) => stored_reply(text),
            None => decision,
        }
    }

    /// The decision for `prediction` of `request` in the current hot cache and pools, after the
    /// bare resume (`resume`) and the commands on the players that play (`playing`).
    fn decided(
        &self,
        mut prediction: Prediction,
        request: &Request,
        catalog: &Catalog,
    ) -> Decision {
        let (cache, pools) = (self.queues.cache.borrow(), self.pools.load());
        if self.is_clear(&prediction) {
            resume(&mut prediction, request.area.as_ref(), catalog, &cache);
        }
        let rng = &mut self.rng.lock().expect("no lock holder panics");
        if let Some(decision) = self.playing(&prediction, request, catalog, &cache, &pools, rng) {
            return decision;
        }
        decide::decide(
            &prediction,
            request,
            catalog,
            &cache,
            &pools,
            self.threshold,
            rng,
        )
    }

    /// The decision of a clear shuffle intent on the player that plays now (`decide::on_playing`),
    /// or of a clear `music_pause` on all players that play (`decide::on_all_playing`). `None` for
    /// another prediction, or a `music_pause` whose area slot names no area and not the house.
    fn playing(
        &self,
        prediction: &Prediction,
        request: &Request,
        catalog: &Catalog,
        cache: &StateCache,
        pools: &Pools,
        rng: &mut StdRng,
    ) -> Option<Decision> {
        let (label, _) = prediction
            .ranked
            .first()
            .filter(|_| self.is_clear(prediction))?;
        let mut intents = catalog.intents.iter();
        let intent = intents.find(|intent| &intent.name == label)?;
        if intent.service.as_deref() == Some("media_player.shuffle_set") {
            return Some(decide::on_playing(intent, request, cache, pools, rng));
        }
        // By the name, because `tv_pause` has the same service.
        let pause = intent.name == "music_pause";
        pause.then(|| decide::on_all_playing(intent, prediction, request, cache, pools, rng))?
    }

    /// `prediction` with its Plex title matched against the title list (`retitled`), or
    /// `prediction` when it is not clear, it has no title slot of its intent, or the list is
    /// empty. `None` when no title matches.
    fn titled(&self, prediction: &Prediction, catalog: &Catalog) -> Option<Prediction> {
        let titles = self.titles.load();
        let usable = self.is_clear(prediction) && !titles.is_empty();
        let Some((kind, spoken)) = title_slot(prediction, catalog).filter(|_| usable) else {
            return Some(prediction.clone());
        };
        let similarity = self.queues.dialog.choice_similarity;
        let found = matched(spoken, kind, &titles, similarity)?;
        retitled(prediction, kind, found, catalog)
    }

    /// The text of the fresh prefetched answer with the area of `request`, when the top intent of
    /// `prediction` is a prefetch intent at or above the threshold. Keeps that area as the area of
    /// the most recent request of the intent.
    fn prefetched(&self, prediction: &Prediction, request: &Request) -> Option<String> {
        let (label, probability) = prediction.ranked.first()?;
        let catalog = self.catalog.load();
        let intent = catalog
            .intents
            .iter()
            .find(|intent| &intent.name == label)?;
        let prefetch = intent.kind == Kind::Prefetch && *probability >= self.threshold;
        let fresh_min = intent.fresh_min.filter(|_| prefetch)?;
        self.stored(label, None, fresh_min, request)
    }

    /// The text of the fresh prefetched answer of the fetch of `decision` with its call and the
    /// area of `request`. Keeps that area as the area of the most recent request of the intent.
    fn prefetched_fetch(&self, decision: &Decision, request: &Request) -> Option<String> {
        let Decision::Defer {
            job: Job::Fetch { call, pool },
            ..
        } = decision
        else {
            return None;
        };
        let catalog = self.catalog.load();
        let intent = catalog.intents.iter().find(|intent| &intent.name == pool)?;
        self.stored(pool, Some(call), intent.fresh_min?, request)
    }

    /// The text of the stored answer of the intent `name` with `call` and the area of `request`,
    /// when it is fresh with `fresh_min`. Keeps that area as the area of the most recent request
    /// of the intent.
    fn stored(
        &self,
        name: &str,
        call: Option<&PluginCall>,
        fresh_min: u32,
        request: &Request,
    ) -> Option<String> {
        let answers = &self.two.answers;
        answers.heard(name, request.area.clone());
        answers.fresh(name, call, request.area.as_ref(), request.now, fresh_min)
    }

    /// The dispatch of `decision` of `heard` from `area` on its satellite, with the guard of its
    /// call. Without a satellite, the answer of a deferred job, whose question opens a dialog
    /// for `key`, or a `failure` answer when the job fails, and that answer as a response.
    async fn reply(
        &self,
        decision: Decision,
        area: Option<&AreaId>,
        heard: &Heard,
        key: Option<Key>,
        guard: Option<Guard>,
    ) -> (Handled, Option<Spoken>) {
        let answer = match (decision, heard.satellite.as_deref()) {
            (Decision::Defer { job, .. }, None) => match job {
                Job::Fetch { call, pool } => self.fetched(&call, &pool).await,
                Job::Llm(text) => {
                    let thread = heard.thread(key);
                    let answer = self.answer(&text, area, &thread).await;
                    answer.map(|all| unpooled(all.join(" ")))
                }
            },
            (decision, _) => {
                let (request, address) = (heard.origin.clone(), heard.address.as_deref());
                return (
                    self.dispatch(decision, area, request, heard.first(), address, guard),
                    None,
                );
            }
        };
        let spoken = self.or_failure(answer);
        let text = spoken.text.clone();
        (Handled { text, after: None }, Some(spoken))
    }

    /// The reply, filler or question of `decision` and its service call from `area` as background
    /// work, and its fetch, answer or question only with `request`, its satellite and generation.
    /// Records the use of the reply. Later announces go to the record of `request`. A question of
    /// System Two links its answers to the record `first` and gets `address`, the form of address
    /// of the speaker. The call ends `guard`.
    fn dispatch(
        &self,
        decision: Decision,
        area: Option<&AreaId>,
        request: Option<Origin>,
        first: u64,
        address: Option<&str>,
        guard: Option<Guard>,
    ) -> Handled {
        let (chosen, after) = match decision {
            Decision::Reply { reply, call } => self.replied(reply, call, request, guard),
            Decision::Defer {
                filler,
                job: Job::Fetch { call, pool },
            } => (
                filler,
                request.map(|request| self.fetch(call, pool, request)),
            ),
            Decision::Defer {
                filler,
                job: Job::Llm(text),
            } => (filler, self.deferred(text, area, request, first, address)),
            Decision::Ask { question, .. } => self.ask(question, request),
            Decision::Train { .. } | Decision::Timer(_) | Decision::Mute(_) => {
                unreachable!("replaced before dispatch")
            }
        };
        let Chosen { text, pool, index } = chosen;
        self.backfill.record_use(pool, index);
        Handled { text, after }
    }

    /// The System Two answer to `text` from `area` as background work, only with `request`. Its
    /// question links its answers to the record `first` and gets the form of address `address`.
    fn deferred(
        &self,
        text: String,
        area: Option<&AreaId>,
        request: Option<Origin>,
        first: u64,
        address: Option<&str>,
    ) -> Option<Work> {
        let thread = Thread {
            request: Some(request?),
            first: Some(first),
            address: address.map(str::to_owned),
            ..Thread::default()
        };
        Some(self.llm(text, area.cloned(), thread))
    }

    /// The origin of the request `id` on `satellite`, with the next generation of the satellite.
    fn origin(&self, satellite: Option<&str>, id: u64) -> Option<Origin> {
        satellite.map(|satellite| Origin {
            satellite: satellite.to_owned(),
            generation: self.queues.next_generation(satellite),
            id,
        })
    }

    /// `reply` and the work of `call` for `request`, which ends `guard`, with a search first when
    /// the intent of the pool of `reply` has `search`, or a Plezy play when it has `title`.
    fn replied(
        &self,
        reply: Chosen,
        call: Option<ServiceCall>,
        request: Option<Origin>,
        guard: Option<Guard>,
    ) -> (Chosen, Option<Work>) {
        let catalog = self.catalog.load();
        let mut intents = catalog.intents.iter();
        let intent = intents.find(|intent| intent.name == reply.pool);
        let search = intent.is_some_and(|intent| intent.search);
        let kind = intent.and_then(|intent| intent.title.clone());
        let after = call.map(|call| self.after(call, (search, kind), request, guard));
        (reply, after)
    }

    /// Empty text and `question` in the queue of the satellite of `request` with the generation of
    /// `request`, or the text of `question` with no `request`.
    fn ask(&self, mut question: Chosen, request: Option<Origin>) -> (Chosen, Option<Work>) {
        let Some(Origin {
            satellite,
            generation,
            ..
        }) = request
        else {
            return (question, None);
        };
        let (queues, text) = (Arc::clone(&self.queues), mem::take(&mut question.text));
        let ask = async move {
            let speak = queues.home.ask(&satellite, &text);
            queues.queued(&satellite, generation, &text, speak).await
        };
        (question, Some(ask.boxed()))
    }

    /// Plays the title of the kind `kind` of `call` through Plezy (`watch`), or makes the calls
    /// of `resolve` of `call` with `search` in order, through `guard`. When one fails, makes no
    /// more calls, logs the error, queues a `failure` answer on the satellite of `request` with the
    /// generation of `request`, and records its use.
    fn after(
        &self,
        call: ServiceCall,
        (search, kind): (bool, Option<String>),
        request: Option<Origin>,
        guard: Option<Guard>,
    ) -> Work {
        let conversation = self.clone();
        async move {
            let work = async {
                if let Some(kind) = kind {
                    conversation.watch(call, &kind).await
                } else {
                    let calls = conversation.resolve(call, search).await;
                    conversation.make(calls).await
                }
            };
            let made = match guard {
                Some(guard) => guard.made(work).await,
                None => work.await,
            };
            let Err(error) = made else {
                return Ok(());
            };
            tracing::warn!("the call failed: {error:#}");
            let Some(origin) = request else {
                return Ok(());
            };
            conversation.announce(&origin, conversation.failure()).await
        }
        .boxed()
    }

    /// Plays the Plezy `link` of the title of the kind `kind` of `call` on its target: turns the
    /// target on, plays the link, and after `PLEZY_WAIT` presses Select on its remote.
    async fn watch(&self, call: ServiceCall, kind: &str) -> anyhow::Result<()> {
        use anyhow::Context as _;

        let link = self.link(&call.data, kind).await?;
        let target = call.target.first().context("no target")?;
        let select = select(target)?;
        let on = played_call("media_player", "turn_on", target, Map::new());
        let data = [("media_content_type", "url"), ("media_content_id", &link)];
        let play = played_call("media_player", "play_media", target, data_of(&data));
        self.make(vec![on, play]).await?;
        tokio::time::sleep(PLEZY_WAIT).await;
        self.make(vec![select]).await
    }

    /// The Plezy link of the first title of the kind `kind` whose name is the value of `kind` in
    /// `data`: its key, or the key of the episode `episode` of the season `season` of `data`, and
    /// the `mode` of `data`. An error when the library has no such episode or no library is set.
    async fn link(&self, data: &Map<String, Value>, kind: &str) -> anyhow::Result<String> {
        use anyhow::Context as _;

        let (server, key) = self.title_of(data, kind)?;
        let season = data.get("season").and_then(Value::as_u64);
        let episode = data.get("episode").and_then(Value::as_u64);
        let item = match (season, episode) {
            (Some(season), Some(episode)) => {
                let library = self.library.get().context("no media library")?;
                library.episode(&key, season, episode).await?
            }
            _ => key,
        };
        let mode = data.get("mode").and_then(Value::as_str);
        let mode = mode.map(|mode| format!("&mode={mode}")).unwrap_or_default();
        Ok(format!("plezy://play?server={server}&id={item}{mode}"))
    }

    /// The server and the key of the first title of the kind `kind` whose name is the value of
    /// `kind` in `data`, or an error.
    fn title_of(&self, data: &Map<String, Value>, kind: &str) -> anyhow::Result<(String, String)> {
        use anyhow::Context as _;

        let name = data.get(kind).and_then(Value::as_str);
        let titles = self.titles.load();
        let mut kept = titles.iter().filter(|title| title.kind == kind);
        let found = kept.find(|title| Some(title.name.as_str()) == name);
        let found = found.with_context(|| format!("no {kind} {name:?} in the library"))?;
        Ok((found.server.clone(), found.key.clone()))
    }

    /// Makes `calls` in order, up to the first that fails.
    async fn make(&self, calls: Vec<ServiceCall>) -> anyhow::Result<()> {
        for call in calls {
            self.queues.home.call(call).await?;
        }
        Ok(())
    }

    /// With `search`, the `plays` of `call` for the items of `search` of its `media_id` in the
    /// config entry of its first target, else `call`. Logs a failed search.
    async fn resolve(&self, call: ServiceCall, search: bool) -> Vec<ServiceCall> {
        let name = call.data.get("media_id").and_then(Value::as_str);
        let entry = {
            let cache = self.queues.cache.borrow();
            let mut entities = cache.entities.iter();
            let found = entities.find(|entity| Some(&entity.entity_id.0) == call.target.first());
            found.and_then(|entity| entity.config_entry_id.clone())
        };
        let (true, Some(name), Some(entry)) = (search, name.map(str::to_owned), entry) else {
            return vec![call];
        };
        let items = self.search(&name, &entry).await.unwrap_or_else(|error| {
            tracing::warn!("the music search failed: {error:#}");
            Vec::new()
        });
        plays(call, items)
    }

    /// The items to play for the best match of `name` in the library playlists of the Music
    /// Assistant config entry `entry`, else in its artists, albums and tracks: the first track of
    /// an artist match and then the match, or only the match. An error when a search fails or its
    /// response does not parse.
    async fn search(&self, name: &str, entry: &str) -> anyhow::Result<Vec<MediaItem>> {
        let library = serde_json::json!({ "config_entry_id": entry, "name": name,
            "media_type": ["playlist"], "library_only": true });
        let all = serde_json::json!({ "config_entry_id": entry, "name": name,
            "media_type": ["artist", "album", "track"] });
        for data in [library, all] {
            let call = ServiceCall {
                domain: "music_assistant".to_owned(),
                service: "search".to_owned(),
                target: Vec::new(),
                data: serde_json::from_value(data)?,
                return_response: true,
            };
            let response = self.queues.home.call(call).await?.unwrap_or_default();
            let results: SearchResults = serde_json::from_value(response)?;
            if let Some(found) = decide::best_match(&results, name) {
                return Ok(items(&results, found));
            }
        }
        Ok(Vec::new())
    }

    /// Fetches `call` while `request` is the newest of its satellite. Queues its answer of `pool`,
    /// or a `failure` answer when it fails, with the generation of `request`.
    fn fetch(&self, call: PluginCall, pool: String, origin: Origin) -> Work {
        let conversation = self.clone();
        let work = self.queues.work(&origin.satellite, origin.generation);
        async move {
            let _work = work;
            if !conversation
                .queues
                .is_current(&origin.satellite, origin.generation)
            {
                return Ok(());
            }
            let answer = conversation.fetched(&call, &pool).await;
            let spoken = conversation.or_failure(answer);
            conversation.announce(&origin, spoken).await
        }
        .boxed()
    }

    /// Announces each sentence of the System Two answer to `text` from `area` in `thread` on the
    /// satellite of its request as it arrives, or a `failure` answer when the answer fails.
    fn llm(&self, text: String, area: Option<AreaId>, thread: Thread) -> Work {
        let conversation = self.clone();
        let origin = thread.request.as_ref();
        let work = origin.map(|origin| self.queues.work(&origin.satellite, origin.generation));
        async move {
            let _work = work;
            let answer = conversation.answer(&text, area.as_ref(), &thread).await;
            let (Err(error), Some(origin)) = (answer, &thread.request) else {
                return Ok(());
            };
            let failure = conversation.or_failure(Err(error));
            conversation.announce(origin, failure).await
        }
        .boxed()
    }

    /// The System Two question for `text` from `area` with the local time of the house.
    ///
    /// # Errors
    ///
    /// The HA configuration or its time zone is not known.
    fn question(&self, text: &str, area: Option<&AreaId>) -> anyhow::Result<Question> {
        use anyhow::Context as _;
        let cache = self.queues.cache.borrow();
        let config = cache.config().context("no HA configuration")?;
        let now = self.two.clock.now().in_tz(&config.time_zone)?.datetime();
        let location = &config.location_name;
        let domains = self.read_domains();
        Ok(decide::question(
            text, area, location, now, &cache, &domains,
        ))
    }

    /// The domain of each service of `read_services`.
    fn read_domains(&self) -> Vec<&str> {
        let services = self.two.read_services.iter();
        services
            .filter_map(|service| Some(service.split_once('.')?.0))
            .collect()
    }

    /// The sentences of the System Two answer to `text` from `area` in `thread`. With a request,
    /// announces each sentence on its satellite as it arrives instead. Makes each call before the
    /// next step and sends back its result. Ends before a call when the request is no longer the
    /// newest of its satellite.
    ///
    /// # Errors
    ///
    /// The HA configuration or its time zone is not known, the answer fails, no step comes
    /// within the timeout, or an announce or a question fails.
    async fn answer(
        &self,
        text: &str,
        area: Option<&AreaId>,
        thread: &Thread,
    ) -> anyhow::Result<Vec<String>> {
        use anyhow::Context as _;
        use futures::StreamExt;
        let question = Question {
            answers: thread.answers.clone(),
            address: thread.address.clone(),
            ..self.question(text, area)?
        };
        let mut steps = self.two.reasoner.answer(&question);
        let (mut sentences, mut more) = (Vec::new(), true);
        while more {
            let next = tokio::time::timeout(self.two.timeout, steps.next()).await;
            more = match next.context("no step of the answer within the timeout")? {
                Some(step) => self.step(step?, thread, &mut sentences).await?,
                None => false,
            };
        }
        Ok(sentences)
    }

    /// Runs `step` of the System Two answer in `thread`, as `answer` describes. False when the
    /// answer ends.
    ///
    /// # Errors
    ///
    /// An announce or a question fails.
    async fn step(
        &self,
        step: Step,
        thread: &Thread,
        sentences: &mut Vec<String>,
    ) -> anyhow::Result<bool> {
        let request = thread.request.as_ref();
        match step {
            Step::Sentence(sentence) => self.say(sentence, request, sentences).await?,
            Step::Call(call, reply) => {
                return Ok(self.step_call(self.tool(call), reply, request).await);
            }
            Step::States(area, reply) => {
                // The send fails only when the answer has ended, so the result is not needed.
                let _ = reply.send(self.states(&area));
            }
            Step::Plugin(call, reply) => return Ok(self.step_plugin(call, reply, request).await),
            Step::Ask {
                question,
                response_id,
                call_id,
            } => {
                let pending = Pending::Llm {
                    response_id,
                    call_id,
                };
                self.asked(question, pending, thread, sentences).await?;
                return Ok(false);
            }
            Step::Done => return Ok(false),
        }
        Ok(true)
    }

    /// Asks `question` of System Two in `thread` with one more turn of its dialog, which then waits
    /// for `pending`, or gives a `failure` answer at the turn limit. With a request that is still
    /// the newest of its satellite, puts it in the queue of the satellite with a new generation.
    /// Without a request, adds it to `sentences`.
    ///
    /// # Errors
    ///
    /// The `failure` announce fails.
    async fn asked(
        &self,
        question: String,
        pending: Pending,
        thread: &Thread,
        sentences: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        let (now, turns) = (self.two.clock.now(), thread.turns);
        let dialog = Dialog {
            pending,
            turns,
            asked: now,
        };
        let next = dialog::next_turn(dialog, self.queues.dialog.max_turns, now);
        let question = next.is_some().then_some(question);
        let Some(origin) = &thread.request else {
            if let (Some(key), Some(next)) = (thread.key.clone(), next) {
                self.queues.put(key, next, thread.first, None);
            }
            sentences.push(question.unwrap_or_else(|| self.pick("failure")));
            return Ok(());
        };
        let (satellite, generation) = (&origin.satellite, origin.generation);
        match self
            .queues
            .reopen(satellite, generation, next, thread.first)
        {
            Some(generation) => self.ask_or_fail(origin, generation, question).await,
            None => Ok(()),
        }
    }

    /// Asks `question` on the satellite of `origin` in its queue with `generation`, or announces a
    /// `failure` answer without `question` or when the question fails.
    ///
    /// # Errors
    ///
    /// The `failure` announce fails.
    async fn ask_or_fail(
        &self,
        origin: &Origin,
        generation: u64,
        question: Option<String>,
    ) -> anyhow::Result<()> {
        let origin = &Origin {
            generation,
            ..origin.clone()
        };
        let Some(question) = question else {
            return self.announce(origin, self.failure()).await;
        };
        let speak = self.queues.home.ask(&origin.satellite, &question);
        let asked = self.queued(origin, unpooled(question.clone()), speak).await;
        let Err(error) = asked else {
            return Ok(());
        };
        self.announce(origin, self.or_failure(Err(error))).await
    }

    /// Announces `spoken` on the satellite of `origin` as `Queues::announce` describes.
    ///
    /// # Errors
    ///
    /// The announce fails.
    async fn announce(&self, origin: &Origin, spoken: Spoken) -> anyhow::Result<()> {
        let speak = self.queues.home.announce(&origin.satellite, &spoken.text);
        self.queued(origin, spoken.clone(), speak).await
    }

    /// Runs `speak`, which speaks `spoken` on the satellite of `origin`, as `Queues::queued` does
    /// with the generation of `origin`. After it speaks, adds `spoken` to the record of `origin`.
    ///
    /// # Errors
    ///
    /// `speak` fails.
    async fn queued(
        &self,
        origin: &Origin,
        spoken: Spoken,
        speak: BoxFuture<'_, anyhow::Result<()>>,
    ) -> anyhow::Result<()> {
        let (writer, id, text) = (self.recorder.writer.clone(), origin.id, spoken.text.clone());
        let logged = async move {
            speak.await?;
            // A send fails only after the writer ended, at shutdown.
            let _ = writer.send(Write::Update(id, crate::ports::Change::Response(spoken)));
            Ok(())
        };
        let (satellite, generation) = (&origin.satellite, origin.generation);
        self.queues
            .queued(satellite, generation, &text, logged.boxed())
            .await
    }

    /// Announces `sentence` on the satellite of `request`, or adds it to `sentences` with no
    /// `request`.
    ///
    /// # Errors
    ///
    /// The announce fails.
    async fn say(
        &self,
        sentence: String,
        request: Option<&Origin>,
        sentences: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        let Some(origin) = request else {
            sentences.push(sentence);
            return Ok(());
        };
        self.announce(origin, unpooled(sentence)).await
    }

    /// Runs the call `made` and sends its result on `reply` while `request` is the newest of its
    /// satellite, or with no `request`. False when it is not.
    async fn step_call(
        &self,
        made: impl Future<Output = anyhow::Result<Option<Value>>>,
        reply: oneshot::Sender<anyhow::Result<Option<Value>>>,
        request: Option<&Origin>,
    ) -> bool {
        let current = request
            .is_none_or(|origin| self.queues.is_current(&origin.satellite, origin.generation));
        if current {
            // The send fails only when the answer has ended, so the result is not needed.
            let _ = reply.send(made.await);
        }
        current
    }

    /// Runs the plugin step `call` and sends its result on `reply`: `play_on_tv` as a call of
    /// `request` (`step_call`), else a fetch of the registry. False when the play does not run.
    async fn step_plugin(
        &self,
        call: PluginCall,
        reply: oneshot::Sender<anyhow::Result<Option<Value>>>,
        request: Option<&Origin>,
    ) -> bool {
        if call.plugin == PLAY_TOOL {
            return self
                .step_call(self.play(call.arguments), reply, request)
                .await;
        }
        // The send fails only when the answer has ended, so the result is not needed.
        let _ = reply.send(self.plugin(&call).await.map(Some));
        true
    }

    /// Plays the `title` of the `play_on_tv` `arguments` as a clear `tv_show` request with that
    /// show: `{ playing: <name> }`, or `"not_in_library"` with no call when no title matches.
    ///
    /// # Errors
    ///
    /// No title argument or show intent, another decision, or a failed play.
    async fn play(&self, arguments: Map<String, Value>) -> anyhow::Result<Option<Value>> {
        use anyhow::Context as _;

        let spoken = arguments
            .get("title")
            .and_then(Value::as_str)
            .context("no title")?;
        let (prediction, area) = self.shown(spoken).context("no show intent")?;
        let request = Request {
            transcript: spoken.to_owned(),
            area,
            now: self.two.clock.now(),
            address: None,
        };
        let Decision::Reply { reply, call } = self.decide(&prediction, &request) else {
            anyhow::bail!("no play of {spoken:?}");
        };
        let Some(call) = call else {
            return Ok(Some(Value::from("not_in_library")));
        };
        let kind = self.title_kind(&reply.pool).context("no title kind")?;
        let name = call.data.get(&kind).cloned();
        self.watch(call, &kind).await?;
        Ok(Some(serde_json::json!({ "playing": name })))
    }

    /// The prediction of the first intent with show titles, with the probability 1 and the show
    /// `spoken`, and the area of the `entity` of that intent in the hot cache.
    fn shown(&self, spoken: &str) -> Option<(Prediction, Option<AreaId>)> {
        let catalog = self.catalog.load();
        let mut intents = catalog.intents.iter();
        let intent = intents.find(|intent| intent.title.as_deref() == Some("show"))?;
        let cache = self.queues.cache.borrow();
        let entity = intent.entity.as_deref().unwrap_or_default();
        let area = cache.area_of_entity(entity).cloned();
        let slots = vec![Slot {
            name: "show".to_owned(),
            value: spoken.to_owned(),
        }];
        let ranked = vec![(intent.name.clone(), 1.0)];
        Some((Prediction { ranked, slots }, area))
    }

    /// The `title` of the intent of the pool `pool`.
    fn title_kind(&self, pool: &str) -> Option<String> {
        let catalog = self.catalog.load();
        let mut intents = catalog.intents.iter();
        intents.find(|intent| intent.name == pool)?.title.clone()
    }

    /// The response data of the System Two `call`, with `return_response` when `read_services`
    /// has its service.
    ///
    /// # Errors
    ///
    /// "not permitted" when `allowed_domains` lacks the domain of the service or of a target, the
    /// hot cache lacks a target, or the data has a target key. Else the call fails.
    async fn tool(&self, mut call: ServiceCall) -> anyhow::Result<Option<Value>> {
        let allowed = |domain: &str| self.two.allowed_domains.iter().any(|name| name == domain);
        // HA adds the targets of these data keys to the call, so they would skip the checks.
        let keys = ["entity_id", "device_id", "area_id", "floor_id", "label_id"];
        let untargeted = !keys.iter().any(|&key| call.data.contains_key(key));
        let permitted = untargeted && allowed(&call.domain) && {
            let cache = self.queues.cache.borrow();
            let known = |entity: &String| {
                let domain = entity.split('.').next().unwrap_or_default();
                allowed(domain) && cache.state(entity).is_some()
            };
            call.target.iter().all(known)
        };
        anyhow::ensure!(permitted, "not permitted");
        let service = format!("{}.{}", call.domain, call.service);
        call.return_response = self.two.read_services.contains(&service);
        self.queues.home.call(call).await
    }

    /// The JSON list of the name, the entity ID and the state of each entity of the area `name`
    /// in the hot cache.
    ///
    /// # Errors
    ///
    /// "unknown area" when the hot cache has no area with the name or alias `name`.
    fn states(&self, name: &str) -> anyhow::Result<Option<Value>> {
        use anyhow::Context as _;
        let cache = self.queues.cache.borrow();
        let found = decide::area_states(name, &cache).context("unknown area")?;
        let states = found.into_iter().map(|item| {
            serde_json::json!({"name": item.name, "entity_id": item.entity_id, "state": item.state})
        });
        Ok(Some(Value::Array(states.collect())))
    }

    /// The result of the plugin `call` in the house of the HA configuration of the hot cache.
    ///
    /// # Errors
    ///
    /// The HA configuration is not known, or the registry fails.
    async fn plugin(&self, call: &PluginCall) -> anyhow::Result<Value> {
        self.two.plugins.fetch(call, &self.home()?).await
    }

    /// The HA configuration of the hot cache.
    ///
    /// # Errors
    ///
    /// The HA configuration is not known.
    fn home(&self) -> anyhow::Result<HomeConfig> {
        use anyhow::Context as _;
        let home = self.queues.cache.borrow().config().cloned();
        home.context("no HA configuration")
    }

    /// The prefetched answers and the areas of the requests of the prefetch intents.
    #[must_use]
    pub fn answers(&self) -> Arc<Answers> {
        Arc::clone(&self.two.answers)
    }

    /// The title list of the media library, which the title refresh replaces.
    #[must_use]
    pub fn titles(&self) -> Arc<ArcSwap<Vec<Title>>> {
        Arc::clone(&self.titles)
    }

    /// Makes `library` the media library of the episode lookups, when none is set.
    pub fn set_library(&self, library: Arc<dyn MediaLibrary>) {
        self.library.get_or_init(|| library);
    }

    /// The plugin call of the fetch intent `intent` with its `data` for `area` and no slots, and a
    /// response of its pool for `area` with a new result of the call as `response`.
    ///
    /// # Errors
    ///
    /// A data value needs a slot, the intent has no plugin, or the fetch or the render fails.
    pub async fn fetch_reply(
        &self,
        intent: &Intent,
        area: Option<&AreaId>,
    ) -> anyhow::Result<(PluginCall, String)> {
        use anyhow::Context as _;
        let mut context = decide::context(Map::new(), area, &self.queues.cache.borrow());
        let arguments = decide::data(intent, &context).context("a data value needs a slot")?;
        let plugin = intent.plugin.clone().context("no plugin")?;
        let call = PluginCall { plugin, arguments };
        let response = self.two.plugins.refresh(&call, &self.home()?).await?;
        context.insert("response".to_owned(), response);
        let text = responses::render(&self.pick(&intent.name), &context)?;
        Ok((call, text))
    }

    /// The text of the System Two answer to the prefetch question `text` from `area`, or `None` at a call of
    /// a service that `prefetch_services` lacks, which does not run.
    ///
    /// # Errors
    ///
    /// The HA configuration or its time zone is not known, the answer fails, asks a question or
    /// ends without `Done`, or no step comes within the timeout.
    pub async fn prefetch(
        &self,
        text: &str,
        area: Option<&AreaId>,
    ) -> anyhow::Result<Option<String>> {
        use anyhow::Context as _;
        use futures::StreamExt;
        let mut steps = self.two.reasoner.answer(&self.question(text, area)?);
        let mut sentences = Vec::new();
        loop {
            let next = tokio::time::timeout(self.two.timeout, steps.next()).await;
            let step = next.context("no step of the answer within the timeout")?;
            let step = step.context("the answer ends without Done")??;
            if let ControlFlow::Break(answer) = self.prefetch_step(step, &mut sentences).await? {
                return Ok(answer);
            }
        }
    }

    /// Runs `step` of a prefetch answer as `prefetch` describes. A plugin call refreshes its
    /// result. Breaks at `Done` with the text of `sentences`, or with `None` at a call of a
    /// service that `prefetch_services` lacks.
    ///
    /// # Errors
    ///
    /// The answer asks a question.
    async fn prefetch_step(
        &self,
        step: Step,
        sentences: &mut Vec<String>,
    ) -> anyhow::Result<ControlFlow<Option<String>>> {
        // The sends fail only when the answer has ended, so their results are not needed.
        match step {
            Step::Sentence(sentence) => sentences.push(sentence),
            Step::Call(call, reply) => {
                if !self.prefetch_call(call, reply).await {
                    return Ok(ControlFlow::Break(None));
                }
            }
            Step::States(area, reply) => {
                let _ = reply.send(self.states(&area));
            }
            Step::Plugin(call, reply) => {
                let refreshed = async { self.two.plugins.refresh(&call, &self.home()?).await };
                let _ = reply.send(refreshed.await.map(Some));
            }
            Step::Ask { .. } => anyhow::bail!("the prefetch answer asks a question"),
            Step::Done => return Ok(ControlFlow::Break(Some(sentences.join(" ")))),
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Makes `call` and sends its result on `reply` when `prefetch_services` has its service.
    /// False when it does not.
    async fn prefetch_call(
        &self,
        call: ServiceCall,
        reply: oneshot::Sender<anyhow::Result<Option<Value>>>,
    ) -> bool {
        let service = format!("{}.{}", call.domain, call.service);
        let allowed = self.two.prefetch_services.contains(&service);
        if allowed {
            // The send fails only when the answer has ended, so the result is not needed.
            let _ = reply.send(self.tool(call).await);
        }
        allowed
    }

    /// An answer of the pool `pool` rendered with the result of the plugin `call` as `response`.
    ///
    /// # Errors
    ///
    /// The plugin or the render fails.
    async fn fetched(&self, call: &PluginCall, pool: &str) -> anyhow::Result<Spoken> {
        let response = self.plugin(call).await?;
        let Chosen { text, pool, .. } = self.chosen(pool);
        let context = Map::from_iter([("response".to_owned(), response)]);
        let rendered = responses::render(&text, &context)?;
        Ok(Spoken {
            text: rendered,
            pool,
            template: text,
        })
    }

    /// `answer`, or a `failure` answer when it is an error. Logs the error.
    fn or_failure(&self, answer: anyhow::Result<Spoken>) -> Spoken {
        answer.unwrap_or_else(|error| {
            tracing::warn!("the answer failed: {error:#}");
            self.failure()
        })
    }

    /// A `failure` answer. Records its use.
    fn failure(&self) -> Spoken {
        self.spoken(self.chosen("failure"))
    }

    /// `chosen` with the template of its response in the current pools.
    fn spoken(&self, chosen: Chosen) -> Spoken {
        let pools = self.pools.load();
        let found = pools
            .get(&chosen.pool)
            .and_then(|pool| pool.responses.get(chosen.index));
        let template = found.map(|response| response.text.clone());
        Spoken {
            text: chosen.text,
            pool: chosen.pool,
            template: template.unwrap_or_default(),
        }
    }

    /// The text of an answer that `responses::select` picks from the current pool `pool`.
    /// Records its use.
    fn pick(&self, pool: &str) -> String {
        self.chosen(pool).text
    }

    /// The answer that `responses::select` picks from the current pool `pool`. Records its use.
    fn chosen(&self, pool: &str) -> Chosen {
        let chosen = self.selected(pool);
        self.backfill.record_use(chosen.pool.clone(), chosen.index);
        chosen
    }

    /// The answer that `responses::select` picks from the current pool `pool`, with no use record.
    fn selected(&self, pool: &str) -> Chosen {
        let (text, index) = {
            let pools = self.pools.load();
            let found = pools.get(pool).expect("valid pools have each answer pool");
            let mut rng = self.rng.lock().expect("no lock holder panics");
            let index = responses::select(found, &mut rng, None);
            (found.responses[index].text.clone(), index)
        };
        let pool = pool.to_owned();
        Chosen { text, pool, index }
    }
}

/// The reply with the stored answer `text`.
fn stored_reply(text: String) -> Decision {
    let reply = Chosen {
        text,
        pool: String::new(),
        index: 0,
    };
    Decision::Reply { reply, call: None }
}

/// Where a System Two answer goes, and the dialog that it continues.
#[derive(Default)]
struct Thread {
    /// The satellite, the generation and the record of the request, or `None` without a
    /// satellite.
    request: Option<Origin>,
    /// The key of the dialog that a question opens without a satellite.
    key: Option<Key>,
    /// The ID of the first interaction of the dialog.
    first: Option<u64>,
    /// The questions of the dialog so far.
    turns: u32,
    /// The `ask_user` call that the request answers.
    answers: Option<AskCall>,
    /// The form of address of the speaker.
    address: Option<String>,
}

/// A request as `handle` hears it, before its decision.
struct Heard {
    /// The interaction ID.
    id: u64,
    /// The time of the request.
    time: Timestamp,
    /// The satellite entity, or `None` for a typed request.
    satellite: Option<String>,
    /// The transcript.
    transcript: String,
    /// Segment A of the model input.
    model_context: String,
    /// The System One model at the time of the request. It predicts, and the record names its run.
    model: Arc<RunClassifier>,
    /// The utterance of a voice request, with the task of its voice embedding.
    utterance: Option<Committed>,
    /// The ID of the first interaction of the dialog, for a dialog answer.
    link: Option<u64>,
    /// The form of address of the speaker.
    address: Option<String>,
    /// The satellite of the request with its generation, or `None` for a typed request.
    origin: Option<Origin>,
    /// True when Jarvis did something on the satellite before the request (`Queues::busy`).
    busy: bool,
}

/// How `route` continues a request to its decision.
#[derive(Clone, Copy, PartialEq)]
enum Turn {
    /// A new request.
    New,
    /// The answer that fills a dialog.
    Answer,
    /// A bare "stop" that pauses the music. Only a `Reply` decision continues.
    Stop,
}

impl Heard {
    /// The ID of the first interaction of the dialog of the request, or of the request itself.
    fn first(&self) -> u64 {
        self.link.unwrap_or(self.id)
    }

    /// The thread of a System Two answer with no satellite. Its question opens a dialog for `key`
    /// and links its answers to the first interaction.
    fn thread(&self, key: Option<Key>) -> Thread {
        Thread {
            key,
            first: Some(self.first()),
            address: self.address.clone(),
            ..Thread::default()
        }
    }
}

/// The satellite of a request, the generation of the request on it and the ID of its record.
#[derive(Clone)]
struct Origin {
    /// The satellite entity.
    satellite: String,
    /// The generation of the request on the satellite.
    generation: u64,
    /// The interaction ID.
    id: u64,
}

/// The speaker identification of a voice request with its voice embedding.
struct Identified {
    /// The voice embedding.
    embedding: Vec<f32>,
    /// The signals with the voice similarities.
    signals: Signals,
    /// The speaker by rules 1 to 4, or `None` when no speaker is identified.
    found: Option<Speaker>,
    /// The voiced time of the utterance in ms.
    voiced_ms: u64,
}

/// The satellite entity and the device of a request.
type Origins = (Option<String>, Option<String>);

/// The reply to a dialog answer that ends the routing, with its prediction and the parts of its
/// record, or `None` for a cancel, which is not logged.
type Answered = (Handled, Option<(Prediction, Decided)>);

/// The reply `response` with `after`, and the record of an answer with `prediction` and a
/// decision of kind `route` with no service call and `response`.
fn said(prediction: Prediction, route: Route, response: Spoken, after: Option<Work>) -> Answered {
    let text = response.text.clone();
    let decided = Decided {
        route,
        call: None,
        response,
    };
    (Handled { text, after }, Some((prediction, decided)))
}

/// The pool and the template context of the question again of a dialog that waits for `pending`:
/// `ask_duration` for the duration, `ask_timer` with each choice as the `timer` of an item of
/// `timers` for the timer, else `ask_area`.
fn asked_again(pending: &Pending) -> (&'static str, Map<String, Value>) {
    let mut context = Map::new();
    match pending {
        Pending::Slot { missing, .. } if missing == "duration" => ("ask_duration", context),
        Pending::Slot {
            missing, choices, ..
        } if missing == "timer" => {
            let timers = choices.iter().map(|choice| {
                let mut item = Map::new();
                item.insert("timer".to_owned(), Value::from(choice.as_str()));
                Value::from(item)
            });
            context.insert("timers".to_owned(), Value::from_iter(timers));
            ("ask_timer", context)
        }
        _ => ("ask_area", context),
    }
}

/// The parts of the record of a request that its decision gives.
struct Decided {
    /// The kind of the decision.
    route: Route,
    /// The service call of the decision.
    call: Option<ServiceCall>,
    /// The response that `handle` gives.
    response: Spoken,
}

impl Speakers {
    /// Awaits the embedding of `committed`, and identifies the speaker of a request from the
    /// satellite and the device of `origin` in `cache` with the voice similarities.
    ///
    /// # Errors
    ///
    /// The embedding or the voice similarities failed.
    async fn identified(
        &self,
        cache: &watch::Receiver<StateCache>,
        origin: Origins,
        committed: &mut Committed,
    ) -> anyhow::Result<Identified> {
        let embedding = (&mut committed.embedding).await??;
        let similarities = self.voices.similarities(&embedding).await?;
        let signals = self.signals(&cache.borrow(), origin, Some(&similarities));
        let found = self.identify(&signals);
        Ok(Identified {
            embedding,
            signals,
            found,
            voiced_ms: committed.voiced_ms,
        })
    }

    /// The signals in `cache` of a request from the satellite and the device of `origin`, with
    /// the voice `similarities`, or none without an embedding.
    fn signals(
        &self,
        cache: &StateCache,
        (satellite, device): Origins,
        similarities: Option<&BTreeMap<String, f32>>,
    ) -> Signals {
        let area = device
            .as_deref()
            .and_then(|device| cache.area_of_device(device));
        let entry = self.satellites.iter();
        let mut entry = entry.filter(|entry| satellite.as_deref() == Some(&*entry.satellite.0));
        let presence = entry.next().map(|entry| entry.presence.clone());
        let device = device.as_deref().unwrap_or_default();
        speaker::signals(cache, device, area, &self.people, presence, similarities)
    }

    /// The speaker of `signals` by rules 2 to 4.
    fn identify(&self, signals: &Signals) -> Option<Speaker> {
        let config = &self.config;
        let (threshold, margin) = (config.threshold, config.margin);
        speaker::identify(signals, threshold, margin, config.enroll_threshold)
    }

    /// The person of `found` when rule 5 enrolls a voice of `voiced_ms` with `signals`.
    fn enrollee(&self, signals: &Signals, found: Speaker, voiced_ms: u64) -> Option<EntityId> {
        let config = &self.config;
        let samples = self.voices.sample_count(&found.person);
        let enrolls = speaker::enrolls(
            signals,
            &found,
            voiced_ms,
            samples,
            config.min_enroll_ms,
            config.min_profile,
            config.voice_threshold,
        );
        enrolls.then_some(found.person)
    }
}

/// The `Speaker` log change of the identified speaker `found` with `embedding`.
fn speaker_change(found: Option<&Speaker>, embedding: &[f32]) -> crate::ports::Change {
    crate::ports::Change::Speaker {
        speaker: found.map(|found| found.person.clone()),
        source: found.map(|found| found.source),
        embedding: Some(embedding.to_vec()),
    }
}

/// The milliseconds from `voice_end` to `end`, or `None` without a voice end.
fn latency_ms(voice_end: Option<Timestamp>, end: Timestamp) -> Option<u64> {
    u64::try_from(end.duration_since(voice_end?).as_millis()).ok()
}

/// The top label of `prediction` and the sorted targets of `call`.
fn action(prediction: &Prediction, call: Option<&ServiceCall>) -> Action {
    let top = prediction.ranked.first();
    let mut targets = call.map(|call| call.target.clone()).unwrap_or_default();
    targets.sort();
    Action {
        intent: top.map(|(label, _)| label.clone()).unwrap_or_default(),
        targets,
    }
}

/// Each of `slots` with the byte offsets of the first match of its value in `normalized`. A slot
/// without a match is left out.
fn tagged(slots: &[Slot], normalized: &str) -> Vec<Tagged> {
    let tag = |slot: &Slot| {
        let start = normalized.find(&slot.value)?;
        Some(Tagged {
            name: slot.name.clone(),
            value: slot.value.clone(),
            start,
            end: start + slot.value.len(),
        })
    };
    slots.iter().filter_map(tag).collect()
}

/// The System Two text `text`, which has no pool and no template.
fn unpooled(text: String) -> Spoken {
    Spoken {
        text,
        pool: String::new(),
        template: String::new(),
    }
}

/// Changes the top label `resume` of `prediction` to the intent that `select::resumed` gives in
/// `area`.
fn resume(
    prediction: &mut Prediction,
    area: Option<&AreaId>,
    catalog: &Catalog,
    cache: &StateCache,
) {
    if let (Some((label, _)), Some(area)) = (prediction.ranked.first_mut(), area)
        && label == "resume"
        && let Some(name) = select::resumed(catalog, area, cache)
    {
        *label = name;
    }
}

/// The `title` of the top intent of `prediction` in `catalog`, and the value of the slot that it
/// names.
fn title_slot<'a>(prediction: &'a Prediction, catalog: &'a Catalog) -> Option<(&'a str, &'a str)> {
    let (label, _) = prediction.ranked.first()?;
    let intent = catalog
        .intents
        .iter()
        .find(|intent| &intent.name == label)?;
    let kind = intent.title.as_deref()?;
    let slot = prediction.slots.iter().find(|slot| slot.name == kind)?;
    Some((kind, slot.value.as_str()))
}

/// The normalized `text` with no spaces.
fn compact(text: &str) -> String {
    intent::normalize(text).replace(' ', "")
}

/// The title of `titles` whose compact name `fill` gives for the compact `spoken` with
/// `similarity`, with the titles of `kind` first. `None` when no title matches.
fn matched<'titles>(
    spoken: &str,
    kind: &str,
    titles: &'titles [Title],
    similarity: f64,
) -> Option<&'titles Title> {
    let (own, other): (Vec<&Title>, Vec<&Title>) =
        titles.iter().partition(|title| title.kind == kind);
    let named = own
        .into_iter()
        .chain(other)
        .map(|title| (compact(&title.name), title));
    let (choices, ordered): (Vec<String>, Vec<&Title>) =
        named.filter(|(choice, _)| !choice.is_empty()).unzip();
    let found = dialog::fill(&compact(spoken), &choices, similarity)?;
    let index = choices.iter().position(|choice| *choice == found)?;
    ordered.get(index).copied()
}

/// `prediction` with the slot `kind` replaced by a slot of the kind of `found` with its name, and
/// with the first intent of `catalog` of that kind as its top label when the kinds differ. `None`
/// when no intent has that kind.
fn retitled(
    prediction: &Prediction,
    kind: &str,
    found: &Title,
    catalog: &Catalog,
) -> Option<Prediction> {
    let mut retitled = prediction.clone();
    if found.kind != kind {
        let mut intents = catalog.intents.iter();
        let intent = intents.find(|intent| intent.title.as_ref() == Some(&found.kind))?;
        if let Some((label, _)) = retitled.ranked.first_mut() {
            label.clone_from(&intent.name);
        }
    }
    retitled.slots.retain(|slot| slot.name != kind);
    retitled.slots.push(Slot {
        name: found.kind.clone(),
        value: found.name.clone(),
    });
    Some(retitled)
}

/// The call of `domain.service` on `target` with `data`.
fn played_call(domain: &str, service: &str, target: &str, data: Map<String, Value>) -> ServiceCall {
    ServiceCall {
        domain: domain.to_owned(),
        service: service.to_owned(),
        target: vec![target.to_owned()],
        data,
        return_response: false,
    }
}

/// The call that presses Select on the remote of the media player `target`: the remote with the
/// object ID of `target`, or an error when `target` has none.
fn select(target: &str) -> anyhow::Result<ServiceCall> {
    use anyhow::Context as _;

    let (_, object) = target.split_once('.').context("no object ID")?;
    let data = data_of(&[("command", "select")]);
    let remote = format!("remote.{object}");
    Ok(played_call("remote", "send_command", &remote, data))
}

/// The service data with the string values of `entries`.
fn data_of(entries: &[(&str, &str)]) -> Map<String, Value> {
    let entries = entries.iter();
    let data = entries.map(|(key, value)| ((*key).to_owned(), Value::from(*value)));
    data.collect()
}

/// The items to play for the match `found` in `results`: the first track of an artist match,
/// if any, and then the match.
fn items(results: &SearchResults, found: &MediaItem) -> Vec<MediaItem> {
    let artist = found.media_type == "artist";
    let track = artist.then(|| decide::first_track(results, &found.name));
    let items = track.flatten().into_iter().chain([found]);
    items.cloned().collect()
}

/// `call` for each of `items`, with its `uri` and `media_type`, and `enqueue = "add"` after the
/// first, after the `shuffled` call of `items`. `call` when `items` is empty.
fn plays(call: ServiceCall, items: Vec<MediaItem>) -> Vec<ServiceCall> {
    if items.is_empty() {
        return vec![call];
    }
    let shuffled = shuffled(&call, &items);
    let played = items.into_iter().enumerate().map(|(index, item)| {
        let mut played = call.clone();
        played.data.insert("media_id".to_owned(), item.uri.into());
        played
            .data
            .insert("media_type".to_owned(), item.media_type.into());
        if index > 0 {
            played.data.insert("enqueue".to_owned(), "add".into());
        }
        played
    });
    shuffled.into_iter().chain(played).collect()
}

/// The `media_player.shuffle_set` call on the target of `call` before the play of `items`: on for
/// one playlist, off for one album, else none. The queue keeps the setting for the next play.
fn shuffled(call: &ServiceCall, items: &[MediaItem]) -> Option<ServiceCall> {
    let shuffle = match items {
        [item] if item.media_type == "playlist" => true,
        [item] if item.media_type == "album" => false,
        _ => return None,
    };
    Some(ServiceCall {
        domain: "media_player".to_owned(),
        service: "shuffle_set".to_owned(),
        target: call.target.clone(),
        data: [("shuffle".to_owned(), Value::Bool(shuffle))]
            .into_iter()
            .collect(),
        return_response: false,
    })
}

/// The announce queue of one satellite.
#[derive(Default)]
struct Queue {
    /// The turn to announce. Its waiters are the items of the queue, in order.
    turn: tokio::sync::Mutex<()>,
}

/// The announce queue of each satellite, the open dialog of each key and the dialog rules.
pub struct Queues {
    /// The house.
    home: Arc<dyn Home>,
    /// The hot cache.
    cache: watch::Receiver<StateCache>,
    /// The wait after the satellite becomes idle.
    margin: Duration,
    /// The deadline for the satellite to become idle.
    idle_wait: Duration,
    /// The queue of each satellite entity.
    satellites: Mutex<BTreeMap<String, Arc<Queue>>>,
    /// The open dialogs.
    dialogs: Mutex<Dialogs>,
    /// The ID of the first interaction of the open dialog of each key.
    links: Mutex<BTreeMap<Key, u64>>,
    /// The turn limit, the timeout, the choice similarity and the cancel phrases of a dialog.
    dialog: DialogConfig,
    /// The count of the live work of each satellite and generation.
    live: Arc<Mutex<BTreeMap<(String, u64), usize>>>,
    /// The time of the last speech of each satellite.
    spoke: Mutex<BTreeMap<String, tokio::time::Instant>>,
}

/// One live work of a satellite with a generation, counted from its creation to its drop.
#[must_use]
struct LiveWork {
    /// The counts of the queues.
    live: Arc<Mutex<BTreeMap<(String, u64), usize>>>,
    /// The satellite and the generation of the work.
    key: (String, u64),
}

impl Drop for LiveWork {
    fn drop(&mut self) {
        let mut live = self.live.lock().expect("no lock holder panics");
        if let Some(count) = live.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                live.remove(&self.key);
            }
        }
    }
}

impl Queues {
    /// Queues that announce on `home` `margin` after `cache` shows the satellite idle, and drop
    /// an item when the satellite is not idle within `idle_wait`. Their dialogs follow `dialog`.
    #[must_use]
    pub fn new(
        home: Arc<dyn Home>,
        cache: watch::Receiver<StateCache>,
        margin: Duration,
        idle_wait: Duration,
        dialog: DialogConfig,
    ) -> Self {
        Self {
            home,
            cache,
            margin,
            idle_wait,
            satellites: Mutex::default(),
            dialogs: Mutex::default(),
            links: Mutex::default(),
            dialog,
            live: Arc::default(),
            spoke: Mutex::default(),
        }
    }

    /// Removes and returns the ID of the first interaction of the dialog of `key`. The caller
    /// holds the dialog lock.
    fn take_link(&self, key: &Key) -> Option<u64> {
        let mut links = self.links.lock().expect("no lock holder panics");
        links.remove(key)
    }

    /// Makes the interaction `first` the first of the dialog that opens on `key`. The caller holds
    /// the dialog lock.
    fn set_link(&self, key: Key, first: u64) {
        let mut links = self.links.lock().expect("no lock holder panics");
        links.insert(key, first);
    }

    /// Opens `dialog` on `key`, with the interaction `first`, when it is set, as its first. Opens
    /// none when `generation` is set and is no longer the generation of `key`.
    fn put(&self, key: Key, dialog: Dialog, first: Option<u64>, generation: Option<u64>) {
        let mut dialogs = self.dialogs();
        if generation.is_some_and(|generation| dialogs.generation(&key) != generation) {
            return;
        }
        if let Some(first) = first {
            self.set_link(key.clone(), first);
        }
        dialogs.dialogs.insert(key, dialog);
    }

    /// The queue of `satellite`.
    fn queue(&self, satellite: &str) -> Arc<Queue> {
        let mut satellites = self.satellites.lock().expect("no lock holder panics");
        Arc::clone(satellites.entry(satellite.to_owned()).or_default())
    }

    /// The open dialogs.
    pub(crate) fn dialogs(&self) -> MutexGuard<'_, Dialogs> {
        self.dialogs.lock().expect("no lock holder panics")
    }

    /// Opens a dialog on `key` that waits for `pending`, asked at `now`.
    pub fn open(&self, key: Key, pending: Pending, now: Timestamp) {
        self.dialogs().open(key, pending, now);
    }

    /// True when `text` is a cancel phrase and a dialog is open at `now`, or when `text` fills an
    /// open `Slot` dialog. An answer to System Two is free text, so it fills nothing here.
    pub fn is_answer(&self, text: &str, now: Timestamp) -> bool {
        let (mut dialogs, rules) = (self.dialogs().clone(), &self.dialog);
        let keys: Vec<Key> = dialogs.dialogs.keys().cloned().collect();
        let open: Vec<Dialog> = keys
            .iter()
            .filter_map(|key| dialogs.take(key, now, rules.timeout_s))
            .collect();
        // As in `filled`, a `Slot` dialog with no choices takes no answer.
        let fills = |dialog: &Dialog| match &dialog.pending {
            Pending::Slot { choices, .. } if !choices.is_empty() => {
                dialog::fill(text, choices, rules.choice_similarity).is_some()
            }
            _ => false,
        };
        (!open.is_empty() && dialog::is_cancel(text, &rules.cancel)) || open.iter().any(fills)
    }

    /// True when live work with the current generation of `satellite` exists, or when the
    /// satellite spoke less than `SPOKE_WITHIN` ago.
    ///
    /// # Panics
    ///
    /// Never: no lock holder panics.
    #[must_use]
    pub fn busy(&self, satellite: &str) -> bool {
        let key = (satellite.to_owned(), self.generation(satellite));
        let working = self
            .live
            .lock()
            .expect("no lock holder panics")
            .contains_key(&key);
        let spoke = self.spoke.lock().expect("no lock holder panics");
        let last = spoke.get(satellite);
        working || last.is_some_and(|time| time.elapsed() < SPOKE_WITHIN)
    }

    /// Live work on `satellite` with `generation` until its drop.
    fn work(&self, satellite: &str, generation: u64) -> LiveWork {
        let key = (satellite.to_owned(), generation);
        let mut live = self.live.lock().expect("no lock holder panics");
        *live.entry(key.clone()).or_default() += 1;
        LiveWork {
            live: Arc::clone(&self.live),
            key,
        }
    }

    /// Makes now the time of the last speech of `satellite` when the reply `handled` on it has
    /// text.
    fn replied(&self, satellite: Option<&str>, handled: &Handled) {
        if let Some(satellite) = satellite.filter(|_| !handled.text.is_empty()) {
            self.spoke(satellite);
        }
    }

    /// Makes now the time of the last speech of `satellite`.
    fn spoke(&self, satellite: &str) {
        let mut spoke = self.spoke.lock().expect("no lock holder panics");
        spoke.insert(satellite.to_owned(), tokio::time::Instant::now());
    }

    /// The generation of the dialog key of `satellite`.
    fn generation(&self, satellite: &str) -> u64 {
        self.dialogs().generation(&Key(satellite.to_owned()))
    }

    /// True when the generation of `satellite` is `generation`.
    fn is_current(&self, satellite: &str, generation: u64) -> bool {
        self.generation(satellite) == generation
    }

    /// Closes the dialog of `satellite`, which increases its generation, and returns the
    /// generation.
    pub fn next_generation(&self, satellite: &str) -> u64 {
        let (mut dialogs, key) = (self.dialogs(), Key(satellite.to_owned()));
        dialogs.close(key.clone());
        dialogs.generation(&key)
    }

    /// When the generation of `satellite` is `generation`, closes its dialog, which increases the
    /// generation, and stores `next` in its place, with the interaction `first` as its first. The
    /// new generation, else `None`.
    fn reopen(
        &self,
        satellite: &str,
        generation: u64,
        next: Option<Dialog>,
        first: Option<u64>,
    ) -> Option<u64> {
        let (mut dialogs, key) = (self.dialogs(), Key(satellite.to_owned()));
        if dialogs.generation(&key) != generation {
            return None;
        }
        dialogs.close(key.clone());
        if let Some(next) = next {
            if let Some(first) = first {
                self.set_link(key.clone(), first);
            }
            dialogs.dialogs.insert(key.clone(), next);
        }
        Some(dialogs.generation(&key))
    }

    /// Announces `text` on `satellite` after the earlier items of its queue, when the satellite
    /// is still idle `margin` after it became idle. Drops it when the satellite is not idle
    /// within `idle_wait`, or when the generation of the satellite is no longer `generation`.
    ///
    /// # Errors
    ///
    /// The announce fails.
    pub async fn announce(
        &self,
        satellite: &str,
        generation: u64,
        text: &str,
    ) -> anyhow::Result<()> {
        let speak = self.home.announce(satellite, text);
        self.queued(satellite, generation, text, speak).await
    }

    /// Runs `speak`, which speaks `text` on `satellite`, as `announce` describes.
    async fn queued(
        &self,
        satellite: &str,
        generation: u64,
        text: &str,
        speak: BoxFuture<'_, anyhow::Result<()>>,
    ) -> anyhow::Result<()> {
        let _work = self.work(satellite, generation);
        let queue = self.queue(satellite);
        let _turn = queue.turn.lock().await;
        if !self.waited(satellite, text).await || !self.is_current(satellite, generation) {
            return Ok(());
        }
        let spoken = speak.await;
        self.spoke(satellite);
        spoken
    }

    /// True when `satellite` is still idle `margin` after it became idle, within `idle_wait`.
    /// Else logs the drop of the announce of `text`.
    async fn waited(&self, satellite: &str, text: &str) -> bool {
        let mut cache = self.cache.clone();
        let idle = |cache: &StateCache| {
            cache
                .state(satellite)
                .is_some_and(|state| state.state == "idle")
        };
        let deadline = tokio::time::Instant::now() + self.idle_wait;
        loop {
            let wait = tokio::time::timeout_at(deadline, cache.wait_for(idle));
            if !matches!(wait.await, Ok(Ok(_))) {
                tracing::warn!("{satellite} is not idle, so the announce of {text:?} is dropped");
                return false;
            }
            tokio::time::sleep(self.margin).await;
            if idle(&cache.borrow()) {
                return true;
            }
        }
    }
}

/// The pools task and the pools that it publishes.
pub struct PoolsTask {
    /// The current pools.
    pub pools: Arc<ArcSwap<Pools>>,
    /// The sender of the changes.
    pub changes: mpsc::Sender<Change>,
    /// The task. It ends when every sender drops.
    pub task: JoinHandle<()>,
}

/// Starts the pools task with the pools `source` merged into the pools of `store`. The task
/// applies each change in order, publishes the result and saves it to `store`.
///
/// # Errors
///
/// `store` cannot load.
pub fn start_pools(source: Pools, store: Arc<dyn Store<Pools>>) -> anyhow::Result<PoolsTask> {
    let saved = store.load()?.unwrap_or_default();
    let pools = Arc::new(ArcSwap::from_pointee(merge(source, &saved)));
    let (changes, receiver) = mpsc::channel::<Change>();
    let published = Arc::clone(&pools);
    // The saves block on file writes, so the task runs on a blocking thread.
    let task = tokio::task::spawn_blocking(move || {
        for change in receiver {
            let next = change(Pools::clone(&published.load()));
            published.store(Arc::new(next));
            // A failed save keeps the last saved file. The next change saves again.
            let _ = store.save(&published.load());
        }
    });
    Ok(PoolsTask {
        pools,
        changes,
        task,
    })
}

/// The pools of `source` with the use count of each response that `saved` has too, then the
/// generated responses of `saved` that `source` does not have.
fn merge(mut source: Pools, saved: &Pools) -> Pools {
    for (name, pool) in &mut source {
        let old = saved
            .get(name)
            .map_or(&[][..], |pool| pool.responses.as_slice());
        for response in &mut pool.responses {
            let same = old.iter().find(|other| other.text == response.text);
            response.uses = same.map_or(0, |other| other.uses);
        }
        let kept = generated(old, &pool.responses);
        pool.responses.extend(kept);
    }
    source
}

/// The generated responses of `saved` whose text no response of `source` has.
fn generated(saved: &[Response], source: &[Response]) -> Vec<Response> {
    let new = |other: &&Response| {
        let same = |response: &Response| response.text == other.text;
        other.generated && !source.iter().any(same)
    };
    saved.iter().filter(new).cloned().collect()
}

/// Tests of dispatch and the pools task.
#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;
    use std::slice;
    use std::thread;
    use std::time::Duration;

    use jiff::Timestamp;
    use quint_connect::Driver;
    use quint_connect::State as ModelState;
    use quint_connect::Step;
    use quint_connect::quint_run;
    use quint_connect::switch;
    use serde::Deserialize;
    use serde_json::json;
    use tokio::runtime::Runtime;
    use tokio::time::Instant;
    use tracing::instrument::WithSubscriber;

    use super::*;
    use crate::app::background;
    use crate::app::speech::Embedding;
    use crate::app::speech::Speech;
    use crate::app::training::FIXTURE;
    use crate::domain::habits::Bucket;
    use crate::domain::habits::DayType;
    use crate::domain::habits::RequestHabits;
    use crate::domain::learn;
    use crate::domain::learn::LearnedKind;
    use crate::domain::learn::LearnedStatus;
    use crate::domain::model::Slot;
    use crate::domain::responses::Pool;
    use crate::domain::speaker::Source;
    use crate::domain::state::Event;
    use crate::domain::state::ServiceCall;
    use crate::domain::state::State;
    use crate::domain::state::TimerEnd;
    use crate::domain::timers::Timers;
    use crate::ports::Classifier;
    use crate::ports::Plugin;
    use crate::testing::fakes;
    use crate::testing::fakes::FakeClassifier;
    use crate::testing::fakes::FakeClipStore;
    use crate::testing::fakes::FakeClock;
    use crate::testing::fakes::FakeHome;
    use crate::testing::fakes::FakeLibrary;
    use crate::testing::fakes::FakeLog;
    use crate::testing::fakes::FakePlugin;
    use crate::testing::fakes::FakeReasoner;
    use crate::testing::fakes::FakeStore;
    use crate::testing::fakes::FakeTimerStore;
    use crate::testing::fakes::FakeTrainer;
    use crate::testing::fakes::FakeTts;
    use crate::testing::fakes::FakeVoiceEmbedder;
    use crate::testing::fakes::FakeVoiceProfiles;
    use crate::testing::fakes::Scripted;
    use crate::testing::fakes::SetClock;
    use crate::testing::fakes::house;
    use crate::testing::fakes::log_dispatch;

    /// The satellite entity of the tests.
    const SATELLITE: &str = "assist_satellite.carson_kitchen";

    /// The `announce.margin_ms` of the tests.
    const MARGIN: Duration = Duration::from_millis(300);

    /// The `announce.idle_wait_s` of the tests. No conformance trace runs this long.
    const IDLE_WAIT: Duration = Duration::from_secs(3600);

    /// The device of the kitchen satellite.
    const KITCHEN: &str = "98f4aacf9c4152ffe32dff212df91521";

    /// The house, the hot cache, the reasoner and the work of a System Two job.
    type Reasoning = (
        Arc<FakeHome>,
        watch::Sender<StateCache>,
        Arc<FakeReasoner>,
        Work,
    );

    /// The `openai.timeout_ms` of the tests.
    const TIMEOUT: Duration = Duration::from_millis(8000);

    /// A backfill on `changes`, `reasoner`, the hot cache of `queues` and `FakeTts`, with the
    /// catalog of `intents.toml` and the `[backfill]` of `jarvis.toml` up to `max_pool` responses.
    fn backfill(
        changes: mpsc::Sender<Change>,
        reasoner: Arc<FakeReasoner>,
        queues: &Queues,
        max_pool: usize,
    ) -> Arc<Backfill> {
        let mut config = crate::Config::parse(include_str!("../../jarvis.toml")).expect("valid");
        config.backfill.max_pool = max_pool;
        let speech = Arc::new(Speech::new(Arc::new(FakeTts::default())));
        let (catalog, cache) = (intents(), queues.cache.clone());
        let backfill = Backfill::new(config.backfill, reasoner, changes, speech, catalog, cache);
        Arc::new(backfill)
    }

    /// The catalog of `intents.toml` as a live catalog.
    fn intents() -> Arc<ArcSwap<Catalog>> {
        let catalog = toml::from_str(include_str!("../../intents.toml")).expect("it is a catalog");
        Arc::new(ArcSwap::from_pointee(catalog))
    }

    /// A conversation with `pools`, `queues`, `classifier` and `reasoner`, the backfill of
    /// `changes` up to `max_pool` responses, the catalog of `intents.toml` and the
    /// `model.threshold` of `jarvis.toml`.
    fn conversation(
        pools: Arc<ArcSwap<Pools>>,
        changes: mpsc::Sender<Change>,
        max_pool: usize,
        queues: Queues,
        classifier: Arc<dyn Classifier>,
        reasoner: Arc<FakeReasoner>,
    ) -> Conversation {
        let clock = Arc::new(FakeClock(Timestamp::UNIX_EPOCH));
        let backfill = backfill(changes, Arc::clone(&reasoner), &queues, max_pool);
        let habits = Habits::new(RequestHabits::default(), 14.0, queues.cache.clone());
        let (desks, queues) = (fakes::desks(&queues.cache), Arc::new(queues));
        Conversation::new(
            pools,
            backfill,
            queues,
            Arc::new(CurrentClassifier::new(FIXTURE.to_owned(), classifier)),
            intents(),
            0.6,
            SystemTwo {
                reasoner,
                plugins: registry(Vec::new()),
                clock,
                timeout: TIMEOUT,
                allowed_domains: ALLOWED.map(str::to_owned).to_vec(),
                read_services: vec!["calendar.get_events".to_owned()],
                prefetch_services: vec!["calendar.get_events".to_owned()],
                answers: Arc::default(),
            },
            Arc::new(habits),
            recorder(),
            desks,
        )
    }

    /// The pool `lights_on` with the responses and use counts `lights`, and the pool `failure` with
    /// one response used `failure` times.
    fn pools(lights: &[(&str, u64)], failure: u64) -> Pools {
        let pool = |texts: &[(&str, u64)]| {
            let responses = texts.iter().map(|&(text, uses)| Response {
                text: text.to_owned(),
                uses,
                generated: false,
            });
            Pool {
                responses: responses.collect(),
                last: None,
            }
        };
        Pools::from([
            ("lights_on".to_owned(), pool(lights)),
            ("failure".to_owned(), pool(&[("Failed.", failure)])),
            ("filler".to_owned(), pool(&[("One moment.", 0)])),
            ("ask_area".to_owned(), pool(&[("Which room?", 0)])),
            ("cancelled".to_owned(), pool(&[("Okay.", 0)])),
            ("clip_prompt".to_owned(), pool(&[("Say the wake word.", 0)])),
            (
                "weather".to_owned(),
                pool(&[("It is {{ response.sky }}.", 0)]),
            ),
        ])
    }

    /// The pools of the tests, with no uses.
    fn unused() -> Pools {
        pools(&[("Lights on.", 0), ("Done.", 0)], 0)
    }

    /// The response at `index` of the pool `name`.
    fn chosen(name: &str, index: usize) -> Chosen {
        let text = unused()[name].responses[index].text.clone();
        let pool = name.to_owned();
        Chosen { text, pool, index }
    }

    /// A call of `domain.service` on `target`.
    fn service(domain: &str, service: &str, target: &str) -> ServiceCall {
        ServiceCall {
            domain: domain.to_owned(),
            service: service.to_owned(),
            target: vec![target.to_owned()],
            data: serde_json::Map::new(),
            return_response: false,
        }
    }

    /// A call that turns on the kitchen light.
    fn call() -> ServiceCall {
        service("light", "turn_on", "light.kitchen")
    }

    /// A `lights_on` reply with `call`.
    fn reply(call: Option<ServiceCall>) -> Decision {
        let reply = chosen("lights_on", 1);
        Decision::Reply { reply, call }
    }

    /// The pools task of `unused()`, its store and a conversation with `home`.
    type Started = (PoolsTask, Arc<FakeStore<Pools>>, Conversation);

    /// Starts the pools task of `unused()` and a conversation with `home`.
    fn start(home: &Arc<FakeHome>) -> anyhow::Result<Started> {
        let store = Arc::new(FakeStore::new(None));
        let task = start_pools(unused(), Arc::clone(&store) as _)?;
        let (pools, changes) = (Arc::clone(&task.pools), task.changes.clone());
        let classifier = Arc::new(FakeClassifier::default());
        let queues = queues(home, "idle").1;
        // No backfill starts: a held `generate` would keep the pools task running.
        let conversation = conversation(pools, changes, 0, queues, classifier, Arc::default());
        Ok((task, store, conversation))
    }

    /// The last save of `store` after `conversation` drops and `task` ends.
    async fn last_save(started: Started) -> anyhow::Result<Pools> {
        let (task, store, conversation) = started;
        drop((conversation, task.changes));
        task.task.await?;
        Ok(store.saves().pop().expect("the task saves each change"))
    }

    /// AC-4.8-1.
    #[tokio::test(start_paused = true)]
    async fn ac_4_8_1_dispatch_returns_before_time_advances() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let gate = home.delay();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            gate.send(())
        });
        let (_task, _store, conversation) = start(&home)?;
        let start = Instant::now();
        let handled = conversation.dispatch(reply(Some(call())), None, None, 0, None, None);
        assert_eq!(Instant::now(), start, "dispatch waited for the call");
        assert!(handled.after.is_some(), "the call is not in after");
        Ok(())
    }

    /// AC-4.8-2.
    #[tokio::test(start_paused = true)]
    async fn ac_4_8_2_call_only_after_start() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_task, _store, conversation) = start(&home)?;
        let after = conversation
            .dispatch(reply(Some(call())), None, None, 0, None, None)
            .after;
        assert_eq!(home.calls(), [], "a call came before the start");
        after.ok_or_else(|| anyhow::anyhow!("no after"))?.await?;
        assert_eq!(home.calls(), [call()]);
        Ok(())
    }

    /// AC-4.8-3.
    #[tokio::test(start_paused = true)]
    async fn ac_4_8_3_store_receives_new_use_count() -> anyhow::Result<()> {
        let started = start(&Arc::new(FakeHome::default()))?;
        let _ = started
            .2
            .dispatch(reply(Some(call())), None, None, 0, None, None);
        let expected = responses::record_use(unused(), "lights_on", 1);
        assert_eq!(last_save(started).await?, expected);
        Ok(())
    }

    /// AC-4.8-4.
    #[tokio::test(start_paused = true)]
    async fn ac_4_8_4_reply_without_call_makes_no_call() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_task, _store, conversation) = start(&home)?;
        let handled = conversation.dispatch(reply(None), None, None, 0, None, None);
        assert!(handled.after.is_none(), "a reply with no call has work");
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// AC-4.8-6.
    #[tokio::test(start_paused = true)]
    async fn ac_4_8_6_concurrent_uses_are_all_saved() -> anyhow::Result<()> {
        let started = start(&Arc::new(FakeHome::default()))?;
        thread::scope(|scope| {
            for _ in 0..100 {
                scope.spawn(|| started.2.dispatch(reply(None), None, None, 0, None, None));
            }
        });
        let saved = last_save(started).await?;
        assert_eq!(saved["lights_on"].responses[1].uses, 100);
        Ok(())
    }

    /// AC-4.8-7.
    #[tokio::test(start_paused = true)]
    async fn ac_4_8_7_merge_keeps_counts_of_source_responses() -> anyhow::Result<()> {
        let source = pools(&[("Lights on.", 0), ("New.", 0)], 0);
        let saved = pools(&[("Lights on.", 3), ("Done.", 2)], 5);
        let task = start_pools(source, Arc::new(FakeStore::new(Some(saved))))?;
        let expected = pools(&[("Lights on.", 3), ("New.", 0)], 5);
        assert_eq!(**task.pools.load(), expected);
        Ok(())
    }

    /// The pools that the startup merge gives for the source response `Lights on.` and the saved
    /// responses `lights`.
    fn merged(lights: Vec<Response>) -> anyhow::Result<Pools> {
        let mut saved = pools(&[], 0);
        saved
            .get_mut("lights_on")
            .expect("the pool exists")
            .responses = lights;
        let store = Arc::new(FakeStore::new(Some(saved)));
        let task = start_pools(pools(&[("Lights on.", 0)], 0), store)?;
        Ok(Pools::clone(&task.pools.load()))
    }

    /// A saved generated response stays after the startup merge, with its use count.
    #[tokio::test(start_paused = true)]
    async fn startup_merge_keeps_generated_response() -> anyhow::Result<()> {
        let text = "Done.".to_owned();
        let generated = Response {
            text,
            uses: 2,
            generated: true,
        };
        let mut expected = pools(&[("Lights on.", 0)], 0);
        let pool = expected.get_mut("lights_on").expect("the pool exists");
        pool.responses.push(generated.clone());
        assert_eq!(merged(vec![generated])?, expected);
        Ok(())
    }

    /// A saved source response that is no longer in the source leaves after the startup merge.
    #[tokio::test(start_paused = true)]
    async fn startup_merge_drops_removed_source_response() -> anyhow::Result<()> {
        let removed = pools(&[("Done.", 2)], 0)["lights_on"].responses.clone();
        assert_eq!(merged(removed)?, pools(&[("Lights on.", 0)], 0));
        Ok(())
    }

    /// Sets the state of the satellite in `cache` to `value`.
    fn set(cache: &watch::Sender<StateCache>, value: &str) {
        cache.send_modify(|cache| {
            let state = cache.states.get_mut(SATELLITE).expect("the house has it");
            Arc::make_mut(state).state = value.to_owned();
        });
    }

    /// Queues on `home` and the hot cache of the reference house, with the satellite in the
    /// state `value` and the `[dialog]` of `jarvis.toml`.
    fn queues(home: &Arc<FakeHome>, value: &str) -> (watch::Sender<StateCache>, Queues) {
        let (cache, receiver) = watch::channel(StateCache::load(house()));
        set(&cache, value);
        let config = crate::Config::parse(include_str!("../../jarvis.toml")).expect("valid");
        let home = Arc::clone(home) as _;
        let queues = Queues::new(home, receiver, MARGIN, IDLE_WAIT, config.dialog);
        (cache, queues)
    }

    /// The texts that `home` announced, in order.
    fn announces(home: &FakeHome) -> Vec<String> {
        let calls = home.calls();
        let texts = calls
            .iter()
            .filter_map(|call| call.data.get("message")?.as_str());
        texts.map(str::to_owned).collect()
    }

    /// AC-4.9b-5.
    #[tokio::test(start_paused = true)]
    async fn ac_4_9b_5_busy_satellite_drops_announce() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, queues) = queues(&home, "responding");
        let generation = queues.next_generation(SATELLITE);
        let start = Instant::now();
        queues.announce(SATELLITE, generation, "Done.").await?;
        assert_eq!(Instant::now() - start, IDLE_WAIT, "the item ended early");
        assert_eq!(announces(&home), [] as [&str; 0]);
        Ok(())
    }

    /// Runs the tasks of `runtime` while its paused clock advances by `duration`. The clock
    /// advances only when every task waits.
    fn advance(runtime: &Runtime, duration: Duration) {
        runtime.block_on(async { tokio::time::sleep(duration).await });
    }

    /// AC-4.9b-6.
    #[tokio::test(start_paused = true)]
    async fn ac_4_9b_6_busy_during_margin_waits_again() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (cache, queues) = queues(&home, "idle");
        let generation = queues.next_generation(SATELLITE);
        let (start, busy_for) = (Instant::now(), Duration::from_secs(1));
        let busy = async {
            tokio::time::sleep(MARGIN / 3).await;
            set(&cache, "responding");
            tokio::time::sleep(busy_for).await;
            assert_eq!(
                announces(&home),
                [] as [&str; 0],
                "an announce came while busy"
            );
            set(&cache, "idle");
        };
        tokio::join!(queues.announce(SATELLITE, generation, "Done."), busy).0?;
        assert_eq!(Instant::now() - start, MARGIN / 3 + busy_for + MARGIN);
        assert_eq!(announces(&home), ["Done."]);
        Ok(())
    }

    /// A conversation on `home`, `classifier` and `reasoner` with the queues of
    /// `queues(home, value)`, the pools `unused()` and the receiver of its changes. It has no
    /// pools task, because a running blocking task stops the paused clock.
    fn still_with(
        home: &Arc<FakeHome>,
        value: &str,
        classifier: Arc<dyn Classifier>,
        reasoner: Arc<FakeReasoner>,
    ) -> (
        watch::Sender<StateCache>,
        mpsc::Receiver<Change>,
        Conversation,
    ) {
        let (cache, queues) = queues(home, value);
        let pools = Arc::new(ArcSwap::from_pointee(unused()));
        let (changes, receiver) = mpsc::channel();
        let conversation = conversation(pools, changes, usize::MAX, queues, classifier, reasoner);
        (cache, receiver, conversation)
    }

    /// `still_with` and a classifier that gives no prediction.
    fn still(
        home: &Arc<FakeHome>,
        value: &str,
    ) -> (
        watch::Sender<StateCache>,
        mpsc::Receiver<Change>,
        Conversation,
    ) {
        still_with(
            home,
            value,
            Arc::<FakeClassifier>::default(),
            Arc::default(),
        )
    }

    /// The work of a dispatch of `decision` of a new request on `satellite`.
    fn work(
        conversation: &Conversation,
        decision: Decision,
        satellite: Option<&str>,
    ) -> anyhow::Result<Work> {
        let request = conversation.origin(satellite, 0);
        let handled = conversation.dispatch(decision, None, request, 0, None, None);
        handled.after.ok_or_else(|| anyhow::anyhow!("no after"))
    }

    /// The work of a dispatch on the satellite of a reply with `call()`, whose call fails.
    fn failed(home: &FakeHome, conversation: &Conversation) -> anyhow::Result<Work> {
        drop(home.delay());
        work(conversation, reply(Some(call())), Some(SATELLITE))
    }

    /// AC-4.9c-1.
    #[tokio::test(start_paused = true)]
    async fn ac_4_9c_1_failure_announce_starts_margin_after_idle() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (cache, _changes, conversation) = still(&home, "responding");
        let (start, busy_for) = (Instant::now(), Duration::from_millis(1500));
        let after = failed(&home, &conversation)?;
        let idle = async {
            tokio::time::sleep(busy_for).await;
            set(&cache, "idle");
        };
        tokio::join!(after, idle).0?;
        assert_eq!(Instant::now() - start, busy_for + MARGIN);
        assert_eq!(announces(&home), ["Failed."]);
        Ok(())
    }

    /// AC-4.9c-2.
    #[tokio::test(start_paused = true)]
    async fn ac_4_9c_2_failed_call_announces_failure_once() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, _changes, conversation) = still(&home, "idle");
        failed(&home, &conversation)?.await?;
        let calls = home.calls();
        assert_eq!(calls.len(), 2, "not one call and one announce: {calls:?}");
        assert_eq!(calls[0], call());
        assert_eq!(announces(&home), ["Failed."]);
        Ok(())
    }

    /// AC-16.1b-4. The prediction of the second request fails.
    #[tokio::test(start_paused = true)]
    async fn ac_16_1b_4_new_request_drops_old_failure() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, _changes, conversation) = still(&home, "idle");
        let first = failed(&home, &conversation)?;
        let second = conversation.handle("turn on the lights", on_satellite());
        assert!(second.await.is_err(), "the second prediction succeeded");
        first.await?;
        assert_eq!(announces(&home), [] as [&str; 0]);
        Ok(())
    }

    /// A conversation on `home` and `reasoner` with the classifier of `scripted(labels)`.
    fn deferring(
        home: &Arc<FakeHome>,
        reasoner: &Arc<FakeReasoner>,
        labels: &[&str],
    ) -> Conversation {
        let classifier = scripted(labels);
        still_with(home, "idle", classifier, Arc::clone(reasoner)).2
    }

    /// Runs the System Two job of `handled`, whose answer is one sentence. Gives the announces.
    async fn answered(
        home: &FakeHome,
        reasoner: &FakeReasoner,
        handled: Handled,
    ) -> anyhow::Result<Vec<String>> {
        reasoner.script(vec![Scripted::Sentence("Pasta."), Scripted::Done]);
        let job = handled.after.ok_or_else(|| anyhow::anyhow!("no job"))?;
        job.await?;
        Ok(announces(home))
    }

    /// AC-16.1b-2.
    #[tokio::test(start_paused = true)]
    async fn ac_16_1b_2_failed_newer_request_drops_the_older_answer() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::default(), Arc::default());
        let conversation = deferring(&home, &reasoner, &["unknown"]);
        let deferred = conversation.handle("plan dinner", in_kitchen()).await?;
        let failed = conversation.handle("plan lunch", in_kitchen()).await;
        assert!(failed.is_err(), "the second prediction succeeded");
        let announced = answered(&home, &reasoner, deferred).await?;
        assert_eq!(announced, [] as [&str; 0]);
        Ok(())
    }

    /// Keeps the utterance of `text` with an embedding task that waits until the returned sender
    /// sends.
    fn held(conversation: &Conversation, text: &str) -> oneshot::Sender<()> {
        let (release, held) = oneshot::channel();
        let embedding = tokio::spawn(async move { Ok(held.await.map(|()| vec![1.0])?) });
        let audio = Audio {
            samples: vec![0; 32_000],
            rate: 16_000,
        };
        let utterances = &conversation.recorder.utterances;
        utterances.append(text.to_owned(), audio, None, embedding, 2000);
        release
    }

    /// AC-16.1b-3. The voice embedding holds the first request after its start.
    #[tokio::test(start_paused = true)]
    async fn ac_16_1b_3_later_reply_keeps_the_newer_answer() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::default(), Arc::default());
        let conversation = deferring(&home, &reasoner, &["unknown", "lights_on"]);
        let (replied, newer) = overtaken(&conversation, LIGHTS, in_kitchen()).await?;
        assert_ne!(replied.text, "One moment.", "the first request deferred");
        assert_eq!(answered(&home, &reasoner, newer).await?, ["Pasta."]);
        Ok(())
    }

    /// The results of `text` in `context`, which waits for its voice embedding after its start,
    /// and of a newer request in `context` that `handle` finishes during the wait.
    async fn overtaken(
        conversation: &Conversation,
        text: &'static str,
        context: Context,
    ) -> anyhow::Result<(Handled, Handled)> {
        let release = held(conversation, text);
        let (first, older) = (conversation.clone(), context.clone());
        let first = tokio::spawn(async move { first.handle(text, older).await });
        tokio::task::yield_now().await;
        let newer = conversation.handle("plan dinner", context).await?;
        let _ = release.send(());
        Ok((first.await??, newer))
    }

    /// The question of a request that a newer request on its satellite overtook opens no dialog.
    #[tokio::test(start_paused = true)]
    async fn overtaken_question_opens_no_dialog() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::default(), Arc::default());
        let conversation = deferring(&home, &reasoner, &["unknown", "lights_on"]);
        let (asked, _) = overtaken(&conversation, LIGHTS, on_satellite()).await?;
        assert_eq!(asked.text, "", "the first request did not ask");
        assert_eq!(open_dialogs(&conversation), BTreeMap::new());
        Ok(())
    }

    /// The unclear answer of a request that a newer request on its satellite overtook keeps no
    /// dialog.
    #[tokio::test(start_paused = true)]
    async fn overtaken_unclear_answer_keeps_no_dialog() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::default(), Arc::default());
        let labels = ["lights_on", "unknown", "unknown"];
        let conversation = deferring(&home, &reasoner, &labels);
        let asked = conversation.handle(LIGHTS, on_satellite()).await?;
        assert_eq!(asked.text, "", "the request did not ask");
        let (again, _) = overtaken(&conversation, "zzz", on_satellite()).await?;
        assert_eq!(again.text, "", "the answer did not ask again");
        assert_eq!(open_dialogs(&conversation), BTreeMap::new());
        Ok(())
    }

    /// AC-4.9c-4.
    #[tokio::test(start_paused = true)]
    async fn ac_4_9c_4_failure_answer_records_use() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, changes, conversation) = still(&home, "idle");
        failed(&home, &conversation)?.await?;
        let applied = changes
            .try_iter()
            .fold(unused(), |pools, change| change(pools));
        let reply = responses::record_use(unused(), "lights_on", 1);
        assert_eq!(applied, responses::record_use(reply, "failure", 0));
        Ok(())
    }

    /// AC-8.4b-2.
    #[tokio::test(start_paused = true)]
    async fn ac_8_4b_2_select_does_not_wait_for_generate() {
        let (home, reasoner) = (
            Arc::new(FakeHome::default()),
            Arc::new(FakeReasoner::default()),
        );
        let classifier = Arc::<FakeClassifier>::default();
        let (_cache, changes, conversation) =
            still_with(&home, "idle", classifier, Arc::clone(&reasoner));
        let _ = conversation.dispatch(reply(None), None, None, 0, None, None);
        let _ = changes
            .try_iter()
            .fold(unused(), |pools, change| change(pools));
        tokio::time::sleep(Duration::from_millis(1)).await;
        let waiting = reasoner.generated();
        assert_eq!(waiting, ["lights_on"], "no generate call waits");
        let start = Instant::now();
        let _ = conversation.pick("lights_on");
        assert_eq!(Instant::now(), start, "select waited for the backfill");
    }

    /// The call of the plugin `plugin` with `when = today`.
    fn today(plugin: &str) -> PluginCall {
        PluginCall {
            plugin: plugin.to_owned(),
            arguments: Map::from_iter([("when".to_owned(), "today".into())]),
        }
    }

    /// The `get_weather` plugin with `result` scripted, in the registry of `conversation`.
    fn weather(conversation: &mut Conversation, result: anyhow::Result<Value>) -> Arc<FakePlugin> {
        with_plugin(conversation, "get_weather", result)
    }

    /// The plugin `name` with `result` scripted, in the registry of `conversation`.
    fn with_plugin(
        conversation: &mut Conversation,
        name: &str,
        result: anyhow::Result<Value>,
    ) -> Arc<FakePlugin> {
        let plugin = Arc::new(FakePlugin::new(name));
        plugin.script(result);
        conversation.two.plugins = registry(vec![Arc::clone(&plugin) as Arc<dyn Plugin>]);
        plugin
    }

    /// The work of a dispatch on the satellite of a `weather` fetch of `get_weather`.
    fn fetch(conversation: &Conversation) -> anyhow::Result<Work> {
        let job = Job::Fetch {
            call: today("get_weather"),
            pool: "weather".to_owned(),
        };
        let defer = Decision::Defer {
            filler: chosen("filler", 0),
            job,
        };
        work(conversation, defer, Some(SATELLITE))
    }

    /// AC-17.4-4.
    #[tokio::test(start_paused = true)]
    async fn ac_17_4_4_fetch_runs_the_plugin_and_no_call() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, _changes, mut conversation) = still(&home, "idle");
        let plugin = weather(&mut conversation, Ok(serde_json::json!({ "sky": "sunny" })));
        fetch(&conversation)?.await?;
        let fetches = plugin.fetches();
        assert_eq!(fetches.len(), 1, "{fetches:?}");
        assert_eq!(fetches[0].0, today("get_weather").arguments);
        assert_eq!(announces(&home), ["It is sunny."]);
        assert_eq!(home.calls().len(), 1, "a call that is not the announce");
        Ok(())
    }

    /// AC-4.9d-2.
    #[tokio::test(start_paused = true)]
    async fn ac_4_9d_2_fetch_announces_rendered_answer_when_idle() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (cache, _changes, mut conversation) = still(&home, "responding");
        weather(&mut conversation, Ok(serde_json::json!({ "sky": "sunny" })));
        let idle = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(
                announces(&home),
                [] as [&str; 0],
                "an announce came while busy"
            );
            set(&cache, "idle");
        };
        tokio::join!(fetch(&conversation)?, idle).0?;
        assert_eq!(announces(&home), ["It is sunny."]);
        let preannounce = home
            .calls()
            .pop()
            .map(|call| call.data["preannounce"].clone());
        assert_eq!(preannounce, Some(serde_json::json!(false)));
        Ok(())
    }

    /// AC-4.9d-3.
    #[tokio::test(start_paused = true)]
    async fn ac_4_9d_3_failed_fetch_announces_failure() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, _changes, mut conversation) = still(&home, "idle");
        weather(&mut conversation, Err(anyhow::anyhow!("server down")));
        fetch(&conversation)?.await?;
        assert_eq!(announces(&home), ["Failed."]);
        Ok(())
    }

    /// A classifier that gives `label` with 0.9, or fails without `label`.
    fn classifier(label: Option<&str>) -> Arc<FakeClassifier> {
        scripted(label.as_slice())
    }

    /// A classifier that gives each of `labels` with 0.9 in order, then fails.
    fn scripted(labels: &[&str]) -> Arc<FakeClassifier> {
        let classifier = Arc::new(FakeClassifier::default());
        for &label in labels {
            let ranked = vec![(label.to_owned(), 0.9)];
            classifier.script(Prediction {
                ranked,
                slots: Vec::new(),
            });
        }
        classifier
    }

    /// The result of `handle` for `text` from the satellite device `device` when the classifier
    /// gives `label` with 0.9, or fails without `label`. Also the `(context, text)` of each
    /// prediction.
    async fn handled(
        label: Option<&str>,
        text: &str,
        device: Option<&str>,
    ) -> (anyhow::Result<Handled>, Vec<(String, String)>) {
        let classifier = classifier(label);
        let home = Arc::new(FakeHome::default());
        let (_cache, _changes, conversation) =
            still_with(&home, "idle", Arc::clone(&classifier) as _, Arc::default());
        let context = Context {
            device_id: device.map(str::to_owned),
            satellite_id: device.map(|_| SATELLITE.to_owned()),
            ..Context::default()
        };
        let result = conversation.handle(text, context).await;
        (result, classifier.calls())
    }

    /// AC-5.3-1.
    #[tokio::test(start_paused = true)]
    async fn ac_5_3_1_lights_on_in_the_kitchen_gives_a_lights_on_reply() -> anyhow::Result<()> {
        let (handled, _) = handled(Some("lights_on"), "turn on the lights", Some(KITCHEN)).await;
        let text = handled?.text;
        let replies = &unused()["lights_on"].responses;
        assert!(
            replies.iter().any(|reply| reply.text == text),
            "{text:?} is not a lights_on reply"
        );
        Ok(())
    }

    /// AC-11.5-3.
    #[tokio::test(start_paused = true)]
    async fn ac_11_5_3_kitchen_device_gives_the_kitchen_context() {
        let (_, calls) = handled(Some("lights_on"), "turn on the lights", Some(KITCHEN)).await;
        assert_eq!(calls[0].0, "area: Kitchen");
    }

    /// AC-5.3-3.
    #[tokio::test(start_paused = true)]
    async fn ac_5_3_3_no_device_gives_no_area() {
        let (_, calls) = handled(Some("lights_on"), "turn on the lights", None).await;
        assert_eq!(calls[0].0, "area: none");
    }

    /// AC-5.3-4.
    #[tokio::test(start_paused = true)]
    async fn ac_5_3_4_defer_on_a_satellite_gives_a_filler() -> anyhow::Result<()> {
        let (handled, _) = handled(Some("unknown"), "tell me a joke", Some(KITCHEN)).await;
        assert_eq!(handled?.text, "One moment.");
        Ok(())
    }

    /// AC-5.3-5.
    #[tokio::test(start_paused = true)]
    async fn ac_5_3_5_failed_prediction_gives_a_failure_error() {
        let (handled, _) = handled(None, "turn on the lights", Some(KITCHEN)).await;
        let error = handled.err().expect("the prediction fails");
        assert_eq!(error.to_string(), "Failed.");
    }

    /// AC-5.3-7.
    #[tokio::test(start_paused = true)]
    async fn ac_5_3_7_prediction_gets_the_normalized_text() {
        let (_, calls) = handled(Some("lights_on"), "Turn on the Lights.", Some(KITCHEN)).await;
        assert_eq!(calls[0].1, "turn on the lights");
    }

    /// AC-6.11-2.
    #[tokio::test(start_paused = true)]
    async fn ac_6_11_2_handle_logs_one_info_event() -> anyhow::Result<()> {
        let log = tempfile::NamedTempFile::new()?;
        let (handled, _) = handled(Some("lights_on"), "turn on the lights", Some(KITCHEN))
            .with_subscriber(log_dispatch(&log)?)
            .await;
        let reply = handled?.text;
        let text = fs::read_to_string(log.path())?;
        let events: Vec<&str> = text
            .lines()
            .filter(|line| line.contains(" INFO "))
            .collect();
        assert_eq!(events.len(), 1, "the log is {text:?}");
        for part in ["turn on the lights", "lights_on", &reply] {
            assert!(
                events[0].contains(part),
                "{part:?} is not in {:?}",
                events[0]
            );
        }
        Ok(())
    }

    /// AC-7.5-1.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5_1_unknown_gives_a_filler_before_time_advances() -> anyhow::Result<()> {
        let start = Instant::now();
        let (handled, _) = handled(Some("unknown"), "tell me a joke", Some(KITCHEN)).await;
        assert_eq!(Instant::now(), start, "handle waited");
        assert_eq!(handled?.text, "One moment.");
        Ok(())
    }

    /// The hot cache and the result of `handle` for "turn on the lights" from no device on the
    /// satellite in the state `value`, when the classifier gives `lights_on`.
    async fn unplaced(
        home: &Arc<FakeHome>,
        value: &str,
    ) -> anyhow::Result<(watch::Sender<StateCache>, Handled)> {
        let classifier = classifier(Some("lights_on"));
        let (cache, _changes, conversation) = still_with(home, value, classifier, Arc::default());
        let handled = conversation
            .handle("turn on the lights", on_satellite())
            .await?;
        Ok((cache, handled))
    }

    /// The context of the satellite with no device.
    fn on_satellite() -> Context {
        Context {
            satellite_id: Some(SATELLITE.to_owned()),
            ..Context::default()
        }
    }

    /// The questions that `home` asked, in order.
    fn asks(home: &FakeHome) -> Vec<String> {
        let calls = home.calls();
        let texts = calls
            .iter()
            .filter_map(|call| call.data.get("start_message")?.as_str());
        texts.map(str::to_owned).collect()
    }

    /// AC-10.4-4.
    #[tokio::test(start_paused = true)]
    async fn ac_10_4_4_ask_on_a_satellite_gives_empty_text_and_asks() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, handled) = unplaced(&home, "idle").await?;
        assert_eq!(handled.text, "");
        let after = handled.after.ok_or_else(|| anyhow::anyhow!("no after"))?;
        after.await?;
        assert_eq!(asks(&home), ["Which room?"]);
        Ok(())
    }

    /// AC-10.4-5.
    #[tokio::test(start_paused = true)]
    async fn ac_10_4_5_ask_without_a_satellite_returns_the_question() -> anyhow::Result<()> {
        let (handled, _) = handled(Some("lights_on"), "turn on the lights", None).await;
        assert_eq!(handled?.text, "Which room?");
        Ok(())
    }

    /// AC-10.4-8.
    #[tokio::test(start_paused = true)]
    async fn ac_10_4_8_ask_waits_for_the_idle_satellite() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (cache, handled) = unplaced(&home, "responding").await?;
        let after = handled.after.ok_or_else(|| anyhow::anyhow!("no after"))?;
        let (start, busy_for) = (Instant::now(), Duration::from_secs(1));
        let idle = async {
            tokio::time::sleep(busy_for).await;
            assert_eq!(asks(&home), [] as [&str; 0], "a question came while busy");
            set(&cache, "idle");
        };
        tokio::join!(after, idle).0?;
        assert_eq!(Instant::now() - start, busy_for + MARGIN);
        assert_eq!(asks(&home), ["Which room?"]);
        Ok(())
    }

    /// The replies of a conversation on `home` and `reasoner` to each of `texts` from the satellite
    /// with no device, when the classifier gives `labels` in order, and the conversation.
    async fn talk(
        home: &Arc<FakeHome>,
        reasoner: Arc<FakeReasoner>,
        texts: &[&str],
        labels: &[&str],
    ) -> anyhow::Result<(Vec<Handled>, Conversation)> {
        let (_cache, _changes, conversation) = still_with(home, "idle", scripted(labels), reasoner);
        let mut replies = Vec::new();
        for text in texts {
            replies.push(conversation.handle(text, on_satellite()).await?);
        }
        Ok((replies, conversation))
    }

    /// The open dialogs of `conversation`.
    fn open_dialogs(conversation: &Conversation) -> BTreeMap<Key, Dialog> {
        conversation.queues.dialogs().dialogs.clone()
    }

    /// AC-10.5-1.
    #[tokio::test(start_paused = true)]
    async fn ac_10_5_1_the_kitchen_fills_the_area() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let texts = ["turn on the lights", "the kitchen"];
        let (mut replies, conversation) =
            talk(&home, Arc::default(), &texts, &["lights_on"]).await?;
        let after = replies.pop().and_then(|handled| handled.after);
        after.ok_or_else(|| anyhow::anyhow!("no after"))?.await?;
        let lights = ["light.kitchen", "light.strawberry_lamp"];
        let expected = ServiceCall {
            target: lights.map(str::to_owned).to_vec(),
            ..service("homeassistant", "turn_on", "")
        };
        assert_eq!(home.calls(), [expected]);
        assert_eq!(open_dialogs(&conversation), BTreeMap::new());
        Ok(())
    }

    /// AC-10.5c-2.
    #[tokio::test(start_paused = true)]
    async fn ac_10_5c_2_filled_system_two_job_has_the_request_and_area() -> anyhow::Result<()> {
        let reasoner = Arc::new(FakeReasoner::default());
        let texts = ["turn on the fan", "kitchen"];
        let (mut replies, _) =
            talk(&Arc::default(), Arc::clone(&reasoner), &texts, &["fan_on"]).await?;
        let after = replies.pop().and_then(|handled| handled.after);
        after.ok_or_else(|| anyhow::anyhow!("no after"))?.await?;
        assert_eq!(reasoner.questions(), ["turn on the fan in Kitchen"]);
        Ok(())
    }

    /// AC-10.5-3.
    #[tokio::test(start_paused = true)]
    async fn ac_10_5_3_clear_new_request_replaces_the_dialog() -> anyhow::Result<()> {
        let texts = ["turn on the lights", "turn on the fan"];
        let labels = ["lights_on", "fan_on"];
        let (_, conversation) = talk(&Arc::default(), Arc::default(), &texts, &labels).await?;
        let dialog = &open_dialogs(&conversation)[&Key(SATELLITE.to_owned())];
        let fan = matches!(&dialog.pending, Pending::Slot { intent, .. } if intent == "fan_on");
        assert!(fan && dialog.turns == 1, "{dialog:?}");
        Ok(())
    }

    /// AC-10.5-4.
    #[tokio::test(start_paused = true)]
    async fn ac_10_5_4_never_mind_cancels() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let texts = ["turn on the lights", "never mind"];
        let (replies, conversation) = talk(&home, Arc::default(), &texts, &["lights_on"]).await?;
        assert_eq!(replies[1].text, "Okay.");
        assert!(replies[1].after.is_none(), "the cancel has work");
        assert_eq!(home.calls(), []);
        assert_eq!(open_dialogs(&conversation), BTreeMap::new());
        Ok(())
    }

    /// AC-10.5-5.
    #[tokio::test(start_paused = true)]
    async fn ac_10_5_5_max_turns_of_unclear_answers_fail() -> anyhow::Result<()> {
        let texts = ["turn on the lights", "zzz", "zzz", "zzz"];
        let labels = ["lights_on", "unknown", "unknown", "unknown"];
        let (replies, conversation) =
            talk(&Arc::default(), Arc::default(), &texts, &labels).await?;
        let texts: Vec<&str> = replies
            .iter()
            .map(|handled| handled.text.as_str())
            .collect();
        assert_eq!(texts, ["", "", "", "Failed."]);
        assert_eq!(open_dialogs(&conversation), BTreeMap::new());
        Ok(())
    }

    /// AC-10.5-7.
    #[tokio::test(start_paused = true)]
    async fn ac_10_5_7_llm_dialog_sends_the_answer_to_system_two() -> anyhow::Result<()> {
        let reasoner = Arc::new(FakeReasoner::default());
        let classifier = scripted(&["unknown"]);
        let (_cache, _changes, conversation) =
            still_with(&Arc::default(), "idle", classifier, Arc::clone(&reasoner));
        open_llm(&conversation);
        let after = conversation.handle("four", on_satellite()).await?.after;
        after.ok_or_else(|| anyhow::anyhow!("no after"))?.await?;
        assert_eq!(reasoner.questions(), ["four"]);
        Ok(())
    }

    /// A conversation from `still_with` whose classifier gives each of `labels` in order, and its
    /// clock at `time`.
    fn at(time: &str, labels: &[&str]) -> (Arc<SetClock>, Conversation) {
        let (_cache, _changes, mut conversation) =
            still_with(&Arc::default(), "idle", scripted(labels), Arc::default());
        let clock = Arc::new(SetClock(Mutex::new(time.parse().expect("a time"))));
        conversation.two.clock = Arc::clone(&clock) as _;
        (clock, conversation)
    }

    /// Monday 08:10 in the HA time zone of the reference house.
    const MONDAY: &str = "2026-01-05T08:10:00-06:00";

    /// The keys and buckets of the habits of `conversation`.
    fn observed(conversation: &Conversation) -> Vec<(String, Bucket)> {
        let habits = conversation.habits.current().unwrap_or_default();
        habits.strengths.into_keys().collect()
    }

    /// The key `intent` in the weekday bucket of `hour`.
    fn weekday(intent: &str, hour: i8) -> (String, Bucket) {
        let day = DayType::Weekdays;
        (intent.to_owned(), Bucket { day, hour })
    }

    /// The context of the kitchen satellite and its device.
    fn in_kitchen() -> Context {
        Context {
            device_id: Some(KITCHEN.to_owned()),
            ..on_satellite()
        }
    }

    /// AC-11.4-1.
    #[tokio::test(start_paused = true)]
    async fn ac_11_4_1_spoken_request_counts_in_its_bucket() -> anyhow::Result<()> {
        let (_clock, conversation) = at(MONDAY, &["lights_on"]);
        let _ = conversation
            .handle("turn on the lights", in_kitchen())
            .await?;
        assert_eq!(observed(&conversation), [weekday("lights_on", 8)]);
        Ok(())
    }

    /// AC-11.4-2.
    #[tokio::test(start_paused = true)]
    async fn ac_11_4_2_request_without_a_satellite_does_not_count() -> anyhow::Result<()> {
        let (_clock, conversation) = at(MONDAY, &["lights_on"]);
        let context = Context {
            satellite_id: None,
            ..in_kitchen()
        };
        let _ = conversation.handle("turn on the lights", context).await?;
        assert_eq!(observed(&conversation), []);
        Ok(())
    }

    /// AC-11.4-3.
    #[tokio::test(start_paused = true)]
    async fn ac_11_4_3_system_two_request_does_not_count() -> anyhow::Result<()> {
        let (_clock, conversation) = at(MONDAY, &["unknown"]);
        let handled = conversation.handle("plan dinner", in_kitchen()).await?;
        assert_eq!(handled.text, "One moment.");
        assert_eq!(observed(&conversation), []);
        Ok(())
    }

    /// The text of the logged requests of the tests.
    const LIGHTS: &str = "turn on the kitchen lights";

    /// A recorder with no utterances and a writer that has ended.
    fn recorder() -> Recorder {
        let clock = Arc::new(FakeClock(Timestamp::UNIX_EPOCH));
        Recorder {
            utterances: Arc::new(Utterances::new(clock, 10)),
            writer: tokio::sync::mpsc::unbounded_channel().0,
            last_id: None,
            trigger: fakes::trigger(Path::new("unused")).0,
            speakers: fakes::speakers(Arc::default()),
        }
    }

    /// A classifier that gives `lights_on` with 0.9 and the area slot `kitchen`.
    fn lights() -> Arc<FakeClassifier> {
        let classifier = Arc::new(FakeClassifier::default());
        let slot = Slot {
            name: "area".to_owned(),
            value: "kitchen".to_owned(),
        };
        classifier.script(Prediction {
            ranked: vec![("lights_on".to_owned(), 0.9)],
            slots: vec![slot],
        });
        classifier
    }

    /// A conversation on `home` whose classifier is [`lights`], which logs to a `FakeLog` that
    /// waits `delay` for each call, and the log.
    fn logging(home: &Arc<FakeHome>, delay: Duration) -> (Arc<FakeLog>, Conversation) {
        logging_with(home, lights(), Arc::default(), delay)
    }

    /// A conversation on `home`, `classifier` and `reasoner`, which logs to a `FakeLog` that waits
    /// `delay` for each call, and the log.
    fn logging_with(
        home: &Arc<FakeHome>,
        classifier: Arc<FakeClassifier>,
        reasoner: Arc<FakeReasoner>,
        delay: Duration,
    ) -> (Arc<FakeLog>, Conversation) {
        let (_cache, _changes, mut conversation) = still_with(home, "idle", classifier, reasoner);
        let log = Arc::new(FakeLog {
            delay,
            ..FakeLog::default()
        });
        conversation.recorder.writer = start_writer(Arc::clone(&log) as _).0;
        (log, conversation)
    }

    /// Keeps an utterance of `LIGHTS` in `conversation`, whose voice ended 200 ms before the time
    /// of the tests, with its `FakeVoiceEmbedder` embedding. Gives its audio.
    fn hear(conversation: &Conversation) -> Audio {
        hear_voiced(conversation, vec![1, 2, 3], 0)
    }

    /// [`hear`] with the audio `samples` and the voiced time `voiced_ms`.
    fn hear_voiced(conversation: &Conversation, samples: Vec<i16>, voiced_ms: u64) -> Audio {
        utter(conversation, LIGHTS, samples, voiced_ms)
    }

    /// [`hear_voiced`] with the text `text`.
    fn utter(conversation: &Conversation, text: &str, samples: Vec<i16>, voiced_ms: u64) -> Audio {
        use crate::ports::VoiceEmbedder as _;

        let voice_end = Timestamp::UNIX_EPOCH - Duration::from_millis(200);
        let audio = Audio {
            samples,
            rate: 16_000,
        };
        let sound = audio.clone();
        let embedding = tokio::task::spawn_blocking(move || FakeVoiceEmbedder.embed(&sound));
        let utterances = &conversation.recorder.utterances;
        let (text, voice_end) = (text.to_owned(), Some(voice_end));
        utterances.append(text, audio.clone(), voice_end, embedding, voiced_ms);
        audio
    }

    /// The log and `voices` after a voice request of `LIGHTS` with 2 s of audio and the voiced
    /// time `voiced_ms`, when `person.louis` is in the state `louis` and `person.ali` is home.
    async fn voice_request(
        louis: &str,
        voices: FakeVoiceProfiles,
        voiced_ms: u64,
    ) -> anyhow::Result<(Arc<FakeLog>, Arc<FakeVoiceProfiles>)> {
        let voices = Arc::new(voices);
        let (cache, _changes, mut conversation) =
            still_with(&Arc::default(), "idle", lights(), Arc::default());
        let log = Arc::<FakeLog>::default();
        conversation.recorder.writer = start_writer(Arc::clone(&log) as _).0;
        set_louis(&cache, louis);
        conversation.recorder.speakers = fakes::speakers(Arc::clone(&voices));
        hear_voiced(&conversation, vec![0; 32_000], voiced_ms);
        let _handled = conversation.handle(LIGHTS, on_satellite()).await?;
        tokio::time::sleep(Duration::from_millis(1)).await;
        Ok((log, voices))
    }

    /// The enrolls of `voices` after the [`voice_request`] with `louis` and `voiced_ms`.
    async fn enrolls_of(
        louis: &str,
        voices: FakeVoiceProfiles,
        voiced_ms: u64,
    ) -> anyhow::Result<Vec<(String, u64)>> {
        let (_log, voices) = voice_request(louis, voices, voiced_ms).await?;
        let enrolls = voices.enrolls.lock().expect("no lock holder panics");
        Ok(enrolls.clone())
    }

    /// AC-15.6b-1.
    #[tokio::test(start_paused = true)]
    async fn ac_15_6b_1_record_has_the_speaker() -> anyhow::Result<()> {
        use anyhow::Context as _;

        let (log, _voices) = voice_request("not_home", FakeVoiceProfiles::default(), 2000).await?;
        let record = log.get(0).await?.context("no record")?;
        let ali = Some(EntityId("person.ali".to_owned()));
        assert_eq!(
            (record.speaker, record.source),
            (ali, Some(Source::Presence))
        );
        Ok(())
    }

    /// AC-15.6b-2.
    #[tokio::test(start_paused = true)]
    async fn ac_15_6b_2_no_speaker_keeps_the_embedding() -> anyhow::Result<()> {
        let (log, _voices) = voice_request("home", FakeVoiceProfiles::default(), 2000).await?;
        assert_eq!(log.embedding(0).await?, Some(vec![1.0]));
        Ok(())
    }

    /// Profiles with the similarities `similarities` and 5 samples of `person.ali`.
    fn profiles(similarities: &[(&str, f32)]) -> FakeVoiceProfiles {
        let similarities = similarities.iter();
        FakeVoiceProfiles {
            similarities: similarities
                .map(|&(person, value)| (person.to_owned(), value))
                .collect(),
            counts: BTreeMap::from([("person.ali".to_owned(), 5)]),
            ..FakeVoiceProfiles::default()
        }
    }

    /// AC-15.6e-1.
    #[tokio::test(start_paused = true)]
    async fn ac_15_6e_1_presence_enrolls_the_voice() -> anyhow::Result<()> {
        let enrolls = enrolls_of("not_home", FakeVoiceProfiles::default(), 2000).await?;
        assert_eq!(enrolls, [("person.ali".to_owned(), 0)]);
        Ok(())
    }

    /// AC-15.6e-2.
    #[tokio::test(start_paused = true)]
    async fn ac_15_6e_2_voice_alone_does_not_enroll() -> anyhow::Result<()> {
        let voices = profiles(&[("person.ali", 0.9), ("person.louis", 0.1)]);
        assert_eq!(enrolls_of("home", voices, 2000).await?, []);
        Ok(())
    }

    /// AC-15.6e-3.
    #[tokio::test(start_paused = true)]
    async fn ac_15_6e_3_profile_with_samples_needs_a_voice_match() -> anyhow::Result<()> {
        let weak = profiles(&[("person.ali", 0.5)]);
        assert_eq!(enrolls_of("not_home", weak, 2000).await?, []);
        let other = profiles(&[("person.ali", 0.9), ("person.louis", 0.95)]);
        assert_eq!(enrolls_of("not_home", other, 2000).await?, []);
        Ok(())
    }

    /// AC-15.6e-4.
    #[tokio::test(start_paused = true)]
    async fn ac_15_6e_4_short_voice_does_not_enroll() -> anyhow::Result<()> {
        let enrolls = enrolls_of("not_home", FakeVoiceProfiles::default(), 1000).await?;
        assert_eq!(enrolls, []);
        Ok(())
    }

    /// Sets the state of `person.louis` in `cache` to `louis`.
    fn set_louis(cache: &watch::Sender<StateCache>, louis: &str) {
        cache.send_modify(|cache| {
            let state = cache
                .states
                .get_mut("person.louis")
                .expect("the house has it");
            Arc::make_mut(state).state = louis.to_owned();
        });
    }

    /// The speakers of `jarvis.toml` with `voices` and the form of address "Lady Lang" of
    /// `person.ali`.
    fn addressed_speakers(voices: FakeVoiceProfiles) -> Arc<Speakers> {
        let mut speakers = Arc::into_inner(fakes::speakers(Arc::new(voices))).expect("one owner");
        speakers.addresses = BTreeMap::from([("person.ali".to_owned(), "Lady Lang".to_owned())]);
        Arc::new(speakers)
    }

    /// The reply to [`LIGHTS`] from the satellite with the embedding task `embedding`, when
    /// `person.louis` is in the state `louis`, `person.ali` is home with the form of address
    /// "Lady Lang", and the voice similarities are those of `voices`. The `lights_on` response
    /// with `address` has fewer uses.
    async fn addressed_reply(
        louis: &str,
        voices: FakeVoiceProfiles,
        embedding: Embedding,
    ) -> anyhow::Result<String> {
        let (cache, _changes, mut conversation) =
            still_with(&Arc::default(), "idle", lights(), Arc::default());
        let texts = [
            ("I will turn on the lights.", 1),
            ("I will turn on the lights for you, {{ address }}.", 0),
        ];
        conversation.pools.store(Arc::new(pools(&texts, 0)));
        set_louis(&cache, louis);
        conversation.recorder.speakers = addressed_speakers(voices);
        let audio = Audio {
            samples: vec![0; 32_000],
            rate: 16_000,
        };
        let utterances = &conversation.recorder.utterances;
        utterances.append(LIGHTS.to_owned(), audio, None, embedding, 2000);
        let handle = conversation.handle(LIGHTS, on_satellite());
        let handled = tokio::time::timeout(Duration::from_secs(1), handle).await??;
        Ok(handled.text)
    }

    /// An embedding task that gives the embedding of `FakeVoiceEmbedder`.
    fn embedded() -> Embedding {
        tokio::spawn(async { Ok(vec![1.0]) })
    }

    /// Profiles whose voice similarity matches only `person.ali`.
    fn ali_voice() -> FakeVoiceProfiles {
        profiles(&[("person.ali", 0.9), ("person.louis", 0.1)])
    }

    /// AC-15.9c-1.
    #[tokio::test(start_paused = true)]
    async fn ac_15_9c_1_reply_addresses_the_only_person_at_home() -> anyhow::Result<()> {
        let voices = FakeVoiceProfiles::default();
        let text = addressed_reply("not_home", voices, embedded()).await?;
        assert_eq!(text, "I will turn on the lights for you, Lady Lang.");
        Ok(())
    }

    /// AC-15.9d-1.
    #[tokio::test(start_paused = true)]
    async fn ac_15_9d_1_system_two_addresses_the_voice_speaker() -> anyhow::Result<()> {
        let reasoner = Arc::new(FakeReasoner::default());
        let classifier = scripted(&["unknown"]);
        let (cache, _changes, mut conversation) =
            still_with(&Arc::default(), "idle", classifier, Arc::clone(&reasoner));
        set_louis(&cache, "home");
        conversation.recorder.speakers = addressed_speakers(ali_voice());
        hear(&conversation);
        let handled = conversation.handle(LIGHTS, on_satellite()).await?;
        let after = handled.after.ok_or_else(|| anyhow::anyhow!("no after"))?;
        after.await?;
        assert_eq!(reasoner.addresses(), [Some("Lady Lang".to_owned())]);
        Ok(())
    }

    /// AC-15.9d-2.
    #[tokio::test(start_paused = true)]
    async fn ac_15_9d_2_reply_addresses_the_voice_speaker() -> anyhow::Result<()> {
        let text = addressed_reply("home", ali_voice(), embedded()).await?;
        assert_eq!(text, "I will turn on the lights for you, Lady Lang.");
        Ok(())
    }

    /// AC-15.9d-3.
    #[tokio::test(start_paused = true)]
    async fn ac_15_9d_3_failed_embedding_keeps_the_presence_address() -> anyhow::Result<()> {
        let failed = tokio::spawn(async { Err(anyhow::anyhow!("the embedder failed")) });
        let text = addressed_reply("not_home", ali_voice(), failed).await?;
        assert_eq!(text, "I will turn on the lights for you, Lady Lang.");
        Ok(())
    }

    /// AC-15.9b-5.
    #[tokio::test(start_paused = true)]
    async fn ac_15_9b_5_system_two_gets_the_form_of_address() -> anyhow::Result<()> {
        let reasoner = Arc::new(FakeReasoner::default());
        let classifier = scripted(&["unknown"]);
        let (cache, _changes, mut conversation) =
            still_with(&Arc::default(), "idle", classifier, Arc::clone(&reasoner));
        set_louis(&cache, "not_home");
        conversation.recorder.speakers = addressed_speakers(FakeVoiceProfiles::default());
        let handled = conversation.handle("plan dinner", on_satellite()).await?;
        let after = handled.after.ok_or_else(|| anyhow::anyhow!("no after"))?;
        after.await?;
        assert_eq!(reasoner.addresses(), [Some("Lady Lang".to_owned())]);
        Ok(())
    }

    /// AC-15.4-2.
    #[tokio::test(start_paused = true)]
    async fn ac_15_4_2_correlate_gives_the_embedding() -> anyhow::Result<()> {
        use anyhow::Context as _;

        let (_log, conversation) = logging(&Arc::default(), Duration::ZERO);
        hear(&conversation);
        let heard = conversation.hear(LIGHTS, &on_satellite(), None, Timestamp::UNIX_EPOCH);
        let committed = heard.utterance.context("no utterance")?;
        assert_eq!(committed.embedding.await??, [1.0]);
        Ok(())
    }

    /// The interactions of `log` with their audio after the writer runs.
    async fn written(log: &FakeLog) -> Vec<(Interaction, Option<Audio>)> {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let interactions = log.interactions.lock();
        interactions.expect("no lock holder panics").clone()
    }

    /// The record of `LIGHTS` from the satellite with the reply `text` and the service `calls`.
    fn lights_record(text: String, calls: Vec<ServiceCall>) -> Interaction {
        let response = Spoken {
            pool: "lights_on".to_owned(),
            template: text.clone(),
            text,
        };
        Interaction {
            id: 0,
            time: Timestamp::UNIX_EPOCH,
            satellite: Some(SATELLITE.to_owned()),
            transcript: LIGHTS.to_owned(),
            model_context: training::context_text(None),
            model: "fixture".to_owned(),
            top_labels: vec![("lights_on".to_owned(), 0.9)],
            slots: vec![kitchen_slot()],
            action: Action {
                intent: "lights_on".to_owned(),
                targets: sorted_targets(&calls),
            },
            decision: Route::Reply,
            service_calls: calls,
            responses: vec![response],
            latency_ms: Some(200),
            link: None,
            marks: Vec::new(),
            speaker: None,
            source: None,
            embedded: false,
        }
    }

    /// AC-12.6-1.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6_1_voice_request_is_logged_with_its_audio() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (log, conversation) = logging(&home, Duration::ZERO);
        let audio = hear(&conversation);
        let Handled { text, after } = conversation.handle(LIGHTS, on_satellite()).await?;
        after.ok_or_else(|| anyhow::anyhow!("no call"))?.await?;
        let expected = lights_record(text, home.calls());
        assert_eq!(written(&log).await, [(expected, Some(audio))]);
        Ok(())
    }

    /// AC-13.9d-2. A swap of `Training::run` stores the new classifier with its run.
    #[tokio::test(start_paused = true)]
    async fn ac_13_9d_2_next_record_names_the_run_of_the_prediction() -> anyhow::Result<()> {
        let (log, conversation) = logging(&Arc::default(), Duration::ZERO);
        let run = "20260101-000000".to_owned();
        let classifier = Arc::clone(&conversation.classifier.0.load().classifier);
        let new = RunClassifier {
            run: run.clone(),
            classifier,
        };
        conversation.classifier.0.store(Arc::new(new));
        let _ = conversation.handle(LIGHTS, on_satellite()).await?;
        let models: Vec<String> = written(&log)
            .await
            .into_iter()
            .map(|(record, _)| record.model)
            .collect();
        assert_eq!(models, [run]);
        Ok(())
    }

    /// The area slot `kitchen` of `LIGHTS` with its byte offsets.
    fn kitchen_slot() -> Tagged {
        Tagged {
            name: "area".to_owned(),
            value: "kitchen".to_owned(),
            start: 12,
            end: 19,
        }
    }

    /// The sorted targets of `calls`.
    fn sorted_targets(calls: &[ServiceCall]) -> Vec<String> {
        let mut targets: Vec<String> = calls.iter().flat_map(|call| call.target.clone()).collect();
        targets.sort();
        targets
    }

    /// AC-12.6b-3.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6b_3_new_ids_start_above_the_stored_ids() -> anyhow::Result<()> {
        let (log, base) = logging(&Arc::default(), Duration::ZERO);
        let recorder = Recorder {
            last_id: Some(5_000),
            ..base.recorder.clone()
        };
        let (pools, backfill, queues) = (base.pools, base.backfill, base.queues);
        let (classifier, catalog, two) = (base.classifier, base.catalog, base.two);
        let conversation = Conversation::new(
            pools,
            backfill,
            queues,
            classifier,
            catalog,
            0.6,
            two,
            base.habits,
            recorder,
            Desks {
                timers: base.timers,
                mutes: base.mutes,
                clips: base.clips,
            },
        );
        let _ = conversation.handle(LIGHTS, on_satellite()).await?;
        let ids: Vec<u64> = written(&log)
            .await
            .iter()
            .map(|(record, _)| record.id)
            .collect();
        assert_eq!(ids, [5_001]);
        Ok(())
    }

    /// AC-12.6b-1.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6b_1_record_has_the_parts_of_the_decision() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (log, conversation) = logging(&home, Duration::ZERO);
        let Handled { text, after } = conversation.handle(LIGHTS, on_satellite()).await?;
        after.ok_or_else(|| anyhow::anyhow!("no call"))?.await?;
        let logged = written(&log).await;
        let record = &logged
            .first()
            .ok_or_else(|| anyhow::anyhow!("no record"))?
            .0;
        let calls = home.calls();
        assert!(!calls.is_empty(), "no service call");
        assert_eq!(record.slots, [kitchen_slot()]);
        assert_eq!(record.action.targets, sorted_targets(&calls));
        assert_eq!(record.service_calls, calls);
        let (pool, template) = ("lights_on".to_owned(), text.clone());
        assert_eq!(
            record.responses,
            [Spoken {
                text,
                pool,
                template
            }]
        );
        Ok(())
    }

    /// AC-12.6-2.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6_2_typed_request_has_no_audio() -> anyhow::Result<()> {
        let (log, conversation) = logging(&Arc::default(), Duration::ZERO);
        hear(&conversation);
        let _ = conversation.handle(LIGHTS, Context::default()).await?;
        assert_eq!(written(&log).await[0].1, None);
        Ok(())
    }

    /// AC-12.6-3.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6_3_slow_log_does_not_delay_handle() -> anyhow::Result<()> {
        let (log, conversation) = logging(&Arc::default(), Duration::from_millis(500));
        let start = Instant::now();
        let _ = conversation.handle(LIGHTS, on_satellite()).await?;
        assert_eq!(Instant::now(), start, "handle waited for the log");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(written(&log).await.len(), 1);
        Ok(())
    }

    /// The log and the work of "plan dinner" on the satellite, when System Two answers "Dinner is
    /// planned." and the log waits `delay` for each call.
    async fn planned(delay: Duration) -> anyhow::Result<(Arc<FakeLog>, Work)> {
        let reasoner = Arc::new(FakeReasoner::default());
        reasoner.script(vec![Scripted::Sentence("Dinner is planned.")]);
        let classifier = scripted(&["unknown"]);
        let (log, conversation) = logging_with(&Arc::default(), classifier, reasoner, delay);
        let after = conversation
            .handle("plan dinner", on_satellite())
            .await?
            .after;
        Ok((log, after.ok_or_else(|| anyhow::anyhow!("no after"))?))
    }

    /// The response texts of each record of `log` after the writer runs.
    async fn response_texts(log: &FakeLog) -> Vec<Vec<String>> {
        let logged = written(log).await;
        let texts =
            |record: &Interaction| record.responses.iter().map(|s| s.text.clone()).collect();
        logged.iter().map(|(record, _)| texts(record)).collect()
    }

    /// AC-12.6c-1.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6c_1_announce_reaches_the_same_record() -> anyhow::Result<()> {
        let (log, after) = planned(Duration::ZERO).await?;
        after.await?;
        assert_eq!(
            response_texts(&log).await,
            [["One moment.", "Dinner is planned."]]
        );
        Ok(())
    }

    /// Handles each of `texts` from the satellite in order, with the work of each reply done.
    async fn converse(conversation: &Conversation, texts: &[&str]) -> anyhow::Result<()> {
        for text in texts {
            if let Some(after) = conversation.handle(text, on_satellite()).await?.after {
                after.await?;
            }
        }
        Ok(())
    }

    /// AC-12.6d-1.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6d_1_each_answer_links_to_the_first_interaction() -> anyhow::Result<()> {
        let reasoner = Arc::new(FakeReasoner::default());
        reasoner.script(vec![Scripted::Ask("How many people?")]);
        reasoner.script(vec![Scripted::Sentence("Dinner is planned.")]);
        let classifier = scripted(&["lights_on", "unknown", "unknown", "unknown"]);
        let (log, conversation) =
            logging_with(&Arc::default(), classifier, reasoner, Duration::ZERO);
        let texts = [
            "turn on the lights",
            "banana",
            "the kitchen",
            "plan dinner",
            "four",
        ];
        converse(&conversation, &texts).await?;
        let logged = written(&log).await;
        let links: Vec<Option<u64>> = logged.iter().map(|(record, _)| record.link).collect();
        assert_eq!(links, [None, Some(0), Some(0), None, Some(3)]);
        assert_no_links(&conversation);
        Ok(())
    }

    /// Asserts that `conversation` keeps no link after its dialogs end.
    fn assert_no_links(conversation: &Conversation) {
        let kept = conversation.queues.links.lock();
        let kept = kept.expect("no lock holder panics");
        assert!(kept.is_empty(), "links outlive their dialogs: {kept:?}");
    }

    /// AC-12.6c-2.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6c_2_update_before_append_still_lands() -> anyhow::Result<()> {
        let (log, after) = planned(Duration::from_millis(500)).await?;
        after.await?;
        let appended = log
            .interactions
            .lock()
            .expect("no lock holder panics")
            .len();
        assert_eq!(appended, 0, "the append ran before the announce");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            response_texts(&log).await,
            [["One moment.", "Dinner is planned."]]
        );
        Ok(())
    }

    /// AC-12.6d-2.
    #[tokio::test(start_paused = true)]
    async fn ac_12_6d_2_cancel_is_not_logged() -> anyhow::Result<()> {
        let classifier = scripted(&["lights_on"]);
        let (log, conversation) =
            logging_with(&Arc::default(), classifier, Arc::default(), Duration::ZERO);
        let _ = conversation
            .handle("turn on the lights", on_satellite())
            .await?;
        let _ = conversation.handle("never mind", on_satellite()).await?;
        assert_eq!(written(&log).await.len(), 1, "the cancel was logged");
        Ok(())
    }

    /// The writer task ends only after it runs its queued messages, so a shutdown loses none.
    #[tokio::test(start_paused = true)]
    async fn writer_ends_after_its_queued_messages() -> anyhow::Result<()> {
        let log = Arc::new(FakeLog::default());
        let (writer, task) = start_writer(Arc::clone(&log) as _);
        writer.send(Write::Append(
            Box::new(lights_record(String::new(), Vec::new())),
            None,
        ))?;
        drop(writer);
        task.await?;
        assert_eq!(written(&log).await.len(), 1);
        Ok(())
    }

    /// AC-11.4-4. The answer comes in the next hour, so a count of it would add a bucket.
    #[tokio::test(start_paused = true)]
    async fn ac_11_4_4_area_answer_does_not_count() -> anyhow::Result<()> {
        let (clock, conversation) = at("2026-01-05T08:59:55-06:00", &["lights_on"]);
        let _ = conversation
            .handle("turn on the lights", on_satellite())
            .await?;
        *clock.0.lock().expect("no lock holder panics") = "2026-01-05T09:00:05-06:00".parse()?;
        let _ = conversation.handle("the kitchen", on_satellite()).await?;
        assert_eq!(open_dialogs(&conversation), BTreeMap::new());
        assert_eq!(observed(&conversation), [weekday("lights_on", 8)]);
        Ok(())
    }

    /// Opens a System Two dialog on the satellite of `conversation` at the Unix epoch.
    fn open_llm(conversation: &Conversation) {
        let pending = Pending::Llm {
            response_id: "response".to_owned(),
            call_id: "call".to_owned(),
        };
        let key = Key(SATELLITE.to_owned());
        conversation
            .queues
            .open(key, pending, Timestamp::UNIX_EPOCH);
    }

    /// AC-10.5b-1.
    #[tokio::test(start_paused = true)]
    async fn ac_10_5b_1_cancel_stops_the_system_two_job() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::default(), Arc::new(FakeReasoner::default()));
        reasoner.script(vec![Scripted::Sentence("One."), Scripted::Call(call())]);
        let (_cache, _changes, conversation) =
            still_with(&home, "idle", Arc::<FakeClassifier>::default(), reasoner);
        let (filler, job) = (chosen("filler", 0), Job::Llm("plan dinner".to_owned()));
        let job = work(
            &conversation,
            Decision::Defer { filler, job },
            Some(SATELLITE),
        )?;
        open_llm(&conversation);
        let cancelled = conversation.handle("never mind", on_satellite()).await?;
        assert_eq!(cancelled.text, "Okay.");
        job.await?;
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// Runs `after` while the satellite of `cache` is busy for 1 s, then idle, and checks that
    /// `home` asks nothing while it is busy.
    async fn busy_then_idle(
        home: &FakeHome,
        cache: &watch::Sender<StateCache>,
        after: Work,
    ) -> anyhow::Result<()> {
        let idle = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(asks(home), [] as [&str; 0], "a question came while busy");
            set(cache, "idle");
        };
        tokio::join!(after, idle).0
    }

    /// AC-10.6-3.
    #[tokio::test(start_paused = true)]
    async fn ac_10_6_3_question_asks_when_idle_and_opens_an_llm_dialog() -> anyhow::Result<()> {
        let (home, reasoner) = (
            Arc::new(FakeHome::default()),
            Arc::new(FakeReasoner::default()),
        );
        reasoner.script(vec![Scripted::Ask("How many people?")]);
        let classifier = scripted(&["unknown"]);
        let (cache, _changes, conversation) = still_with(&home, "responding", classifier, reasoner);
        let handled = conversation.handle("plan dinner", on_satellite()).await?;
        let after = handled.after.ok_or_else(|| anyhow::anyhow!("no after"))?;
        busy_then_idle(&home, &cache, after).await?;
        assert_eq!(asks(&home), ["How many people?"]);
        let dialog = &open_dialogs(&conversation)[&Key(SATELLITE.to_owned())];
        assert!(matches!(dialog.pending, Pending::Llm { .. }), "{dialog:?}");
        Ok(())
    }

    /// A System Two question that fails gives a `failure` announce with the new generation.
    #[tokio::test(start_paused = true)]
    async fn failed_question_announces_failure() -> anyhow::Result<()> {
        let (home, reasoner) = (
            Arc::new(FakeHome::default()),
            Arc::new(FakeReasoner::default()),
        );
        reasoner.script(vec![Scripted::Ask("How many people?")]);
        let classifier = scripted(&["unknown"]);
        let (_cache, _changes, conversation) = still_with(&home, "idle", classifier, reasoner);
        let handled = conversation.handle("plan dinner", on_satellite()).await?;
        drop(home.delay());
        handled
            .after
            .ok_or_else(|| anyhow::anyhow!("no after"))?
            .await?;
        assert_eq!(announces(&home), ["Failed."]);
        Ok(())
    }

    /// Without a satellite, a System Two question is the reply, and its dialog has the key of the
    /// conversation.
    #[tokio::test(start_paused = true)]
    async fn question_without_a_satellite_is_the_reply() -> anyhow::Result<()> {
        let reasoner = Arc::new(FakeReasoner::default());
        reasoner.script(vec![Scripted::Ask("How many people?")]);
        let classifier = scripted(&["unknown"]);
        let (_cache, _changes, conversation) =
            still_with(&Arc::default(), "idle", classifier, reasoner);
        let context = Context {
            conversation_id: Some("chat".to_owned()),
            ..Context::default()
        };
        let handled = conversation.handle("plan dinner", context).await?;
        assert_eq!(handled.text, "How many people?");
        let dialog = &open_dialogs(&conversation)[&Key("chat".to_owned())];
        assert!(matches!(dialog.pending, Pending::Llm { .. }), "{dialog:?}");
        Ok(())
    }

    /// The house, the reasoner and the conversation after "plan dinner" and each of `answers` on
    /// the idle satellite, with the work of each reply done, when the classifier gives `unknown`
    /// and the reasoner gives each of `scripts` in order.
    async fn dinner(
        scripts: Vec<Vec<Scripted>>,
        answers: &[&str],
    ) -> anyhow::Result<(Arc<FakeHome>, Arc<FakeReasoner>, Conversation)> {
        let (home, reasoner) = (
            Arc::new(FakeHome::default()),
            Arc::new(FakeReasoner::default()),
        );
        for steps in scripts {
            reasoner.script(steps);
        }
        let classifier = scripted(&vec!["unknown"; answers.len() + 1]);
        let (_cache, _changes, conversation) =
            still_with(&home, "idle", classifier, Arc::clone(&reasoner));
        let texts = ["plan dinner"].into_iter().chain(answers.iter().copied());
        for text in texts {
            if let Some(after) = conversation.handle(text, on_satellite()).await?.after {
                after.await?;
            }
        }
        Ok((home, reasoner, conversation))
    }

    /// AC-10.6b-3.
    #[tokio::test(start_paused = true)]
    async fn ac_10_6b_3_answer_gives_a_filler_before_system_two() -> anyhow::Result<()> {
        let reasoner = Arc::new(FakeReasoner::default());
        let classifier = scripted(&["unknown"]);
        let (_cache, _changes, conversation) =
            still_with(&Arc::default(), "idle", classifier, Arc::clone(&reasoner));
        open_llm(&conversation);
        let handled = conversation.handle("four", on_satellite()).await?;
        assert_eq!(handled.text, "One moment.");
        assert_eq!(
            reasoner.questions(),
            [] as [&str; 0],
            "System Two came first"
        );
        handled
            .after
            .ok_or_else(|| anyhow::anyhow!("no after"))?
            .await?;
        assert_eq!(reasoner.answered(), [Some("call".to_owned())]);
        Ok(())
    }

    /// AC-10.6b-4.
    #[tokio::test(start_paused = true)]
    async fn ac_10_6b_4_three_questions_then_the_answer() -> anyhow::Result<()> {
        let questions = ["How many?", "When?", "Where?"];
        let mut scripts: Vec<Vec<Scripted>> =
            questions.map(|text| vec![Scripted::Ask(text)]).into();
        scripts.push(vec![Scripted::Sentence("Dinner is planned.")]);
        let (home, reasoner, _) = dinner(scripts, &["four", "seven", "home"]).await?;
        let calls = home.calls();
        let services: Vec<&str> = calls.iter().map(|call| call.service.as_str()).collect();
        let ask = "start_conversation";
        assert_eq!(services, [ask, ask, ask, "announce"]);
        assert_eq!(asks(&home), questions);
        assert_eq!(announces(&home), ["Dinner is planned."]);
        let answered = questions.map(|text| Some(text.to_owned()));
        assert_eq!(reasoner.answered()[1..], answered);
        Ok(())
    }

    /// AC-10.6b-5.
    #[tokio::test(start_paused = true)]
    async fn ac_10_6b_5_more_than_max_turns_questions_fail() -> anyhow::Result<()> {
        let scripts = (0..4).map(|_| vec![Scripted::Ask("How many?")]).collect();
        let (home, _, conversation) = dinner(scripts, &["four", "four", "four"]).await?;
        assert_eq!(asks(&home).len(), 3);
        assert_eq!(announces(&home), ["Failed."]);
        assert_eq!(open_dialogs(&conversation), BTreeMap::new());
        Ok(())
    }

    /// AC-10.6-7.
    #[tokio::test(start_paused = true)]
    async fn ac_10_6_7_cancel_ends_the_system_two_dialog() -> anyhow::Result<()> {
        let scripts = vec![vec![Scripted::Ask("How many?")]];
        let (home, reasoner, conversation) = dinner(scripts, &["cancel"]).await?;
        assert_eq!(reasoner.questions(), ["plan dinner"]);
        assert_eq!(asks(&home), ["How many?"]);
        assert_eq!(open_dialogs(&conversation), BTreeMap::new());
        Ok(())
    }

    /// A System Two job on the satellite in the state `value` whose reasoner gives `steps`: its
    /// house, hot cache, reasoner and work.
    fn reasoning(value: &str, steps: Vec<Scripted>) -> anyhow::Result<Reasoning> {
        plugged(value, steps, Vec::new())
    }

    /// The plugin registry of `plugins` with the `[plugins]` of `jarvis.toml` at the Unix epoch.
    fn registry(plugins: Vec<Arc<dyn Plugin>>) -> Arc<Plugins> {
        let config = crate::Config::parse(include_str!("../../jarvis.toml")).expect("valid");
        let clock = Arc::new(FakeClock(Timestamp::UNIX_EPOCH));
        Arc::new(Plugins::new(config.plugins, clock, plugins))
    }

    /// `reasoning` with the plugin registry of `plugins`.
    fn plugged(
        value: &str,
        steps: Vec<Scripted>,
        plugins: Vec<Arc<dyn Plugin>>,
    ) -> anyhow::Result<Reasoning> {
        let (home, reasoner) = (Arc::default(), Arc::new(FakeReasoner::default()));
        reasoner.script(steps);
        let classifier = Arc::new(FakeClassifier::default());
        let (cache, _, mut conversation) =
            still_with(&home, value, classifier, Arc::clone(&reasoner));
        conversation.two.plugins = registry(plugins);
        let (filler, job) = (chosen("filler", 0), Job::Llm("tell me".to_owned()));
        let defer = Decision::Defer { filler, job };
        Ok((
            home,
            cache,
            reasoner,
            work(&conversation, defer, Some(SATELLITE))?,
        ))
    }

    /// AC-7.5-2.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5_2_two_sentences_give_two_announces_in_order() -> anyhow::Result<()> {
        let steps = vec![Scripted::Sentence("One."), Scripted::Sentence("Two.")];
        let (home, _cache, _, work) = reasoning("idle", steps)?;
        work.await?;
        assert_eq!(announces(&home), ["One.", "Two."]);
        Ok(())
    }

    /// AC-7.5-3.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5_3_first_announce_starts_margin_after_idle() -> anyhow::Result<()> {
        let (home, cache, _, work) = reasoning("responding", vec![Scripted::Sentence("One.")])?;
        let (start, busy_for) = (Instant::now(), Duration::from_millis(1500));
        let idle = async {
            tokio::time::sleep(busy_for).await;
            set(&cache, "idle");
        };
        tokio::join!(work, idle).0?;
        assert!(
            Instant::now() - start >= busy_for + MARGIN,
            "it started early"
        );
        assert_eq!(announces(&home), ["One."]);
        Ok(())
    }

    /// AC-7.5-5.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5_5_answer_error_announces_failure() -> anyhow::Result<()> {
        let (home, _cache, _, work) = reasoning("idle", vec![Scripted::Error("broken")])?;
        work.await?;
        assert_eq!(announces(&home), ["Failed."]);
        Ok(())
    }

    /// AC-7.5-9.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5_9_sentence_is_announced_while_the_reasoner_waits() -> anyhow::Result<()> {
        let wait = Duration::from_secs(1);
        let steps = vec![Scripted::Sentence("One."), Scripted::Wait(wait)];
        let (home, _cache, _, work) = reasoning("idle", steps)?;
        let waiting = async {
            tokio::time::sleep(wait / 2).await;
            assert_eq!(announces(&home), ["One."], "no announce during the wait");
        };
        tokio::join!(work, waiting).0
    }

    /// AC-7.5-10.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5_10_no_step_within_timeout_announces_failure() -> anyhow::Result<()> {
        let start = Instant::now();
        let (home, _cache, _, work) = reasoning("idle", vec![Scripted::Wait(TIMEOUT * 2)])?;
        work.await?;
        assert_eq!(Instant::now() - start, TIMEOUT + MARGIN, "no timeout");
        assert_eq!(announces(&home), ["Failed."]);
        Ok(())
    }

    /// AC-7.5b-1.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5b_1_call_reaches_home_before_the_next_step() -> anyhow::Result<()> {
        let steps = vec![Scripted::Call(call()), Scripted::Sentence("One.")];
        let (home, _cache, _, work) = reasoning("idle", steps)?;
        let gate = home.delay();
        let waiting = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(home.calls(), [call()], "a step came before the call ended");
            gate.send(())
        };
        let (done, sent) = tokio::join!(work, waiting);
        done?;
        sent.map_err(|()| anyhow::anyhow!("the call ended early"))?;
        assert_eq!(home.calls()[0], call());
        assert_eq!(announces(&home), ["One."]);
        Ok(())
    }

    /// The `openai.allowed_domains` of the tests.
    const ALLOWED: [&str; 6] = [
        "light",
        "switch",
        "fan",
        "media_player",
        "climate",
        "calendar",
    ];

    /// Makes sure that the System Two `call` makes no call and gets "not permitted".
    async fn not_permitted(call: ServiceCall) -> anyhow::Result<()> {
        let (home, _cache, reasoner, work) = reasoning("idle", vec![Scripted::Call(call)])?;
        work.await?;
        assert_eq!(home.calls(), []);
        assert_eq!(reasoner.results(), ["not permitted"]);
        Ok(())
    }

    /// AC-7.5b-2.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5b_2_lock_domain_is_not_permitted() -> anyhow::Result<()> {
        not_permitted(service("lock", "unlock", "lock.front_door")).await
    }

    /// AC-7.5b-3.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5b_3_lock_target_is_not_permitted() -> anyhow::Result<()> {
        not_permitted(service("light", "turn_on", "lock.front_door")).await
    }

    /// A newer request on the satellite stops the calls of an older answer.
    #[tokio::test(start_paused = true)]
    async fn newer_request_stops_the_calls_of_an_older_answer() -> anyhow::Result<()> {
        let (home, reasoner) = (
            Arc::new(FakeHome::default()),
            Arc::new(FakeReasoner::default()),
        );
        reasoner.script(vec![Scripted::Call(call())]);
        let classifier = Arc::new(FakeClassifier::default());
        let (_cache, _changes, conversation) = still_with(&home, "idle", classifier, reasoner);
        let (filler, job) = (chosen("filler", 0), Job::Llm("tell me".to_owned()));
        let old = work(
            &conversation,
            Decision::Defer { filler, job },
            Some(SATELLITE),
        )?;
        let _ = conversation.queues.next_generation(SATELLITE);
        old.await?;
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// A target key in the data would add targets that the checks do not see.
    #[tokio::test(start_paused = true)]
    async fn target_key_in_data_is_not_permitted() -> anyhow::Result<()> {
        let mut call = call();
        call.data.insert("area_id".to_owned(), "kitchen".into());
        not_permitted(call).await
    }

    /// Adds `entity` to `cache` with the state of the satellite.
    fn add(cache: &watch::Sender<StateCache>, entity: &str) {
        cache.send_modify(|cache| {
            let mut state = State::clone(&cache.states[SATELLITE]);
            state.entity_id = entity.to_owned();
            cache.states.insert(Arc::from(entity), Arc::new(state));
        });
    }

    /// AC-7.5b-4.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5b_4_read_service_returns_response_data() -> anyhow::Result<()> {
        let events = service("calendar", "get_events", "calendar.alex");
        let light = ServiceCall {
            return_response: true,
            ..call()
        };
        let steps = vec![Scripted::Call(events.clone()), Scripted::Call(light)];
        let (home, cache, reasoner, work) = reasoning("idle", steps)?;
        add(&cache, "calendar.alex");
        let data = serde_json::json!({ "calendar.alex": { "events": [] } });
        home.respond(data.clone());
        work.await?;
        let read = ServiceCall {
            return_response: true,
            ..events
        };
        assert_eq!(home.calls(), [read, call()]);
        let result = format!("{:?}", Ok::<_, ()>(Some(Ok::<_, ()>(Some(data)))));
        assert_eq!(reasoner.results()[0], result);
        Ok(())
    }

    /// AC-7.6-4.
    #[tokio::test(start_paused = true)]
    async fn ac_7_6_4_states_come_from_the_hot_cache() -> anyhow::Result<()> {
        let steps = vec![Scripted::States("Garage"), Scripted::States("attic")];
        let (home, _cache, reasoner, work) = reasoning("idle", steps)?;
        work.await?;
        assert_eq!(home.calls(), []);
        let light = serde_json::json!([
            { "name": "Garage Light", "entity_id": "switch.garage_light", "state": "off" },
        ]);
        let states = format!("{:?}", Ok::<_, ()>(Some(Ok::<_, ()>(Some(light)))));
        assert_eq!(reasoner.results(), [states, "unknown area".to_owned()]);
        Ok(())
    }

    /// The test plugin with `result` scripted, and a System Two job on an idle satellite whose
    /// reasoner gives a call of it with `when = today` and then `more`.
    fn plugin_job(
        result: anyhow::Result<Value>,
        more: Vec<Scripted>,
    ) -> anyhow::Result<(Arc<FakePlugin>, Reasoning)> {
        let plugin = Arc::new(FakePlugin::new("get_test"));
        plugin.script(result);
        let mut steps = vec![Scripted::Plugin(today("get_test"))];
        steps.extend(more);
        let reasoning = plugged("idle", steps, vec![Arc::clone(&plugin) as Arc<dyn Plugin>])?;
        Ok((plugin, reasoning))
    }

    /// AC-17.2-4.
    #[tokio::test(start_paused = true)]
    async fn ac_17_2_4_plugin_step_fetches_with_the_hot_cache_config() -> anyhow::Result<()> {
        let result = serde_json::json!({ "high": 72 });
        let (plugin, (home, _cache, reasoner, work)) = plugin_job(Ok(result.clone()), Vec::new())?;
        work.await?;
        let fetches = plugin.fetches();
        assert_eq!(fetches.len(), 1, "{fetches:?}");
        assert_eq!(fetches[0].1, house().config);
        assert_eq!(home.calls(), []);
        let sent = format!("{:?}", Ok::<_, ()>(Some(Ok::<_, ()>(Some(result)))));
        assert_eq!(reasoner.results(), [sent]);
        Ok(())
    }

    /// AC-17.2-5.
    #[tokio::test(start_paused = true)]
    async fn ac_17_2_5_plugin_error_is_the_result_and_the_answer_goes_on() -> anyhow::Result<()> {
        let error = Err(anyhow::anyhow!("server down"));
        let more = vec![Scripted::Sentence("One.")];
        let (_plugin, (home, _cache, reasoner, work)) = plugin_job(error, more)?;
        work.await?;
        assert_eq!(reasoner.results(), ["server down"]);
        assert_eq!(announces(&home), ["One."]);
        Ok(())
    }

    /// The text of `handle` for `text` on `home` from the kitchen device with no satellite, when
    /// the classifier gives `label`, the reasoner gives `steps` and `get_weather` gives
    /// `{ sky: sunny }`.
    async fn typed(
        label: &str,
        text: &str,
        home: &Arc<FakeHome>,
        steps: Vec<Scripted>,
    ) -> anyhow::Result<String> {
        let reasoner = Arc::new(FakeReasoner::default());
        reasoner.script(steps);
        let (_cache, _changes, mut conversation) =
            still_with(home, "idle", classifier(Some(label)), reasoner);
        weather(&mut conversation, Ok(serde_json::json!({ "sky": "sunny" })));
        let context = Context {
            device_id: Some(KITCHEN.to_owned()),
            ..Context::default()
        };
        Ok(conversation.handle(text, context).await?.text)
    }

    /// AC-7.5c-1.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5c_1_no_satellite_returns_the_sentences() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let steps = vec![Scripted::Sentence("One."), Scripted::Sentence("Two.")];
        let text = typed("unknown", "tell me a joke", &home, steps).await?;
        assert_eq!(text, "One. Two.");
        assert_eq!(announces(&home), [] as [&str; 0]);
        Ok(())
    }

    /// AC-7.5c-2.
    #[tokio::test(start_paused = true)]
    async fn ac_7_5c_2_no_satellite_returns_the_fetch_answer() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let text = typed("weather", "what is the weather like", &home, Vec::new()).await?;
        assert_eq!(text, "It is sunny.");
        Ok(())
    }

    /// A conversation with the pools of `responses.toml`, a classifier that gives `start_training`
    /// `count` times and a new trigger, and the trainer of the trigger.
    fn training(count: usize) -> anyhow::Result<(Conversation, Arc<FakeTrainer>)> {
        let classifier = scripted(&vec!["start_training"; count]);
        let home = Arc::new(FakeHome::default());
        let (_cache, _changes, conversation) =
            still_with(&home, "idle", classifier, Arc::default());
        let catalog = crate::load_catalog(Path::new("intents.toml"))?;
        let pools = crate::load_pools(Path::new("responses.toml"), &catalog)?;
        let pools = Arc::new(ArcSwap::from_pointee(pools));
        let (trigger, trainer) = fakes::trigger(Path::new("unused"));
        let recorder = Recorder {
            trigger,
            ..conversation.recorder.clone()
        };
        let conversation = Conversation {
            pools,
            recorder,
            ..conversation
        };
        Ok((conversation, trainer))
    }

    /// The reply to "start training" from the satellite after each task runs until it waits.
    async fn start_training(conversation: &Conversation) -> anyhow::Result<String> {
        let Handled { text, .. } = conversation
            .handle("start training", on_satellite())
            .await?;
        tokio::time::sleep(Duration::from_millis(1)).await;
        Ok(text)
    }

    /// AC-13.11-1.
    #[tokio::test(start_paused = true)]
    async fn ac_13_11_1_start_training_replies_and_starts_a_run() -> anyhow::Result<()> {
        let (conversation, trainer) = training(1)?;
        let text = start_training(&conversation).await?;
        assert_eq!(text, "I will start training now.");
        assert_eq!(trainer.calls.lock().expect("no test panics").len(), 1);
        Ok(())
    }

    /// AC-13.11-2.
    #[tokio::test(start_paused = true)]
    async fn ac_13_11_2_active_run_replies_busy() -> anyhow::Result<()> {
        let (conversation, trainer) = training(2)?;
        let closed = trainer.gate.lock().await;
        let _first = start_training(&conversation).await?;
        let text = start_training(&conversation).await?;
        assert_eq!(text, "Training is already running.");
        let calls = trainer.calls.lock().expect("no test panics").len();
        assert_eq!(calls, 1, "a second run started");
        drop(closed);
        Ok(())
    }

    /// The announces after a conversation with an idle satellite and the catalog and pools of
    /// `intents.toml` and `responses.toml` handles `text` from the kitchen satellite, when the
    /// classifier gives `label` and the plugin `plugin` gives `result`.
    async fn announced(
        label: &str,
        plugin: &str,
        result: Value,
        text: &str,
    ) -> anyhow::Result<Vec<String>> {
        let home = Arc::new(FakeHome::default());
        let classifier = classifier(Some(label));
        let (_cache, _changes, mut conversation) =
            still_with(&home, "idle", classifier, Arc::default());
        with_plugin(&mut conversation, plugin, Ok(result));
        spoken(conversation, text).await?;
        Ok(announces(&home))
    }

    /// The reply after `conversation` with the pools of `responses.toml` handles `text` from the
    /// kitchen satellite and its work ends.
    async fn spoken(mut conversation: Conversation, text: &str) -> anyhow::Result<String> {
        let catalog = crate::load_catalog(Path::new("intents.toml"))?;
        let pools = crate::load_pools(Path::new("responses.toml"), &catalog)?;
        conversation.pools = Arc::new(ArcSwap::from_pointee(pools));
        let context = Context {
            device_id: Some(KITCHEN.to_owned()),
            satellite_id: Some(SATELLITE.to_owned()),
            ..Context::default()
        };
        let Handled { text, after } = conversation.handle(text, context).await?;
        after.ok_or_else(|| anyhow::anyhow!("no after"))?.await?;
        Ok(text)
    }

    /// AC-17.4-5.
    #[tokio::test(start_paused = true)]
    async fn ac_17_4_5_weather_announces_the_forecast() -> anyhow::Result<()> {
        let forecast = serde_json::json!({
            "condition": "partly cloudy", "high": 72, "low": 54, "precipitation_chance": 20
        });
        let text = "what is the weather like";
        let announces = announced("weather", "get_weather", forecast, text).await?;
        let answer = "Today will be partly cloudy, with a high of 72 degrees.";
        assert_eq!(announces, [answer]);
        Ok(())
    }

    /// The announces of a `new_shows` request when `get_new_shows` gives `added` and `on_deck`.
    async fn new_shows(added: &[&str], on_deck: &[&str]) -> anyhow::Result<Vec<String>> {
        let shows = serde_json::json!({ "added": added, "on_deck": on_deck });
        let text = "are there any new shows";
        announced("new_shows", "get_new_shows", shows, text).await
    }

    /// AC-18.12-2.
    #[tokio::test(start_paused = true)]
    async fn ac_18_12_2_new_shows_announces_the_added_and_continued_shows() -> anyhow::Result<()> {
        let answer = "New on Plex: Bluey. You can continue The Office, Severance.";
        let announces = new_shows(&["Bluey"], &["The Office", "Severance"]).await?;
        assert_eq!(announces, [answer]);
        Ok(())
    }

    /// AC-18.12-3.
    #[tokio::test(start_paused = true)]
    async fn ac_18_12_3_no_new_shows_announces_nothing_new() -> anyhow::Result<()> {
        let answer = "Nothing new was added to Plex in the last day.";
        assert_eq!(new_shows(&[], &[]).await?, [answer]);
        Ok(())
    }

    /// The speaker of the kitchen satellite.
    const SPEAKER: &str = "media_player.carson_kitchen";

    /// The config entry of Music Assistant in the tests.
    const ENTRY: Option<&str> = Some("music_assistant");

    /// The reply and the calls of `home` after a conversation with the catalog of `intents.toml`
    /// handles "play `media`" from the kitchen satellite, when the classifier gives `label` with
    /// the slot `media` and [`SPEAKER`] has the config entry `entry`.
    async fn played(
        home: &Arc<FakeHome>,
        label: &str,
        media: &str,
        entry: Option<&str>,
    ) -> anyhow::Result<(String, Vec<ServiceCall>)> {
        let classifier = Arc::new(FakeClassifier::default());
        let (name, value) = ("media".to_owned(), media.to_owned());
        let (ranked, slots) = (vec![(label.to_owned(), 0.9)], vec![Slot { name, value }]);
        classifier.script(Prediction { ranked, slots });
        let (cache, _changes, conversation) = still_with(home, "idle", classifier, Arc::default());
        cache.send_modify(|cache| set_entry(cache, entry));
        let reply = spoken(conversation, &format!("play {media}")).await?;
        Ok((reply, home.calls()))
    }

    /// Sets the config entry of [`SPEAKER`] in `cache` to `entry`.
    fn set_entry(cache: &mut StateCache, entry: Option<&str>) {
        let mut entities = Arc::make_mut(&mut cache.entities).iter_mut();
        let speaker = entities.find(|entity| entity.entity_id.0 == SPEAKER);
        speaker.expect("the house has it").config_entry_id = entry.map(str::to_owned);
    }

    /// The `music_assistant` call of `service` on `target` with `data`, with the response data of
    /// a search.
    fn music(service: &str, target: &[&str], data: Value) -> ServiceCall {
        ServiceCall {
            domain: "music_assistant".to_owned(),
            service: service.to_owned(),
            target: target.iter().map(|&entity| entity.to_owned()).collect(),
            data: serde_json::from_value(data).expect("the data is an object"),
            return_response: service == "search",
        }
    }

    /// The search with `data` and the `play_media` call of [`SPEAKER`] with the `uri` and the
    /// `media_type` of `item`.
    fn searched(data: Value, item: &Value) -> [ServiceCall; 2] {
        let play = json!({ "media_id": item["uri"], "media_type": item["media_type"] });
        [
            music("search", &[], data),
            music("play_media", &[SPEAKER], play),
        ]
    }

    /// The library playlist "Hip Hop".
    fn hip_hop() -> Value {
        json!({ "media_type": "playlist", "uri": "library://playlist/82", "name": "Hip Hop" })
    }

    /// AC-22.3-1. Replaces AC-18.13-5.
    #[tokio::test(start_paused = true)]
    async fn ac_22_3_1_playlist_plays_shuffled() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        home.respond_next(json!({ "playlists": [hip_hop()] }));
        let (reply, calls) = played(&home, "play_music", "hip hop", ENTRY).await?;
        assert_eq!(reply, "Playing hip hop.");
        let search = json!({ "config_entry_id": "music_assistant", "name": "hip hop",
            "media_type": ["playlist"], "library_only": true });
        let [search, play] = searched(search, &hip_hop());
        assert_eq!(calls, [search, shuffle_set(SPEAKER, true), play]);
        Ok(())
    }

    /// AC-22.3-2.
    #[tokio::test(start_paused = true)]
    async fn ac_22_3_2_album_plays_in_order() -> anyhow::Result<()> {
        let uri = "library://album/3";
        let abbey_road = json!({ "media_type": "album", "uri": uri, "name": "Abbey Road" });
        let calls = second_played("abbey road", json!({ "albums": [abbey_road] })).await?;
        let play = json!({ "media_id": uri, "media_type": "album" });
        let plays = [
            shuffle_set(SPEAKER, false),
            music("play_media", &[SPEAKER], play),
        ];
        assert_eq!(calls[2..], plays);
        Ok(())
    }

    /// AC-22.3-3.
    #[tokio::test(start_paused = true)]
    async fn ac_22_3_3_other_matches_and_intents_keep_the_shuffle() -> anyhow::Result<()> {
        let karma_police = track("Karma Police", "library://track/4", "Radiohead");
        let artist = "library://artist/5";
        let mut played_calls = vec![
            artist_played("radiohead", "Radiohead", artist, karma_police.clone()).await?,
            second_played("karma police", json!({ "tracks": [karma_police] })).await?,
            second_played("radiohead", json!({})).await?,
        ];
        for label in ["play_radio", "queue_music"] {
            played_calls.push(played(&Arc::default(), label, "radiohead", ENTRY).await?.1);
        }
        for calls in played_calls {
            let shuffled = calls.iter().any(|call| call.service == "shuffle_set");
            assert!(!shuffled, "a shuffle call: {calls:?}");
        }
        Ok(())
    }

    /// AC-22.3-4.
    #[tokio::test(start_paused = true)]
    async fn ac_22_3_4_failed_shuffle_plays_nothing_and_announces_failure() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        home.respond_next(json!({ "playlists": [hip_hop()] }));
        // The search passes, and the shuffle call fails.
        let _ = home.delay().send(());
        drop(home.delay());
        let (_, calls) = played(&home, "play_music", "hip hop", ENTRY).await?;
        let services: Vec<&str> = calls.iter().map(|call| call.service.as_str()).collect();
        assert_eq!(services, ["search", "shuffle_set", "announce"]);
        assert_eq!(announces(&home), ["Sorry, I could not do that."]);
        Ok(())
    }

    /// The calls of "play `media`" when the first search gives no match and the second gives
    /// `results`.
    async fn second_played(media: &str, results: Value) -> anyhow::Result<Vec<ServiceCall>> {
        let home = Arc::new(FakeHome::default());
        home.respond_next(json!({ "playlists": [] }));
        home.respond_next(results);
        Ok(played(&home, "play_music", media, ENTRY).await?.1)
    }

    /// AC-18.13-6.
    #[tokio::test(start_paused = true)]
    async fn ac_18_13_6_no_playlist_plays_the_artist_of_the_name() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let uri = "spotify--x7LaiKmM://artist/4Z8W4fKeB5YxbusRsdQVPb";
        let radiohead = json!({ "media_type": "artist", "uri": uri, "name": "Radiohead" });
        home.respond_next(json!({ "playlists": [] }));
        home.respond_next(json!({ "artists": [radiohead] }));
        let (_, calls) = played(&home, "play_music", "radiohead", ENTRY).await?;
        let search = json!({ "config_entry_id": "music_assistant", "name": "radiohead",
            "media_type": ["artist", "album", "track"] });
        assert_eq!(calls[1..], searched(search, &radiohead));
        Ok(())
    }

    /// AC-18.13-7.
    #[tokio::test(start_paused = true)]
    async fn ac_18_13_7_no_match_failed_search_or_no_entry_plays_the_name() -> anyhow::Result<()> {
        let unmatched = Arc::new(FakeHome::default());
        let creep = json!({ "media_type": "track", "uri": "library://track/1", "name": "Creep" });
        unmatched.respond(json!({ "tracks": [creep] }));
        let (failed, garbled) = (Arc::new(FakeHome::default()), Arc::new(FakeHome::default()));
        drop(failed.delay());
        garbled.respond(json!("busy"));
        let unconfigured = (Arc::new(FakeHome::default()), None);
        let homes = [
            (unmatched, ENTRY),
            (failed, ENTRY),
            (garbled, ENTRY),
            unconfigured,
        ];
        for (home, entry) in homes {
            plays_the_name(&home, entry).await?;
        }
        Ok(())
    }

    /// Checks that the last call of `home` after "play radiohead" with `entry` plays the name.
    async fn plays_the_name(home: &Arc<FakeHome>, entry: Option<&str>) -> anyhow::Result<()> {
        let play = music("play_media", &[SPEAKER], json!({ "media_id": "radiohead" }));
        let (_, calls) = played(home, "play_music", "radiohead", entry).await?;
        assert_eq!(calls.last(), Some(&play), "{entry:?}");
        Ok(())
    }

    /// AC-18.13-8.
    #[tokio::test(start_paused = true)]
    async fn ac_18_13_8_radio_and_queue_make_no_search() -> anyhow::Result<()> {
        for label in ["play_radio", "queue_music"] {
            let home = Arc::new(FakeHome::default());
            let (_, calls) = played(&home, label, "radiohead", ENTRY).await?;
            let services: Vec<&str> = calls.iter().map(|call| call.service.as_str()).collect();
            assert_eq!(services, ["play_media"], "{label}");
        }
        Ok(())
    }

    /// The titles of AC-18.9-10, AC-18.19c-2 to AC-18.19c-5, AC-18.19d-1 and AC-18.19d-2, with
    /// their keys.
    fn titles() -> Vec<Title> {
        let movies = ["The Matrix", "Fargo"].map(|name| fakes::title(name, "movie"));
        let shows = ["VisionQuest", "Bluey", "The Office (US)", "Fargo"];
        let shows = shows.map(|name| fakes::title(name, "show"));
        let keys = ["1", "2", "10", "11", "12", "13"].map(str::to_owned);
        let titles = movies.into_iter().chain(shows).zip(keys);
        titles.map(|(title, key)| Title { key, ..title }).collect()
    }

    /// The prediction of `label` with `probability` and the slot `slot` with `value`.
    fn predicted(label: &str, probability: f32, (slot, value): (&str, &str)) -> Prediction {
        let ranked = vec![(label.to_owned(), probability)];
        let (name, value) = (slot.to_owned(), value.to_owned());
        let slots = vec![Slot { name, value }];
        Prediction { ranked, slots }
    }

    /// A conversation with the catalog and the pools of the repository and the title list
    /// `titles` on `home`, whose classifier gives `prediction`.
    fn watching(
        home: &Arc<FakeHome>,
        prediction: Prediction,
        titles: Vec<Title>,
    ) -> anyhow::Result<Conversation> {
        let classifier = Arc::new(FakeClassifier::default());
        classifier.script(prediction);
        let (_cache, _changes, mut conversation) =
            still_with(home, "idle", classifier, Arc::default());
        conversation.titles().store(Arc::new(titles));
        let catalog = crate::load_catalog(Path::new("intents.toml"))?;
        let pools = crate::load_pools(Path::new("responses.toml"), &catalog)?;
        conversation.pools = Arc::new(ArcSwap::from_pointee(pools));
        Ok(conversation)
    }

    /// The reply and the calls of `home` after a request from the kitchen satellite whose
    /// prediction is `prediction`, with the title list `titles` and the media library `library`.
    async fn watched_on(
        home: &Arc<FakeHome>,
        prediction: Prediction,
        titles: Vec<Title>,
        library: Arc<FakeLibrary>,
    ) -> anyhow::Result<(String, Vec<ServiceCall>)> {
        let conversation = watching(home, prediction, titles)?;
        conversation.set_library(library);
        let context = Context {
            device_id: Some(KITCHEN.to_owned()),
            satellite_id: Some(SATELLITE.to_owned()),
            ..Context::default()
        };
        let Handled { text, after } = conversation.handle("play it", context).await?;
        if let Some(after) = after {
            after.await?;
        }
        Ok((text, home.calls()))
    }

    /// The reply and the calls after a request from the kitchen satellite whose prediction is
    /// `label` with 0.9 and the slot `slot`, with the title list `titles`.
    async fn watched(
        label: &str,
        slot: (&str, &str),
        titles: Vec<Title>,
    ) -> anyhow::Result<(String, Vec<ServiceCall>)> {
        let prediction = predicted(label, 0.9, slot);
        watched_on(&Arc::default(), prediction, titles, Arc::default()).await
    }

    /// The calls that turn on the Apple TV, play `link` on it and press Select on its remote.
    fn plezy(link: &str) -> Vec<ServiceCall> {
        const TV: &str = "media_player.living_room";
        let mut play = service("media_player", "play_media", TV);
        let data = json!({ "media_content_type": "url", "media_content_id": link });
        play.data = serde_json::from_value(data).expect("the data is an object");
        let mut select = service("remote", "send_command", "remote.living_room");
        select.data = serde_json::from_value(json!({ "command": "select" })).expect("an object");
        vec![service("media_player", "turn_on", TV), play, select]
    }

    /// The services of `calls`, in order.
    fn services(calls: &[ServiceCall]) -> Vec<&str> {
        calls.iter().map(|call| call.service.as_str()).collect()
    }

    /// The prediction of `play_episode` with 0.9 and season 2, episode 5 of The Office.
    fn episode() -> Prediction {
        let mut prediction = predicted("play_episode", 0.9, ("show", "the office"));
        for (name, value) in [("season", "two"), ("episode", "five")] {
            let (name, value) = (name.to_owned(), value.to_owned());
            prediction.slots.push(Slot { name, value });
        }
        prediction
    }

    /// AC-18.19d-1.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19d_1_show_turns_on_the_tv_and_plays_the_next_episode() -> anyhow::Result<()> {
        let (reply, calls) = watched("tv_show", ("show", "vision quest"), titles()).await?;
        let replies = ["Putting VisionQuest on the TV.", "Playing VisionQuest."];
        assert!(replies.contains(&reply.as_str()), "{reply}");
        let link = "plezy://play?server=abc123&id=10&mode=next";
        assert_eq!(calls, plezy(link));
        Ok(())
    }

    /// AC-18.19c-2.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19c_2_select_comes_3_s_after_the_play() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let start = Instant::now();
        let shown = ("show", "vision quest");
        let (home_of, prediction) = (Arc::clone(&home), predicted("tv_show", 0.9, shown));
        let work = tokio::spawn(async move {
            watched_on(&home_of, prediction, titles(), Arc::default()).await
        });
        tokio::time::sleep(Duration::from_millis(2999)).await;
        assert_eq!(services(&home.calls()), ["turn_on", "play_media"]);
        assert_eq!(work.await??.1.len(), 3);
        assert_eq!(start.elapsed(), Duration::from_secs(3));
        Ok(())
    }

    /// AC-18.19d-2.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19d_2_each_title_plays_by_its_key_and_mode() -> anyhow::Result<()> {
        let (reply, _) = watched("tv_show", ("show", "the matrix"), titles()).await?;
        assert_eq!(reply, "Putting on The Matrix.");
        let requests = [
            ("tv_show", ("show", "the matrix"), "id=1"),
            ("play_movie", ("movie", "bluey"), "id=11&mode=next"),
            ("continue_show", ("show", "the office"), "id=12&mode=next"),
            ("tv_show", ("show", "fargo"), "id=13&mode=next"),
            ("play_movie", ("movie", "fargo"), "id=2"),
        ];
        for (label, slot, id) in requests {
            let (_, calls) = watched(label, slot, titles()).await?;
            let link = format!("plezy://play?server=abc123&{id}");
            assert_eq!(calls, plezy(&link), "{label} {slot:?}");
        }
        Ok(())
    }

    /// AC-18.19c-4.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19c_4_episode_plays_by_the_key_of_the_library() -> anyhow::Result<()> {
        let episodes = Mutex::new([Ok("1205".to_owned())].into());
        let library = Arc::new(FakeLibrary {
            episodes,
            ..FakeLibrary::default()
        });
        let home = Arc::default();
        let (_, calls) = watched_on(&home, episode(), titles(), Arc::clone(&library)).await?;
        let asked = library.asked.lock().expect("no lock holder panics").clone();
        assert_eq!(asked, [("12".to_owned(), 2, 5)]);
        assert_eq!(calls, plezy("plezy://play?server=abc123&id=1205"));
        Ok(())
    }

    /// AC-18.9-10.
    #[tokio::test(start_paused = true)]
    async fn ac_18_9_10_unknown_title_is_not_in_the_library() -> anyhow::Result<()> {
        let (reply, calls) = watched("tv_show", ("show", "jeopardy"), titles()).await?;
        let replies = [
            "That is not in the Plex library.",
            "I could not find that on Plex.",
        ];
        assert!(replies.contains(&reply.as_str()), "{reply}");
        assert_eq!(calls, []);
        Ok(())
    }

    /// AC-18.19c-5.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19c_5_missing_title_episode_or_failed_call_announces_failure()
    -> anyhow::Result<()> {
        let (_, calls) = watched("tv_show", ("show", "vision quest"), Vec::new()).await?;
        assert_eq!(services(&calls), ["announce"]);
        let home = Arc::default();
        let (_, calls) = watched_on(&home, episode(), titles(), Arc::default()).await?;
        assert_eq!(services(&calls), ["announce"]);
        assert_eq!(announces(&home), ["Sorry, I could not do that."]);
        let home = Arc::new(FakeHome::default());
        drop(home.delay());
        let prediction = predicted("tv_show", 0.9, ("show", "vision quest"));
        let (_, calls) = watched_on(&home, prediction, titles(), Arc::default()).await?;
        assert_eq!(services(&calls), ["turn_on", "announce"]);
        unclear_defers()
    }

    /// Checks that a `tv_show` prediction under the threshold gives `Defer` with `Job::Llm`.
    fn unclear_defers() -> anyhow::Result<()> {
        let unclear = predicted("tv_show", 0.5, ("show", "jeopardy"));
        let conversation = watching(&Arc::default(), unclear.clone(), titles())?;
        let (transcript, now) = ("play jeopardy".to_owned(), Timestamp::UNIX_EPOCH);
        let request = Request {
            transcript,
            area: None,
            now,
            address: None,
        };
        let decision = conversation.decide(&unclear, &request);
        let llm = matches!(
            decision,
            Decision::Defer {
                job: Job::Llm(_),
                ..
            }
        );
        assert!(llm, "{decision:?}");
        Ok(())
    }

    /// A conversation with the title list `titles` whose System Two answers call `play_on_tv`
    /// with `title`, with the registry of the test plugin, and that plugin.
    fn playing(
        home: &Arc<FakeHome>,
        title: &str,
        titles: Vec<Title>,
    ) -> anyhow::Result<(Conversation, Arc<FakeReasoner>, Arc<FakePlugin>)> {
        let mut conversation = watching(home, predicted("unknown", 1.0, ("show", "")), titles)?;
        let reasoner = Arc::new(FakeReasoner::default());
        let arguments = Map::from_iter([("title".to_owned(), Value::from(title))]);
        let plugin = PLAY_TOOL.to_owned();
        reasoner.script(vec![Scripted::Plugin(PluginCall { plugin, arguments })]);
        conversation.two.reasoner = Arc::clone(&reasoner) as _;
        let (plugin, plugins) = test_plugin(Vec::new());
        conversation.two.plugins = plugins;
        Ok((conversation, reasoner, plugin))
    }

    /// The calls of the System Two job of a request on the kitchen satellite whose answer calls
    /// `play_on_tv` with `title`, the tool result and the fetches of the test plugin.
    async fn tool_played(
        title: &str,
        titles: Vec<Title>,
    ) -> anyhow::Result<(Vec<ServiceCall>, Vec<String>, usize)> {
        let home = Arc::default();
        let (conversation, reasoner, plugin) = playing(&home, title, titles)?;
        let (filler, job) = (chosen("filler", 0), Job::Llm("tell me".to_owned()));
        work(
            &conversation,
            Decision::Defer { filler, job },
            Some(SATELLITE),
        )?
        .await?;
        Ok((home.calls(), reasoner.results(), plugin.fetches().len()))
    }

    /// AC-18.19g-1.
    #[test]
    fn ac_18_19g_1_play_tool_takes_one_title() {
        let tool = play_tool();
        assert_eq!(tool.name, "play_on_tv");
        let parameters = json!({
            "type": "object",
            "properties": { "title": { "type": "string" } },
            "required": ["title"],
            "additionalProperties": false,
        });
        assert_eq!(tool.parameters, parameters);
    }

    /// AC-18.19g-2.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19g_2_play_tool_plays_the_title_in_plezy() -> anyhow::Result<()> {
        let (calls, results, fetches) = tool_played("vision quest", titles()).await?;
        assert_eq!(calls, plezy("plezy://play?server=abc123&id=10&mode=next"));
        assert_eq!(fetches, 0);
        let result = json!({ "playing": "VisionQuest" });
        let sent = format!("{:?}", Ok::<_, ()>(Some(Ok::<_, ()>(Some(result)))));
        assert_eq!(results, [sent]);
        let (calls, _, _) = tool_played("the matrix", titles()).await?;
        assert_eq!(calls, plezy("plezy://play?server=abc123&id=1"));
        Ok(())
    }

    /// AC-18.19g-3.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19g_3_unknown_title_is_not_in_the_library() -> anyhow::Result<()> {
        let (calls, results, _) = tool_played("jeopardy", titles()).await?;
        assert_eq!(calls, []);
        let result = json!("not_in_library");
        let sent = format!("{:?}", Ok::<_, ()>(Some(Ok::<_, ()>(Some(result)))));
        assert_eq!(results, [sent]);
        Ok(())
    }

    /// AC-18.19g-4.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19g_4_empty_title_list_is_an_error() -> anyhow::Result<()> {
        let (calls, results, _) = tool_played("vision quest", Vec::new()).await?;
        assert_eq!(calls, []);
        assert!(results[0].contains("in the library"), "{results:?}");
        Ok(())
    }

    /// AC-18.19g-5.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19g_5_newer_request_stops_the_play() -> anyhow::Result<()> {
        let home = Arc::default();
        let (conversation, _, _) = playing(&home, "vision quest", titles())?;
        let (filler, job) = (chosen("filler", 0), Job::Llm("tell me".to_owned()));
        let old = work(
            &conversation,
            Decision::Defer { filler, job },
            Some(SATELLITE),
        )?;
        let _ = conversation.queues.next_generation(SATELLITE);
        old.await?;
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// AC-18.19g-6.
    #[tokio::test(start_paused = true)]
    async fn ac_18_19g_6_prefetch_does_not_play() -> anyhow::Result<()> {
        let home = Arc::default();
        let (conversation, reasoner, _) = playing(&home, "vision quest", titles())?;
        // The script has no `Done`, so the prefetch itself fails after the step.
        let _ = conversation
            .prefetch("put vision quest on the tv", None)
            .await;
        assert_eq!(home.calls(), []);
        assert_eq!(reasoner.results(), ["no plugin has the tool play_on_tv"]);
        Ok(())
    }

    /// The calls after the searches of "play `media`", when the second search gives the artist
    /// `artist` at `uri` and `track`.
    async fn artist_played(
        media: &str,
        artist: &str,
        uri: &str,
        track: Value,
    ) -> anyhow::Result<Vec<ServiceCall>> {
        let artist = json!({ "media_type": "artist", "uri": uri, "name": artist });
        let calls = second_played(media, json!({ "artists": [artist], "tracks": [track] })).await?;
        Ok(calls[2..].to_vec())
    }

    /// The track `name` at `uri` by the artist `artist`.
    fn track(name: &str, uri: &str, artist: &str) -> Value {
        let by = json!({ "media_type": "artist", "uri": "spotify--x7LaiKmM://artist/1", "name": artist });
        json!({ "media_type": "track", "uri": uri, "name": name, "artists": [by] })
    }

    /// AC-18.14-1.
    #[tokio::test(start_paused = true)]
    async fn ac_18_14_1_artist_plays_its_track_then_queues_the_artist() -> anyhow::Result<()> {
        let uri = "spotify--x7LaiKmM://track/63OQupATfueTdZMWTxW03A";
        let karma_police = track("Karma Police", uri, "Radiohead");
        let calls = artist_played("radiohead", "Radiohead", "library://artist/5", karma_police);
        let track = json!({ "media_id": uri, "media_type": "track" });
        let artist =
            json!({ "media_id": "library://artist/5", "media_type": "artist", "enqueue": "add" });
        let plays = [track, artist].map(|data| music("play_media", &[SPEAKER], data));
        assert_eq!(calls.await?, plays);
        Ok(())
    }

    /// AC-18.14-2.
    #[tokio::test(start_paused = true)]
    async fn ac_18_14_2_artist_without_its_track_plays_the_artist() -> anyhow::Result<()> {
        let anthem = track("The National Anthem", "library://track/2", "Radiohead");
        let uri = "library://artist/7";
        let calls = artist_played("the national", "The National", uri, anthem).await?;
        let artist = json!({ "media_id": uri, "media_type": "artist" });
        assert_eq!(calls, [music("play_media", &[SPEAKER], artist)]);
        Ok(())
    }

    /// The model state that the conformance test compares.
    #[derive(Debug, Deserialize, PartialEq)]
    struct Announce {
        /// The started announces: request, sentence and the newest request at the start.
        started: Vec<(i64, i64, i64)>,
    }

    impl ModelState<AnnounceDriver> for Announce {
        /// The announces after every task waits. `NoStaleAnnounce` makes the newest request at
        /// the start the request of the announce.
        fn from_driver(driver: &AnnounceDriver) -> anyhow::Result<Self> {
            advance(&driver.runtime, Duration::from_millis(1));
            let started = announces(&driver.home).into_iter().map(|text| {
                let (request, sentence) = text.split_once(' ').expect("the text is \"r s\"");
                let request = request.parse()?;
                Ok((request, sentence.parse()?, request))
            });
            Ok(Self {
                started: started.collect::<anyhow::Result<_>>()?,
            })
        }
    }

    /// A current-thread runtime with time and a paused clock.
    fn paused() -> Runtime {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_time().start_paused(true).build();
        runtime.expect("the runtime builds")
    }

    /// Replays `announce.qnt` against the queue of one satellite, with `FakeHome` as HA.
    struct AnnounceDriver {
        /// The paused runtime that runs the items.
        runtime: Runtime,
        /// HA.
        home: Arc<FakeHome>,
        /// The hot cache.
        cache: watch::Sender<StateCache>,
        /// The queues.
        queues: Arc<Queues>,
        /// The generation of each request.
        generations: BTreeMap<i64, u64>,
    }

    impl AnnounceDriver {
        /// A driver with an idle satellite, on a new runtime.
        fn new() -> Self {
            let home = Arc::new(FakeHome::default());
            let (cache, queues) = queues(&home, "idle");
            Self {
                runtime: paused(),
                home,
                cache,
                queues: Arc::new(queues),
                generations: BTreeMap::new(),
            }
        }
    }

    impl Driver for AnnounceDriver {
        type State = Announce;

        fn step(&mut self, step: &Step) -> anyhow::Result<()> {
            switch!(step {
                init => *self = Self::new(),
                request(r: i64) => {
                    self.generations.insert(r, self.queues.next_generation(SATELLITE));
                    set(&self.cache, "responding");
                },
                pipelineEnd => set(&self.cache, "idle"),
                arrive(r: i64, s: i64) => {
                    // Generations start at 1, so a request that never started has an older one.
                    let generation = self.generations.get(&r).copied().unwrap_or(0);
                    let (queues, text) = (Arc::clone(&self.queues), format!("{r} {s}"));
                    self.runtime.spawn(async move { queues.announce(SATELLITE, generation, &text).await });
                },
                start => advance(&self.runtime, MARGIN),
                finish => {},
            })
        }
    }

    /// AC-4.9b-2. `quint_run` replays 100 traces by default.
    #[quint_run(spec = "quint/announce.qnt", max_steps = 30, seed = "1")]
    fn ac_4_9b_2_conformance() -> impl Driver {
        AnnounceDriver::new()
    }

    /// The satellites of `dialog.qnt`.
    const KEYS: [&str; 2] = ["s1", "s2"];

    /// The generations and the calls of `dialog.qnt`.
    #[derive(Debug, Deserialize, PartialEq)]
    struct Jobs {
        /// The generation of each key.
        #[serde(rename = "gen")]
        generations: BTreeMap<String, u64>,
        /// True for each request that acted.
        calls: BTreeMap<i64, bool>,
    }

    impl ModelState<JobDriver> for Jobs {
        /// The generation of each satellite without the extra generations of the System Two
        /// questions again, and the requests whose calls `FakeHome` recorded.
        fn from_driver(driver: &JobDriver) -> anyhow::Result<Self> {
            let queues = &driver.conversation.queues;
            let generation =
                |key: &str| queues.generation(key) - driver.extra.get(key).copied().unwrap_or(0);
            let generations = KEYS.map(|key| (key.to_owned(), generation(key)));
            let calls = (1..=3).map(|request| (request, driver.calls.contains(&request)));
            Ok(Self {
                generations: generations.into(),
                calls: calls.collect(),
            })
        }
    }

    /// Replays `dialog.qnt` against `handle` on two satellites, with `FakeHome` as HA.
    struct JobDriver {
        /// The paused runtime that runs `handle` and the jobs.
        runtime: Runtime,
        /// HA.
        home: Arc<FakeHome>,
        /// The System One model.
        classifier: Arc<FakeClassifier>,
        /// System Two.
        reasoner: Arc<FakeReasoner>,
        /// The clock of the dialogs.
        clock: Arc<SetClock>,
        /// The use case.
        conversation: Conversation,
        /// The number of requests so far, which is the ID of the last request.
        requests: i64,
        /// The request of the dialog of each satellite.
        request: BTreeMap<String, i64>,
        /// The satellite and the work of the deferred job of each request.
        jobs: BTreeMap<i64, (String, Work)>,
        /// The requests whose calls `FakeHome` recorded.
        calls: BTreeSet<i64>,
        /// The generations of each satellite that `askAgain` of the model does not have.
        extra: BTreeMap<String, u64>,
    }

    impl JobDriver {
        /// A driver with no dialogs, on a new runtime, with a dialog timeout of 3 s.
        fn new() -> Self {
            let (home, reasoner) = (Arc::default(), Arc::new(FakeReasoner::default()));
            let (_cache, mut queues) = queues(&home, "idle");
            queues.dialog.timeout_s = 3;
            let classifier = Arc::new(FakeClassifier::default());
            let pools = Arc::new(ArcSwap::from_pointee(unused()));
            let changes = mpsc::channel().0;
            let reasoning = Arc::clone(&reasoner);
            let classifying = Arc::clone(&classifier) as _;
            let mut conversation =
                conversation(pools, changes, usize::MAX, queues, classifying, reasoning);
            let clock = Arc::new(SetClock(Mutex::new(Timestamp::UNIX_EPOCH)));
            conversation.two.clock = Arc::clone(&clock) as _;
            Self {
                runtime: paused(),
                home,
                classifier,
                reasoner,
                clock,
                conversation,
                requests: 0,
                request: BTreeMap::new(),
                jobs: BTreeMap::new(),
                calls: BTreeSet::new(),
                extra: BTreeMap::new(),
            }
        }

        /// The work of `handle` for `text` on `satellite` when the classifier gives `label`.
        fn handle(&self, satellite: &str, text: &str, label: Option<&str>) -> Option<Work> {
            if let Some(label) = label {
                let ranked = vec![(label.to_owned(), 0.9)];
                let slots = Vec::new();
                self.classifier.script(Prediction { ranked, slots });
            }
            let context = Context {
                satellite_id: Some(satellite.to_owned()),
                ..Context::default()
            };
            let handled = self
                .runtime
                .block_on(self.conversation.handle(text, context));
            handled.expect("the prediction is scripted").after
        }

        /// A new request on `satellite` whose decision is a question, for `request`.
        fn ask(&mut self, satellite: String, request: i64) {
            let _ = self.handle(&satellite, "turn on the lights", Some("lights_on"));
            self.request.insert(satellite, request);
        }

        /// A new request on `satellite` whose decision is a System Two job.
        fn defer(&mut self, satellite: String) {
            self.requests += 1;
            let work = self.handle(&satellite, "tell me a joke", Some("removed"));
            self.jobs
                .insert(self.requests, (satellite, work.expect("a job")));
        }

        /// Runs the job of `request`, whose answer has one call. A job that asked has ended.
        fn act_job(&mut self, request: i64) -> anyhow::Result<()> {
            let Some((_, work)) = self.jobs.remove(&request) else {
                return Ok(());
            };
            self.reasoner.script(vec![Scripted::Call(call())]);
            self.act(Some(work), request)
        }

        /// Runs the job of `request`, whose answer asks. The answer of its dialog continues
        /// `request`.
        fn ask_job(&mut self, request: i64) -> anyhow::Result<()> {
            let (satellite, work) = self.jobs.remove(&request).expect("the job runs");
            self.reasoner.script(vec![Scripted::Ask("How many?")]);
            self.runtime.block_on(work)?;
            self.request.insert(satellite, request);
            Ok(())
        }

        /// True when the dialog of `satellite` waits for System Two.
        fn waits_for_llm(&self, satellite: &str) -> bool {
            let dialogs = self.conversation.queues.dialogs();
            let dialog = dialogs.dialogs.get(&Key(satellite.to_owned()));
            dialog.is_some_and(|dialog| matches!(dialog.pending, Pending::Llm { .. }))
        }

        /// The work of the answer `text` on `satellite`: to System Two, whose next answer gives
        /// `steps`, when the dialog waits for it, else to System One with `label`.
        fn answer(
            &self,
            satellite: &str,
            text: &str,
            label: Option<&str>,
            steps: Vec<Scripted>,
        ) -> Option<Work> {
            if !self.waits_for_llm(satellite) {
                return self.handle(satellite, text, label);
            }
            self.reasoner.script(steps);
            self.handle(satellite, text, Some("unknown"))
        }

        /// An unclear answer on `satellite`. It is a new request, and a System Two answer also
        /// asks a new question: generations that `askAgain` of the model does not have.
        fn ask_again(&mut self, satellite: &str) -> anyhow::Result<()> {
            let extra = if self.waits_for_llm(satellite) { 2 } else { 1 };
            *self.extra.entry(satellite.to_owned()).or_default() += extra;
            let ask = vec![Scripted::Ask("How many?")];
            if let Some(work) = self.answer(satellite, "zzz", Some("unknown"), ask) {
                self.runtime.block_on(work)?;
            }
            Ok(())
        }

        /// Runs `work`, and marks `request` when `FakeHome` records a call that is not an
        /// announce or a question.
        fn act(&mut self, work: Option<Work>, request: i64) -> anyhow::Result<()> {
            let calls = |home: &FakeHome| {
                let calls = home.calls();
                calls
                    .iter()
                    .filter(|call| call.domain != "assist_satellite")
                    .count()
            };
            let before = calls(&self.home);
            if let Some(work) = work {
                self.runtime.block_on(work)?;
            }
            if calls(&self.home) > before {
                self.calls.insert(request);
            }
            Ok(())
        }
    }

    impl Driver for JobDriver {
        type State = Jobs;

        fn step(&mut self, step: &Step) -> anyhow::Result<()> {
            switch!(step {
                init => *self = Self::new(),
                open(k: String) => {
                    self.requests += 1;
                    self.ask(k, self.requests);
                },
                defer(k: String) => self.defer(k),
                ask(r: i64) => self.ask_job(r)?,
                jobAct(r: i64) => self.act_job(r)?,
                askAgain(k: String) => self.ask_again(&k)?,
                fill(k: String) => {
                    let work = self.answer(&k, "kitchen", None, vec![Scripted::Call(call())]);
                    self.act(work, self.request[&k])?;
                },
                cancel(k: String) => _ = self.handle(&k, "never mind", None),
                tick => {
                    let mut now = self.clock.0.lock().expect("no lock holder panics");
                    *now += Duration::from_secs(1);
                },
            })
        }
    }

    /// AC-10.5b-2. `quint_run` replays 100 traces by default.
    #[quint_run(spec = "quint/dialog.qnt", max_steps = 30, seed = "1")]
    fn ac_10_5b_2_conformance() -> impl Driver {
        JobDriver::new()
    }

    /// AC-14.7b-1. The test adds `tell_joke` as its activation does.
    #[tokio::test(start_paused = true)]
    async fn ac_14_7b_1_learned_intent_replies_from_its_pool() -> anyhow::Result<()> {
        let (_clock, conversation) = at(MONDAY, &["tell_joke"]);
        let mut entry = fakes::learned("tell_joke", LearnedStatus::Active);
        (entry.service, entry.responses) = (None, vec!["Why did the fan stop?".to_owned()]);
        let mut pools = Pools::clone(&conversation.pools.load());
        pools.insert("tell_joke".to_owned(), background::pool(&entry.responses));
        conversation.pools.store(Arc::new(pools));
        let live = learn::live(Catalog::clone(&conversation.catalog.load()), vec![entry]);
        conversation.catalog.store(Arc::new(live));
        let handled = conversation.handle("tell me a joke", on_satellite());
        assert_eq!(handled.await?.text, "Why did the fan stop?");
        Ok(())
    }

    /// The prefetch answer to a question on `home`, when the reasoner gives `steps` and then
    /// "Two events." and `Done`, with the plugin registry `plugins`.
    async fn prefetched(
        home: &Arc<FakeHome>,
        mut steps: Vec<Scripted>,
        plugins: Arc<Plugins>,
    ) -> anyhow::Result<Option<String>> {
        let reasoner = Arc::new(FakeReasoner::default());
        steps.extend([Scripted::Sentence("Two events."), Scripted::Done]);
        reasoner.script(steps);
        let classifier = Arc::new(FakeClassifier::default());
        let (_cache, _changes, mut conversation) = still_with(home, "idle", classifier, reasoner);
        conversation.two.plugins = plugins;
        conversation
            .prefetch("What is on the calendar today?", None)
            .await
    }

    /// AC-14.10-5.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10_5_write_call_discards_the_prefetch() -> anyhow::Result<()> {
        let home = Arc::default();
        let answer = prefetched(&home, vec![Scripted::Call(call())], registry(Vec::new())).await?;
        assert_eq!(answer, None);
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// AC-14.10-8.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10_8_read_call_runs_with_its_response() -> anyhow::Result<()> {
        let home = Arc::default();
        let events = ServiceCall {
            target: Vec::new(),
            ..service("calendar", "get_events", "")
        };
        let steps = vec![Scripted::Call(events.clone())];
        let answer = prefetched(&home, steps, registry(Vec::new())).await?;
        let read = ServiceCall {
            return_response: true,
            ..events
        };
        assert_eq!(home.calls(), [read]);
        assert_eq!(answer.as_deref(), Some("Two events."));
        Ok(())
    }

    /// The test plugin with `results` scripted and its registry.
    fn test_plugin(results: Vec<Value>) -> (Arc<FakePlugin>, Arc<Plugins>) {
        let plugin = Arc::new(FakePlugin::new("get_test"));
        for result in results {
            plugin.script(Ok(result));
        }
        let plugins = registry(vec![Arc::clone(&plugin) as Arc<dyn Plugin>]);
        (plugin, plugins)
    }

    /// AC-14.10-10.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10_10_plugin_step_fetches() -> anyhow::Result<()> {
        let (home, (plugin, plugins)) = (Arc::default(), test_plugin(vec![json!({ "events": 2 })]));
        let steps = vec![Scripted::Plugin(today("get_test"))];
        let answer = prefetched(&home, steps, plugins).await?;
        assert_eq!(plugin.fetches().len(), 1);
        assert_eq!(home.calls(), []);
        assert_eq!(answer.as_deref(), Some("Two events."));
        Ok(())
    }

    /// AC-14.10-12.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10_12_plugin_step_skips_the_cache() -> anyhow::Result<()> {
        let (plugin, plugins) = test_plugin(vec![json!(1), json!(2)]);
        let (call, config) = (today("get_test"), house().config);
        plugins.fetch(&call, &config).await?;
        let steps = vec![Scripted::Plugin(call.clone())];
        prefetched(&Arc::default(), steps, Arc::clone(&plugins)).await?;
        assert_eq!(plugin.fetches().len(), 2, "the prefetch used the cache");
        assert_eq!(plugins.fetch(&call, &config).await?, json!(2));
        Ok(())
    }

    /// The prefetch intent of the reply tests.
    const CALENDAR: &str = "family_calendar";

    /// The device of the office satellite.
    const OFFICE: &str = "1c8aff5b3943869c175c09b3c12f63d4";

    /// A conversation in which the classifier gives the active prefetch intent `family_calendar`
    /// with `fresh_min = 30`, whose stored answer "Two events." of the area `area` is `minutes`
    /// old at the request. Gives its reasoner.
    fn prefetched_conversation(minutes: i64, area: &str) -> (Conversation, Arc<FakeReasoner>) {
        let reasoner = Arc::new(FakeReasoner::default());
        let (_cache, _changes, conversation) = still_with(
            &Arc::default(),
            "idle",
            scripted(&[CALENDAR]),
            Arc::clone(&reasoner),
        );
        let mut entry = fakes::learned(CALENDAR, LearnedStatus::Active);
        (entry.kind, entry.service, entry.fresh_min) = (LearnedKind::Prefetch, None, Some(30));
        let catalog = Catalog::clone(&conversation.catalog.load());
        conversation
            .catalog
            .store(Arc::new(learn::live(catalog, vec![entry])));
        let answer = background::Answer {
            text: "Two events.".to_owned(),
            call: None,
            area: Some(AreaId(area.to_owned())),
            time: Timestamp::UNIX_EPOCH - jiff::SignedDuration::from_mins(minutes),
        };
        let _ = conversation.two.answers.store(CALENDAR, Some(answer));
        (conversation, reasoner)
    }

    /// The context of the satellite of the tests with the device `device`.
    fn from_device(device: &str) -> Context {
        Context {
            device_id: Some(device.to_owned()),
            ..on_satellite()
        }
    }

    /// AC-14.10d-1.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10d_1_fresh_answer_is_the_reply() -> anyhow::Result<()> {
        let (conversation, reasoner) = prefetched_conversation(30, "kitchen");
        let handled = conversation
            .handle("what is on the calendar", from_device(KITCHEN))
            .await?;
        assert_eq!(handled.text, "Two events.");
        assert!(handled.after.is_none(), "the reply has work");
        assert_eq!(reasoner.questions(), Vec::<String>::new());
        Ok(())
    }

    /// Asserts that the request from `device` with the stored answer of [`prefetched_conversation`]
    /// gets a filler and goes to System Two.
    async fn deferred(minutes: i64, device: &str) -> anyhow::Result<()> {
        let (conversation, reasoner) = prefetched_conversation(minutes, "kitchen");
        let text = "what is on the calendar";
        let handled = conversation.handle(text, from_device(device)).await?;
        assert_eq!(handled.text, "One moment.");
        handled.after.expect("System Two work").await?;
        assert_eq!(reasoner.questions(), [text]);
        Ok(())
    }

    /// AC-14.10d-2.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10d_2_old_answer_goes_to_system_two() -> anyhow::Result<()> {
        deferred(31, KITCHEN).await
    }

    /// AC-14.10d-3.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10d_3_answer_of_another_area_goes_to_system_two() -> anyhow::Result<()> {
        deferred(10, OFFICE).await
    }

    /// A conversation in which the classifier gives `weather`, with the `get_weather` plugin of
    /// [`weather`], whose stored `weather` answer "Sunny." of `call` from the kitchen is `minutes`
    /// old at the request. Gives the plugin.
    fn stored_weather(minutes: i64, call: PluginCall) -> (Conversation, Arc<FakePlugin>) {
        let (_cache, _changes, mut conversation) = still_with(
            &Arc::default(),
            "idle",
            scripted(&["weather"]),
            Arc::default(),
        );
        let plugin = weather(&mut conversation, Ok(json!({ "sky": "sunny" })));
        let answer = background::Answer {
            text: "Sunny.".to_owned(),
            call: Some(call),
            area: Some(AreaId("kitchen".to_owned())),
            time: Timestamp::UNIX_EPOCH - jiff::SignedDuration::from_mins(minutes),
        };
        let _ = conversation.two.answers.store("weather", Some(answer));
        (conversation, plugin)
    }

    /// The weather request of the fetch reply tests.
    const WEATHER: &str = "what is the weather like";

    /// AC-14.10b-2.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10b_2_fresh_fetch_answer_is_the_reply() -> anyhow::Result<()> {
        let (conversation, plugin) = stored_weather(15, today("get_weather"));
        let handled = conversation.handle(WEATHER, from_device(KITCHEN)).await?;
        assert_eq!(handled.text, "Sunny.");
        assert!(handled.after.is_none(), "the reply has work");
        assert_eq!(plugin.fetches(), []);
        Ok(())
    }

    /// Asserts that the weather request from `device` with the stored answer of [`stored_weather`]
    /// gets a filler and one fetch.
    async fn refetched(minutes: i64, call: PluginCall, device: &str) -> anyhow::Result<()> {
        let (conversation, plugin) = stored_weather(minutes, call);
        let handled = conversation.handle(WEATHER, from_device(device)).await?;
        assert_eq!(handled.text, "One moment.");
        handled.after.expect("the fetch").await?;
        assert_eq!(plugin.fetches().len(), 1);
        Ok(())
    }

    /// AC-14.10b-4.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10b_4_old_fetch_answer_fetches() -> anyhow::Result<()> {
        refetched(31, today("get_weather"), KITCHEN).await
    }

    /// AC-14.10b-5.
    #[tokio::test(start_paused = true)]
    async fn ac_14_10b_5_other_call_or_area_fetches() -> anyhow::Result<()> {
        let mut tomorrow = today("get_weather");
        tomorrow.arguments["when"] = json!("tomorrow");
        refetched(10, tomorrow, KITCHEN).await?;
        refetched(10, today("get_weather"), OFFICE).await
    }

    /// The first timer helper.
    const J1: &str = "timer.jarvis_1";

    /// A `timer_set` prediction for "five minutes" with the name `name`.
    fn set_timer(name: &str) -> Prediction {
        let mut set = predicted("timer_set", 0.9, ("duration", "five minutes"));
        let (name, value) = ("timer".to_owned(), name.to_owned());
        set.slots.push(Slot { name, value });
        set
    }

    /// A conversation on `home` with the pools of `responses.toml`, whose classifier gives
    /// `predictions`, and whose timer desk has a store with each name of `entries` on its helper,
    /// and a view that shows both helpers in the state `value`. Also the store.
    async fn timing(
        home: &Arc<FakeHome>,
        predictions: Vec<Prediction>,
        entries: &[(&str, &str)],
        value: &str,
    ) -> (Conversation, Arc<FakeTimerStore>) {
        let store = stored(entries);
        let (_cache, conversation) = desked(home, predictions, &store, value).await;
        (conversation, store)
    }

    /// `timing` on `store`, with the hot cache instead of the store.
    async fn desked(
        home: &Arc<FakeHome>,
        predictions: Vec<Prediction>,
        store: &Arc<FakeTimerStore>,
        value: &str,
    ) -> (watch::Sender<StateCache>, Conversation) {
        let classifier = scripted(&[]);
        for prediction in predictions {
            classifier.script(prediction);
        }
        let (cache, _changes, mut conversation) =
            still_with(home, "idle", classifier, Arc::default());
        let catalog = crate::load_catalog(Path::new("intents.toml")).expect("a catalog");
        let pools = crate::load_pools(Path::new("responses.toml"), &catalog).expect("pools");
        conversation.pools = Arc::new(ArcSwap::from_pointee(pools));
        let desk = TimerDesk::new(Arc::clone(store) as _, 0.85).await;
        conversation.timers = Arc::new(desk);
        feed(&conversation, vec![shown(value)]).await;
        (cache, conversation)
    }

    /// A store with each name of `entries` on its helper.
    fn stored(entries: &[(&str, &str)]) -> Arc<FakeTimerStore> {
        let store = Arc::new(FakeTimerStore::default());
        let saved = entries
            .iter()
            .map(|(helper, name)| ((*helper).to_owned(), named(name, false)));
        *store.timers.lock().expect("no test panics") = Timers {
            timers: saved.collect(),
            next: entries.len() as u64,
        };
        store
    }

    /// The entry "five minutes" with the name `name` from the satellite, with the order 0 or 1.
    fn named(name: &str, starting: bool) -> Timer {
        Timer {
            satellite: Some(SATELLITE.to_owned()),
            name: Some(name.to_owned()),
            duration: "five minutes".to_owned(),
            order: u64::from(name == "pasta" || name == "pizza"),
            starting,
        }
    }

    /// Runs the timer desk of `conversation` on `inputs`.
    async fn feed(conversation: &Conversation, inputs: Vec<TimerInput>) {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        for input in inputs {
            sender.send(input).expect("the receiver is open");
        }
        drop(sender);
        conversation.run_timers(receiver).await;
    }

    /// The snapshot with `timer.jarvis_1` and `timer.jarvis_2` in the state `value`.
    fn shown(value: &str) -> TimerInput {
        let states = [J1, "timer.jarvis_2"].map(|helper| fakes::timer_state(helper, value));
        TimerInput::Snapshot(states.to_vec())
    }

    /// The end of the timer of `timer.jarvis_1`.
    fn finished() -> TimerInput {
        let (entity_id, end) = (J1.to_owned(), TimerEnd::Finished);
        TimerInput::Event(Event::TimerEnded { entity_id, end })
    }

    /// The `timer.start` call of five minutes on `timer.jarvis_1`.
    fn start_call() -> ServiceCall {
        let mut call = service("timer", "start", J1);
        call.data.insert("duration".to_owned(), json!(300));
        call
    }

    /// The reply and the work of `text` from the satellite.
    async fn timed(conversation: &Conversation, text: &str) -> anyhow::Result<(String, Work)> {
        let Handled { text, after } = conversation.handle(text, on_satellite()).await?;
        Ok((text, after.ok_or_else(|| anyhow::anyhow!("no after"))?))
    }

    /// The saved entry of `timer.jarvis_1`.
    fn saved(store: &FakeTimerStore) -> Option<Timer> {
        let saved = store.timers.lock().expect("no test panics");
        saved.timers.get(J1).cloned()
    }

    /// AC-19.9c-1.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9c_1_set_replies_then_starts_the_helper() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (conversation, store) = timing(&home, vec![set_timer("chicken")], &[], "idle").await;
        let (text, after) = timed(&conversation, "set a timer").await?;
        assert_eq!(text, "Your chicken timer is set for five minutes.");
        assert_eq!(home.calls(), []);
        after.await?;
        assert_eq!(home.calls(), [start_call()]);
        assert_eq!(saved(&store), Some(named("chicken", true)));
        Ok(())
    }

    /// AC-19.9c-2.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9c_2_which_timer_then_cancel() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let entries = [(J1, "chicken"), ("timer.jarvis_2", "pizza")];
        let cancel = predicted("timer_cancel", 0.9, ("timer", ""));
        let (conversation, _) = timing(&home, vec![cancel], &entries, "active").await;
        let (text, after) = timed(&conversation, "cancel that timer").await?;
        after.await?;
        let question = "Which timer, the chicken timer or the pizza timer?";
        assert_eq!(
            (text.as_str(), asks(&home)),
            ("", vec![question.to_owned()])
        );
        let (text, after) = timed(&conversation, "the chicken").await?;
        assert_eq!(text, "I cancelled the chicken timer.");
        after.await?;
        assert_eq!(home.calls().last(), Some(&service("timer", "cancel", J1)));
        Ok(())
    }

    /// AC-19.9c-3.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9c_3_started_entry_survives_a_failed_call() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (conversation, store) = timing(&home, vec![set_timer("chicken")], &[], "idle").await;
        let gate = home.delay();
        let (_, after) = timed(&conversation, "set a timer").await?;
        let active = async {
            feed(&conversation, vec![shown("active")]).await;
            drop(gate);
        };
        tokio::join!(after, active).0?;
        assert_eq!(saved(&store), Some(named("chicken", false)));
        Ok(())
    }

    /// AC-19.9c-4.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9c_4_failed_pause_keeps_a_new_timer() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let requests = vec![
            predicted("timer_pause", 0.9, ("timer", "")),
            set_timer("pasta"),
        ];
        let (conversation, store) = timing(&home, requests, &[(J1, "chicken")], "active").await;
        let gate = home.delay();
        let (_, pause) = timed(&conversation, "pause the timer").await?;
        // The pause call holds the desk, so the new timer waits for its failure.
        let new = async {
            tokio::task::yield_now().await;
            drop(gate);
            feed(&conversation, vec![finished(), shown("idle")]).await;
            timed(&conversation, "set a timer").await?.1.await?;
            anyhow::Ok(())
        };
        tokio::join!(pause, new).1?;
        assert_eq!(saved(&store), Some(named("pasta", true)));
        Ok(())
    }

    /// AC-19.9c-5.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9c_5_failed_old_start_keeps_a_new_timer() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let sets = vec![set_timer("chicken"), set_timer("pasta")];
        let (conversation, store) = timing(&home, sets, &[], "idle").await;
        let gate = home.delay();
        let (_, start) = timed(&conversation, "set a timer").await?;
        let new = async {
            let ended = vec![shown("active"), finished(), shown("idle")];
            feed(&conversation, ended).await;
            timed(&conversation, "set a timer").await?.1.await?;
            drop(gate);
            anyhow::Ok(())
        };
        tokio::join!(start, new).1?;
        assert_eq!(saved(&store), Some(named("pasta", true)));
        Ok(())
    }

    /// AC-19.9e-1.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9e_1_failed_start_frees_the_name() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let sets = vec![set_timer("chicken"), set_timer("chicken")];
        let (conversation, _) = timing(&home, sets, &[], "idle").await;
        drop(home.delay());
        timed(&conversation, "set a timer").await?.1.await?;
        assert_eq!(announces(&home).len(), 1, "no failure announce");
        let (text, after) = timed(&conversation, "set a timer").await?;
        assert_eq!(text, "Your chicken timer is set for five minutes.");
        after.await?;
        assert_eq!(home.calls().last(), Some(&start_call()));
        Ok(())
    }

    /// AC-19.9e-2.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9e_2_dropped_start_frees_the_name() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let sets = vec![set_timer("chicken"), set_timer("chicken")];
        let (conversation, _) = timing(&home, sets, &[], "idle").await;
        drop(timed(&conversation, "set a timer").await?);
        tokio::task::yield_now().await;
        let (text, after) = timed(&conversation, "set a timer").await?;
        assert_eq!(text, "Your chicken timer is set for five minutes.");
        after.await?;
        assert_eq!(home.calls(), [start_call()]);
        Ok(())
    }

    /// AC-19.9d-1: the answer to "For how long?" fills the duration.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9d_1_duration_answer_sets_the_timer() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let set = predicted("timer_set", 0.9, ("timer", "chicken"));
        let unclear = predicted("unknown", 0.9, ("timer", ""));
        let (conversation, _) = timing(&home, vec![set, unclear], &[], "idle").await;
        for text in ["set a timer for the chicken", "soon"] {
            timed(&conversation, text).await?.1.await?;
        }
        assert_eq!(asks(&home), ["For how long?", "For how long?"]);
        let (text, after) = timed(&conversation, "ten minutes").await?;
        assert_eq!(text, "Your chicken timer is set for ten minutes.");
        after.await?;
        let mut start = start_call();
        start.data.insert("duration".to_owned(), json!(600));
        assert_eq!(home.calls().last(), Some(&start));
        Ok(())
    }

    /// AC-19.9d-1: an unclear answer to "Which timer" asks the same question again.
    #[tokio::test(start_paused = true)]
    async fn ac_19_9d_1_which_timer_asks_again() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let entries = [(J1, "chicken"), ("timer.jarvis_2", "pizza")];
        let cancel = predicted("timer_cancel", 0.9, ("timer", ""));
        let unclear = predicted("unknown", 0.9, ("timer", ""));
        let (conversation, _) = timing(&home, vec![cancel, unclear], &entries, "active").await;
        for text in ["cancel that timer", "soon"] {
            timed(&conversation, text).await?.1.await?;
        }
        let question = "Which timer, the chicken timer or the pizza timer?";
        assert_eq!(asks(&home), [question, question]);
        Ok(())
    }

    /// A conversation on `home` whose classifier gives `predictions`, whose timer desk has `timer`
    /// on `timer.jarvis_1` in its store and gets its end `end`, with the hot cache.
    async fn rung(
        home: &Arc<FakeHome>,
        predictions: Vec<Prediction>,
        timer: Timer,
        end: TimerEnd,
    ) -> (watch::Sender<StateCache>, Conversation) {
        let store = Arc::new(FakeTimerStore::default());
        let saved = store.timers.lock();
        saved
            .expect("no test panics")
            .timers
            .insert(J1.to_owned(), timer);
        let (cache, conversation) = desked(home, predictions, &store, "active").await;
        let entity_id = J1.to_owned();
        let ended = TimerInput::Event(Event::TimerEnded { entity_id, end });
        feed(&conversation, vec![ended]).await;
        (cache, conversation)
    }

    /// The time from `start` to each announce of `home`.
    fn rang(home: &FakeHome, start: Instant) -> Vec<Duration> {
        let times = home.announce_times();
        times.iter().map(|time| *time - start).collect()
    }

    /// The time of the first `count` rings of an end `after` the start on an idle satellite.
    fn ring_times(count: u32, after: Duration) -> Vec<Duration> {
        (0..count)
            .map(|ring| after + MARGIN + RING_INTERVAL * ring)
            .collect()
    }

    /// The house and the time of the end of "chicken", whose ring ran for 300 s, while the
    /// satellite was not idle from `busy` for 30 s.
    async fn chicken_rang(busy: Duration) -> (Arc<FakeHome>, Instant) {
        let (home, start) = (Arc::new(FakeHome::default()), Instant::now());
        let chicken = named("chicken", false);
        let (cache, _conversation) = rung(&home, Vec::new(), chicken, TimerEnd::Finished).await;
        tokio::time::sleep(busy).await;
        set(&cache, "responding");
        tokio::time::sleep(Duration::from_secs(30)).await;
        set(&cache, "idle");
        tokio::time::sleep(Duration::from_secs(300)).await;
        (home, start)
    }

    /// AC-19.10-1.
    #[tokio::test(start_paused = true)]
    async fn ac_19_10_1_rings_every_15_s_for_2_minutes() {
        let (home, start) = chicken_rang(Duration::from_secs(300)).await;
        assert_eq!(rang(&home, start), ring_times(8, Duration::ZERO));
        assert_eq!(announces(&home), ["Your chicken timer is done."; 8]);
        let (home, start) = chicken_rang(Duration::from_secs(100)).await;
        assert_eq!(rang(&home, start), ring_times(7, Duration::ZERO));
    }

    /// AC-19.10-2.
    #[tokio::test(start_paused = true)]
    async fn ac_19_10_2_generic_stored_timer_rings_on_its_satellite() {
        let home = Arc::new(FakeHome::default());
        let generic = Timer {
            name: None,
            ..named("chicken", false)
        };
        let _rung = rung(&home, Vec::new(), generic, TimerEnd::Finished).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(announces(&home), ["Your timer is done."]);
        assert_eq!(home.calls()[0].target, [SATELLITE]);
    }

    /// AC-19.10-3.
    #[tokio::test(start_paused = true)]
    async fn ac_19_10_3_other_request_keeps_the_ring() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let left = predicted("timer_left", 0.9, ("timer", ""));
        let chicken = named("chicken", false);
        let (_cache, conversation) = rung(&home, vec![left], chicken, TimerEnd::Finished).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let handled = conversation
            .handle("how long is left", on_satellite())
            .await?;
        assert_eq!(handled.text, "No timer is running.");
        tokio::time::sleep(Duration::from_secs(11)).await;
        assert_eq!(announces(&home).len(), 2);
        Ok(())
    }

    /// AC-19.10-4.
    #[tokio::test(start_paused = true)]
    async fn ac_19_10_4_no_satellite_or_cancel_never_rings() {
        let home = Arc::new(FakeHome::default());
        let typed = Timer {
            satellite: None,
            ..named("chicken", false)
        };
        let _typed = rung(&home, Vec::new(), typed, TimerEnd::Finished).await;
        let chicken = named("chicken", false);
        let _cancelled = rung(&home, Vec::new(), chicken, TimerEnd::Cancelled).await;
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert_eq!(home.calls(), []);
    }

    /// Sets a timer on `timer.jarvis_1` after its last end, and finishes it.
    async fn set_and_finish(conversation: &Conversation) -> anyhow::Result<()> {
        feed(conversation, vec![shown("idle")]).await;
        timed(conversation, "set a timer").await?.1.await?;
        feed(conversation, vec![shown("active"), finished()]).await;
        Ok(())
    }

    /// AC-19.10-5.
    #[tokio::test(start_paused = true)]
    async fn ac_19_10_5_new_finish_replaces_the_ring() -> anyhow::Result<()> {
        let (home, start) = (Arc::new(FakeHome::default()), Instant::now());
        let chicken = named("chicken", false);
        let pasta = vec![set_timer("pasta")];
        let (_cache, conversation) = rung(&home, pasta, chicken, TimerEnd::Finished).await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        set_and_finish(&conversation).await?;
        tokio::time::sleep(Duration::from_secs(300)).await;
        let pasta = ring_times(8, Duration::from_secs(10));
        assert_eq!(rang(&home, start), [vec![MARGIN], pasta].concat());
        assert_eq!(announces(&home)[1..], ["Your pasta timer is done."; 8]);
        Ok(())
    }

    /// The satellite entity of the office.
    const OFFICE_SATELLITE: &str = "assist_satellite.office";

    /// The reply to `text` from the office satellite, after its work.
    async fn from_office(conversation: &Conversation, text: &str) -> anyhow::Result<String> {
        let office = Context {
            satellite_id: Some(OFFICE_SATELLITE.to_owned()),
            ..Context::default()
        };
        settled(conversation, text, office).await
    }

    /// The reply to `text` in `context`, after its work.
    async fn settled(
        conversation: &Conversation,
        text: &str,
        context: Context,
    ) -> anyhow::Result<String> {
        let Handled { text, after } = conversation.handle(text, context).await?;
        if let Some(after) = after {
            after.await?;
        }
        Ok(text)
    }

    /// AC-20.1-3.
    #[tokio::test(start_paused = true)]
    async fn ac_20_1_3_stop_ends_the_ring() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let chicken = named("chicken", false);
        let (_cache, mut conversation) = rung(&home, Vec::new(), chicken, TimerEnd::Finished).await;
        let (writer, mut log) = tokio::sync::mpsc::unbounded_channel();
        conversation.recorder.writer = writer;
        tokio::time::sleep(Duration::from_secs(16)).await;
        let handled = conversation.handle("stop", on_satellite()).await?;
        assert_eq!(
            (handled.text.as_str(), handled.after.is_none()),
            ("Okay.", true)
        );
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert_eq!(announces(&home).len(), 2);
        assert!(log.try_recv().is_err(), "a record of the stop");
        assert!(
            !conversation.timers.ringing().await,
            "a ring after the stop"
        );
        Ok(())
    }

    /// AC-19.10b-2.
    #[tokio::test(start_paused = true)]
    async fn ac_19_10b_2_stop_on_another_satellite_keeps_the_ring() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let chicken = named("chicken", false);
        let (_cache, conversation) = rung(&home, Vec::new(), chicken, TimerEnd::Finished).await;
        tokio::time::sleep(Duration::from_secs(16)).await;
        let text = from_office(&conversation, "stop").await?;
        // The Office satellite does nothing, so its bare "stop" pauses the music (AC-25.2-4).
        assert!(NOTHING_PLAYING.contains(&text.as_str()), "{text}");
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert_eq!(announces(&home).len(), 8);
        Ok(())
    }

    /// AC-19.10b-3.
    #[tokio::test(start_paused = true)]
    async fn ac_19_10b_3_cancel_by_name_silences_a_waiting_ring() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let cancel = predicted("timer_cancel", 0.9, ("timer", "chicken"));
        let chicken = named("chicken", false);
        let (cache, conversation) = rung(&home, vec![cancel], chicken, TimerEnd::Finished).await;
        set(&cache, "responding");
        let text = from_office(&conversation, "cancel the chicken timer").await?;
        assert_eq!(text, "I cancelled the chicken timer.");
        set(&cache, "idle");
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// AC-19.10b-4.
    #[tokio::test(start_paused = true)]
    async fn ac_19_10b_4_stop_without_a_ring_cancels_the_dialog() -> anyhow::Result<()> {
        let texts = ["turn on the lights", "stop"];
        let (replies, _) = talk(&Arc::default(), Arc::default(), &texts, &["lights_on"]).await?;
        assert_eq!(replies[1].text, "Okay.");
        Ok(())
    }

    /// The state change of `helper` to `value`.
    fn changed(helper: &str, value: &str) -> TimerInput {
        let new = fakes::timer_state(helper, value);
        TimerInput::Event(Event::StateChanged {
            entity_id: helper.to_owned(),
            old: None,
            context: new.context.clone(),
            new: Some(Box::new(new)),
        })
    }

    /// The texts of the `assist` calls of `home`.
    fn assisted(home: &FakeHome) -> Vec<String> {
        home.assists().into_iter().map(|call| call.text).collect()
    }

    /// A conversation on `home` at 12:00, five minutes before the end of `fakes::timer_state`,
    /// whose classifier gives `predictions`, with both helpers `idle`. Also the store.
    async fn noon(
        home: &Arc<FakeHome>,
        predictions: Vec<Prediction>,
    ) -> anyhow::Result<(Conversation, Arc<FakeTimerStore>)> {
        let (mut conversation, store) = timing(home, predictions, &[], "idle").await;
        conversation.two.clock = Arc::new(FakeClock("2026-11-22T12:00:00Z".parse()?));
        Ok((conversation, store))
    }

    /// Sets "chicken" from the satellite on `home`, starts its helper, ends it and waits for its
    /// ring. The reply, the entry and the `assist` texts after the start.
    async fn mirrored(
        home: &Arc<FakeHome>,
    ) -> anyhow::Result<(String, Option<Timer>, Vec<String>)> {
        let (conversation, store) = noon(home, vec![set_timer("chicken")]).await?;
        let (text, after) = timed(&conversation, "set a timer").await?;
        after.await?;
        feed(&conversation, vec![changed(J1, "active")]).await;
        let (entry, started) = (saved(&store), assisted(home));
        feed(&conversation, vec![changed(J1, "idle"), finished()]).await;
        tokio::time::sleep(Duration::from_secs(300)).await;
        Ok((text, entry, started))
    }

    /// The cancel text of the mirror of `timer.jarvis_1`.
    const CANCEL_J1: &str = "cancel the jarvis 1 timer";

    /// The start text of the mirror of `timer.jarvis_1` for five minutes.
    const SET_J1: &str = "set a timer for 5 minutes and 2 seconds named jarvis 1";

    /// AC-19.16-3.
    #[tokio::test(start_paused = true)]
    async fn ac_19_16_3_timer_drives_its_mirror() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_, _, started) = mirrored(&home).await?;
        assert_eq!(started, [CANCEL_J1, SET_J1]);
        assert_eq!(home.assists()[0].satellite, SATELLITE);
        assert_eq!(home.calls()[0], start_call());
        assert_eq!(assisted(&home)[2..], [CANCEL_J1]);
        assert_eq!(announces(&home)[0], "Your chicken timer is done.");
        Ok(())
    }

    /// AC-19.16-4.
    #[tokio::test(start_paused = true)]
    async fn ac_19_16_4_failed_mirror_changes_nothing() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let normal = mirrored(&home).await?;
        let failing = Arc::new(FakeHome::default());
        failing.fail_assists();
        assert_eq!(mirrored(&failing).await?, normal);
        assert_eq!(failing.calls(), home.calls());
        assert_eq!(assisted(&failing), [CANCEL_J1, SET_J1, CANCEL_J1]);
        Ok(())
    }

    /// Sends the start of "chicken", which `gate` holds at its first `assist` call, then the
    /// start of "pizza" and the end of "chicken", and opens `gate`.
    async fn hold_chicken(sender: UnboundedSender<TimerInput>, gate: oneshot::Sender<()>) {
        let pause = Duration::from_millis(1);
        let send = |input| sender.send(input).expect("the desk runs");
        send(changed(J1, "active"));
        tokio::time::sleep(pause).await;
        send(changed("timer.jarvis_2", "active"));
        send(changed(J1, "idle"));
        tokio::time::sleep(pause).await;
        gate.send(()).expect("the call waits");
    }

    /// AC-19.16-5.
    #[tokio::test(start_paused = true)]
    async fn ac_19_16_5_end_cancel_goes_first() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let sets = vec![set_timer("chicken"), set_timer("pizza")];
        let (conversation, _) = noon(&home, sets).await?;
        for _ in 0..2 {
            timed(&conversation, "set a timer").await?.1.await?;
        }
        let gate = home.delay();
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        tokio::join!(
            conversation.run_timers(receiver),
            hold_chicken(sender, gate)
        );
        let texts = assisted(&home);
        assert_eq!(texts[..2], [CANCEL_J1; 2]);
        let chicken = texts.iter().filter(|text| text.ends_with("named jarvis 1"));
        assert_eq!(chicken.count(), 0, "{texts:?}");
        Ok(())
    }

    /// AC-20.1-1.
    #[tokio::test(start_paused = true)]
    async fn ac_20_1_1_never_mind_without_a_dialog() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::new(FakeHome::default()), Arc::default());
        let (log, conversation) = logging_with(
            &home,
            scripted(&["unknown"]),
            Arc::clone(&reasoner),
            Duration::ZERO,
        );
        let Handled { text, after } = conversation.handle("never mind", in_kitchen()).await?;
        if let Some(after) = after {
            after.await?;
        }
        assert_eq!(text, "Okay.");
        assert_eq!(written(&log).await.len(), 0, "the cancel was logged");
        assert_eq!(reasoner.questions(), [] as [&str; 0]);
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// AC-20.1-2.
    #[tokio::test(start_paused = true)]
    async fn ac_20_1_2_stop_drops_the_system_two_answer() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::default(), Arc::new(FakeReasoner::default()));
        let conversation = deferring(&home, &reasoner, &["unknown"]);
        reasoner.hold_steps();
        let deferred = conversation.handle("plan dinner", in_kitchen()).await?;
        let job = tokio::spawn(deferred.after.expect("a System Two job"));
        tokio::time::sleep(Duration::from_millis(1)).await;
        let step = reasoner.take_step().expect("the answer waits");
        let stopped = conversation.handle("stop", in_kitchen()).await?;
        assert_eq!(stopped.text, "Okay.");
        _ = step.send(Scripted::Sentence("Pasta."));
        tokio::time::sleep(Duration::from_millis(1)).await;
        drop(reasoner.take_step());
        job.await??;
        assert_eq!(announces(&home), [] as [&str; 0]);
        Ok(())
    }

    /// AC-20.1-4.
    #[tokio::test(start_paused = true)]
    async fn ac_20_1_4_typed_never_mind_is_a_prediction() -> anyhow::Result<()> {
        let conversation = deferring(&Arc::default(), &Arc::default(), &["lights_on"]);
        let typed = Context {
            device_id: Some(KITCHEN.to_owned()),
            ..Context::default()
        };
        let text = conversation.handle("never mind", typed).await?.text;
        assert!(["Lights on.", "Done."].contains(&text.as_str()), "{text}");
        Ok(())
    }

    /// A conversation on `home` and `reasoner` with the classifier of `scripted(labels)`, whose
    /// System Two steps wait for the test, with no step timeout within the tests.
    fn holding(
        home: &Arc<FakeHome>,
        reasoner: &Arc<FakeReasoner>,
        labels: &[&str],
    ) -> Conversation {
        let mut conversation = deferring(home, reasoner, labels);
        conversation.two.timeout = Duration::from_secs(3600);
        reasoner.hold_steps();
        conversation
    }

    /// Sends the held steps "Pasta." and the end of the answer of `reasoner`, each after the
    /// announce of the step before.
    async fn say_pasta(reasoner: &FakeReasoner) {
        for step in [Scripted::Sentence("Pasta."), Scripted::Done] {
            _ = reasoner.take_step().expect("a step waits").send(step);
            tokio::time::sleep(MARGIN * 2).await;
        }
    }

    /// AC-20.2-1.
    #[tokio::test(start_paused = true)]
    async fn ac_20_2_1_waiting_job_is_work() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::new(FakeHome::default()), Arc::default());
        let conversation = holding(&home, &reasoner, &["unknown"]);
        let deferred = conversation.handle("plan dinner", in_kitchen()).await?;
        assert_eq!(deferred.text, "One moment.");
        let job = tokio::spawn(deferred.after.expect("a System Two job"));
        tokio::time::sleep(Duration::from_secs(30)).await;
        let queues = &conversation.queues;
        assert!(
            queues.busy(SATELLITE),
            "the kitchen is not busy with the job"
        );
        assert!(!queues.busy(OFFICE_SATELLITE), "the office is busy");
        say_pasta(&reasoner).await;
        job.await??;
        assert_eq!(announces(&home), ["Pasta."]);
        tokio::time::sleep(SPOKE_WITHIN).await;
        assert!(!queues.busy(SATELLITE), "the kitchen is busy after the job");
        Ok(())
    }

    /// AC-20.2-2.
    #[tokio::test(start_paused = true)]
    async fn ac_20_2_2_waiting_failure_is_work() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, _changes, conversation) = still(&home, "responding");
        let after = tokio::spawn(failed(&home, &conversation)?);
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert!(
            conversation.queues.busy(SATELLITE),
            "the failure is not work"
        );
        assert!(!after.is_finished(), "the failure did not wait for idle");
        Ok(())
    }

    /// AC-20.2-3.
    #[tokio::test(start_paused = true)]
    async fn ac_20_2_3_reply_is_speech_for_ten_seconds() -> anyhow::Result<()> {
        let conversation = deferring(&Arc::default(), &Arc::default(), &["lights_on"]);
        let handled = conversation
            .handle("turn on the lights", in_kitchen())
            .await?;
        handled.after.expect("the light call").await?;
        tokio::time::sleep(Duration::from_secs(9)).await;
        let queues = &conversation.queues;
        assert!(queues.busy(SATELLITE), "the reply of 9 s ago is not speech");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!queues.busy(SATELLITE), "the reply of 10 s ago is speech");
        let stopped = conversation.handle("never mind", in_kitchen()).await?;
        assert_eq!(stopped.text, "Okay.");
        assert!(!queues.busy(SATELLITE), "the cancelled reply is speech");
        Ok(())
    }

    /// AC-20.2-4.
    #[tokio::test(start_paused = true)]
    async fn ac_20_2_4_older_job_is_not_work() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::new(FakeHome::default()), Arc::default());
        let conversation = holding(&home, &reasoner, &["unknown", "lights_on"]);
        let deferred = conversation.handle("plan dinner", in_kitchen()).await?;
        let job = tokio::spawn(deferred.after.expect("a System Two job"));
        tokio::time::sleep(Duration::from_millis(1)).await;
        let newer = conversation
            .handle("turn on the lights", in_kitchen())
            .await?;
        newer.after.expect("the light call").await?;
        tokio::time::sleep(SPOKE_WITHIN).await;
        assert!(!job.is_finished(), "the older job ended");
        assert!(
            !conversation.queues.busy(SATELLITE),
            "the older job is work"
        );
        Ok(())
    }

    /// A conversation on `home` and `reasoner` with the classifier of `scripted(labels)` and the
    /// pools of `responses.toml`, and its cache.
    fn pausing(
        home: &Arc<FakeHome>,
        reasoner: &Arc<FakeReasoner>,
        labels: &[&str],
    ) -> anyhow::Result<(watch::Sender<StateCache>, Conversation)> {
        let classifier = scripted(labels);
        let (cache, _, mut conversation) =
            still_with(home, "idle", classifier, Arc::clone(reasoner));
        let catalog = crate::load_catalog(Path::new("intents.toml"))?;
        let pools = crate::load_pools(Path::new("responses.toml"), &catalog)?;
        conversation.pools = Arc::new(ArcSwap::from_pointee(pools));
        Ok((cache, conversation))
    }

    /// The reply to `text` from the kitchen satellite, after its work.
    async fn in_the_kitchen(conversation: &Conversation, text: &str) -> anyhow::Result<String> {
        settled(conversation, text, in_kitchen()).await
    }

    /// AC-25.2-3.
    #[tokio::test(start_paused = true)]
    async fn ac_25_2_3_idle_stop_pauses_each_playing_speaker() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (cache, conversation) = pausing(&home, &Arc::default(), &[])?;
        let speakers = [SPEAKER, "media_player.carson_office"];
        cache.send_modify(|cache| set_playing(cache, &speakers));
        let Handled { text, after } = conversation.handle("stop", in_kitchen()).await?;
        assert_eq!(
            (text.as_str(), home.calls()),
            ("Pausing the music.", Vec::new())
        );
        after.expect("the pause call").await?;
        assert_eq!(home.calls(), [pause_on(&speakers)]);
        Ok(())
    }

    /// AC-20.3-2.
    #[tokio::test(start_paused = true)]
    async fn ac_20_3_2_stop_after_a_reply_pauses_nothing() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, conversation) = pausing(&home, &Arc::default(), &["lights_on"])?;
        in_the_kitchen(&conversation, "turn on the lights").await?;
        let calls = home.calls();
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(in_the_kitchen(&conversation, "stop").await?, "Okay.");
        assert_eq!(home.calls(), calls);
        Ok(())
    }

    /// AC-20.3-3.
    #[tokio::test(start_paused = true)]
    async fn ac_20_3_3_never_mind_pauses_nothing() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, conversation) = pausing(&home, &Arc::default(), &[])?;
        assert_eq!(in_the_kitchen(&conversation, "never mind").await?, "Okay.");
        assert_eq!(home.calls(), []);
        Ok(())
    }

    /// AC-25.2-4.
    #[tokio::test(start_paused = true)]
    async fn ac_25_2_4_stop_without_a_player_says_nothing_is_playing() -> anyhow::Result<()> {
        let (home, reasoner) = (
            Arc::new(FakeHome::default()),
            Arc::new(FakeReasoner::default()),
        );
        let (cache, conversation) = pausing(&home, &reasoner, &[])?;
        let speaker = |id: &Arc<str>| id.starts_with("media_player.");
        cache.send_modify(|cache| cache.states.retain(|id, _| !speaker(id)));
        let text = in_the_kitchen(&conversation, "stop").await?;
        assert!(NOTHING_PLAYING.contains(&text.as_str()), "{text}");
        assert_eq!(home.calls(), []);
        assert_eq!(reasoner.questions(), [] as [&str; 0]);
        Ok(())
    }

    /// The mute switch of the kitchen satellite.
    const KITCHEN_MUTE: &str = "switch.carson_kitchen_mute_microphones";

    /// AC-20.7-1.
    #[tokio::test(start_paused = true)]
    async fn ac_20_7_1_mute_turns_on_the_switch_after_the_reply() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (_cache, conversation) = pausing(&home, &Arc::default(), &["mute"])?;
        let Handled { text, after } = conversation.handle("mute", in_kitchen()).await?;
        assert_eq!((text.as_str(), home.calls()), ("Muting.", Vec::new()));
        after.expect("the mute call").await?;
        assert_eq!(home.calls(), [service("switch", "turn_on", KITCHEN_MUTE)]);
        Ok(())
    }

    /// The texts that `home` announced on `satellite`, in order.
    fn announced_on(home: &FakeHome, satellite: &str) -> Vec<String> {
        let calls = home.calls();
        let on = calls.iter().filter(|call| call.target == [satellite]);
        let texts = on.filter_map(|call| call.data.get("message")?.as_str());
        texts.map(str::to_owned).collect()
    }

    /// A store with "chicken" of the kitchen satellite on `timer.jarvis_1` and "pizza" of `office`
    /// on `pizza`.
    fn kitchen_and_office(office: &str, pizza: &str) -> Arc<FakeTimerStore> {
        let store = stored(&[(J1, "chicken"), (pizza, "pizza")]);
        let timer = Timer {
            satellite: Some(office.to_owned()),
            ..named("pizza", false)
        };
        let saved = store.timers.lock();
        saved
            .expect("no test panics")
            .timers
            .insert(pizza.to_owned(), timer);
        store
    }

    /// Finishes the timer of each of `helpers` in the timer desk of `conversation`.
    async fn finish(conversation: &Conversation, helpers: &[&str]) {
        let ended = helpers.iter().map(|helper| {
            let (entity_id, end) = ((*helper).to_owned(), TimerEnd::Finished);
            TimerInput::Event(Event::TimerEnded { entity_id, end })
        });
        feed(conversation, ended.collect()).await;
    }

    /// A conversation on `home` and `reasoner`, whose System Two steps wait for the test, whose
    /// classifier gives `unknown` and then `mute`, and whose timers of `kitchen_and_office` ring.
    /// Also the System Two job of "plan dinner" from the kitchen satellite.
    async fn ringing(
        home: &Arc<FakeHome>,
        reasoner: &Arc<FakeReasoner>,
        office: &str,
    ) -> anyhow::Result<(Conversation, JoinHandle<anyhow::Result<()>>)> {
        let pizza = "timer.jarvis_2";
        let store = kitchen_and_office(office, pizza);
        let labels = ["unknown", "mute"].map(|label| Prediction {
            ranked: vec![(label.to_owned(), 0.9)],
            slots: Vec::new(),
        });
        let (_cache, mut conversation) = desked(home, labels.to_vec(), &store, "active").await;
        conversation.two.reasoner = Arc::clone(reasoner) as _;
        conversation.two.timeout = Duration::from_secs(3600);
        reasoner.hold_steps();
        finish(&conversation, &[J1, pizza]).await;
        let deferred = conversation.handle("plan dinner", in_kitchen()).await?;
        let job = tokio::spawn(deferred.after.expect("a System Two job"));
        Ok((conversation, job))
    }

    /// AC-20.7-2.
    #[tokio::test(start_paused = true)]
    async fn ac_20_7_2_mute_ends_the_ring_and_the_job_there() -> anyhow::Result<()> {
        let (home, reasoner) = (Arc::default(), Arc::default());
        let office = "assist_satellite.carson_office";
        let (conversation, job) = ringing(&home, &reasoner, office).await?;
        tokio::time::sleep(Duration::from_secs(16)).await;
        let step = reasoner.take_step().expect("the answer waits");
        let rang = announced_on(&home, SATELLITE);
        assert_eq!(in_the_kitchen(&conversation, "mute").await?, "Muting.");
        _ = step.send(Scripted::Sentence("Pasta."));
        tokio::time::sleep(Duration::from_millis(1)).await;
        drop(reasoner.take_step());
        job.await??;
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert_eq!(announced_on(&home, SATELLITE), rang);
        assert_eq!(announced_on(&home, office).len(), 8);
        Ok(())
    }

    /// AC-20.7-3.
    #[tokio::test(start_paused = true)]
    async fn ac_20_7_3_mute_without_a_switch_fails() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (cache, conversation) = pausing(&home, &Arc::default(), &["mute", "mute"])?;
        let typed = Context {
            device_id: Some(KITCHEN.to_owned()),
            ..Context::default()
        };
        let failure = "Sorry, I could not do that.";
        assert_eq!(settled(&conversation, "mute", typed).await?, failure);
        cache.send_modify(|cache| {
            let entities = Arc::make_mut(&mut cache.entities);
            entities.retain(|entity| entity.entity_id.0 != KITCHEN_MUTE);
        });
        assert_eq!(in_the_kitchen(&conversation, "mute").await?, failure);
        assert_eq!(home.calls(), []);
        Ok(())
    }
    /// `pausing` on `home` with a mute desk on `home`, whose classifier gives `mute` with the
    /// duration "ten minutes".
    fn muting(home: &Arc<FakeHome>) -> anyhow::Result<(watch::Sender<StateCache>, Conversation)> {
        let (cache, mut conversation) = pausing(home, &Arc::default(), &[])?;
        let classifier = FakeClassifier::default();
        let (name, value) = ("duration".to_owned(), "ten minutes".to_owned());
        let (ranked, slots) = (vec![("mute".to_owned(), 0.9)], vec![Slot { name, value }]);
        classifier.script(Prediction { ranked, slots });
        let current = CurrentClassifier::new(FIXTURE.to_owned(), Arc::new(classifier));
        let clock = Arc::new(FakeClock(Timestamp::UNIX_EPOCH));
        let desk = fakes::mute_desk_on(Arc::clone(home) as _, clock, &cache.subscribe());
        (conversation.classifier, conversation.mutes) = (Arc::new(current), desk);
        Ok((cache, conversation))
    }

    /// AC-20.8-1.
    #[tokio::test(start_paused = true)]
    async fn ac_20_8_1_timed_mute_ends_after_its_duration() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let (cache, conversation) = muting(&home)?;
        fakes::switch_kitchen(&cache, "on", 1);
        let reply = in_the_kitchen(&conversation, "mute for ten minutes").await?;
        assert_eq!(reply, "Muting for ten minutes.");
        tokio::time::sleep(Duration::from_millis(599_999)).await;
        let on = service("switch", "turn_on", KITCHEN_MUTE);
        assert_eq!(home.calls(), slice::from_ref(&on), "unmuted before the end");
        tokio::time::sleep(Duration::from_millis(2)).await;
        let off = service("switch", "turn_off", KITCHEN_MUTE);
        assert_eq!(home.calls(), [on, off]);
        Ok(())
    }

    /// The answer to "resume" from the satellite device `device` and the house, when the classifier
    /// gives `resume` and each of `paused` is `paused` at its second.
    async fn resumed(
        device: Option<&str>,
        paused: &[(&str, i64)],
    ) -> anyhow::Result<(Handled, Arc<FakeHome>)> {
        commanded("resume", device, "paused", paused).await
    }

    /// The answer to `label` from the satellite device `device` and the house, when the classifier
    /// gives `label` and each of `changed` has the state `state` at its second.
    async fn commanded(
        label: &str,
        device: Option<&str>,
        state: &str,
        changed: &[(&str, i64)],
    ) -> anyhow::Result<(Handled, Arc<FakeHome>)> {
        acted(bare(label), device, |cache| restate(cache, state, changed)).await
    }

    /// The answer to `prediction` from the satellite device `device` and the house, after `change`
    /// of the hot cache.
    async fn acted(
        prediction: Prediction,
        device: Option<&str>,
        change: impl FnOnce(&mut StateCache),
    ) -> anyhow::Result<(Handled, Arc<FakeHome>)> {
        let (home, classifier) = (Arc::new(FakeHome::default()), FakeClassifier::default());
        let label = prediction.ranked[0].0.clone();
        classifier.script(prediction);
        let (cache, _changes, mut conversation) =
            still_with(&home, "idle", Arc::new(classifier), Arc::default());
        cache.send_modify(change);
        let catalog = crate::load_catalog(Path::new("intents.toml"))?;
        let pools = crate::load_pools(Path::new("responses.toml"), &catalog)?;
        conversation.pools = Arc::new(ArcSwap::from_pointee(pools));
        let context = Context {
            device_id: device.map(str::to_owned),
            satellite_id: device.map(|_| SATELLITE.to_owned()),
            ..Context::default()
        };
        Ok((conversation.handle(&label, context).await?, home))
    }

    /// Gives each of `changed` the state `state`, changed at its second, in `cache`.
    fn restate(cache: &mut StateCache, state: &str, changed: &[(&str, i64)]) {
        for &(id, second) in changed {
            let mut changed = State::clone(&cache.states[id]);
            changed.state = state.to_owned();
            changed.last_updated = Timestamp::from_second(second).expect("a time");
            cache.states.insert(Arc::from(id), Arc::new(changed));
        }
    }

    /// The `media_player.media_play` call on `target`.
    fn play(target: &str) -> ServiceCall {
        service("media_player", "media_play", target)
    }

    /// AC-21.2-3.
    #[tokio::test(start_paused = true)]
    async fn ac_21_2_3_resume_plays_the_tv_paused_last_in_the_living_room() -> anyhow::Result<()> {
        let (speaker, tv) = (
            "media_player.carson_living_room",
            "media_player.living_room",
        );
        let living_room = Some("b80f5f77cdcc0c658356532eff4e844c");
        let (handled, home) = resumed(living_room, &[(speaker, 0), (tv, 300)]).await?;
        assert_eq!(handled.text, "Resuming the TV.");
        assert_eq!(home.calls(), [], "a call before the reply");
        handled.after.expect("a call").await?;
        assert_eq!(home.calls(), [play(tv)]);
        Ok(())
    }

    /// AC-21.2-4.
    #[tokio::test(start_paused = true)]
    async fn ac_21_2_4_resume_plays_the_paused_office_speaker() -> anyhow::Result<()> {
        let speaker = "media_player.carson_office";
        let (handled, home) = resumed(Some(OFFICE), &[(speaker, 0)]).await?;
        assert_eq!(handled.text, "Resuming the music.");
        handled.after.expect("a call").await?;
        assert_eq!(home.calls(), [play(speaker)]);
        Ok(())
    }

    /// AC-21.2-5.
    #[tokio::test(start_paused = true)]
    async fn ac_21_2_5_nothing_paused_or_no_satellite_replies_with_no_call() -> anyhow::Result<()> {
        for device in [Some(OFFICE), None] {
            let (handled, home) = resumed(device, &[("media_player.living_room", 0)]).await?;
            assert_eq!(handled.text, "Nothing is paused.", "{device:?}");
            assert!(
                handled.after.is_none() && home.calls().is_empty(),
                "{device:?}"
            );
        }
        Ok(())
    }

    /// The `media_player.shuffle_set` call on `target` with `shuffle`.
    fn shuffle_set(target: &str, shuffle: bool) -> ServiceCall {
        let mut call = service("media_player", "shuffle_set", target);
        call.data.insert("shuffle".to_owned(), Value::Bool(shuffle));
        call
    }

    /// AC-22.2-1.
    #[tokio::test(start_paused = true)]
    async fn ac_22_2_1_shuffle_on_calls_the_playing_kitchen_speaker() -> anyhow::Result<()> {
        let speaker = "media_player.carson_kitchen";
        let playing = [(speaker, 0)];
        let (handled, home) = commanded("shuffle_on", Some(OFFICE), "playing", &playing).await?;
        assert_eq!(handled.text, "Shuffle is on.");
        assert_eq!(home.calls(), [], "a call before the reply");
        handled.after.expect("a call").await?;
        assert_eq!(home.calls(), [shuffle_set(speaker, true)]);
        Ok(())
    }

    /// AC-22.2-2.
    #[tokio::test(start_paused = true)]
    async fn ac_22_2_2_shuffle_off_prefers_the_room_then_the_latest() -> anyhow::Result<()> {
        let (kitchen, office) = ("media_player.carson_kitchen", "media_player.carson_office");
        let playing = [(kitchen, 43_200), (office, 43_500)];
        for (device, target) in [(Some(KITCHEN), kitchen), (None, office)] {
            let (handled, home) = commanded("shuffle_off", device, "playing", &playing).await?;
            assert_eq!(handled.text, "Shuffle is off.", "{device:?}");
            handled.after.expect("a call").await?;
            assert_eq!(home.calls(), [shuffle_set(target, false)], "{device:?}");
        }
        Ok(())
    }

    /// AC-22.2-3.
    #[tokio::test(start_paused = true)]
    async fn ac_22_2_3_no_playing_speaker_replies_with_no_call() -> anyhow::Result<()> {
        for playing in [&[][..], &[("media_player.living_room", 0)]] {
            let (handled, home) = commanded("shuffle_on", Some(OFFICE), "playing", playing).await?;
            let replies = ["Nothing is playing.", "No music is playing."];
            assert!(replies.contains(&handled.text.as_str()), "{playing:?}");
            assert!(
                handled.after.is_none() && home.calls().is_empty(),
                "{playing:?}"
            );
        }
        Ok(())
    }

    /// The replies of the pool `nothing_playing`.
    const NOTHING_PLAYING: [&str; 2] = ["Nothing is playing.", "No music is playing."];

    /// The Living Room satellite device.
    const LIVING_ROOM: &str = "b80f5f77cdcc0c658356532eff4e844c";

    /// The playing speakers of AC-25.1-1, in the order of the hot cache.
    const THREE: [&str; 3] = [
        SPEAKER,
        "media_player.carson_living_room_media_player",
        "media_player.downstairs",
    ];

    /// A prediction of `label` with 0.9 and no slots.
    fn bare(label: &str) -> Prediction {
        let ranked = vec![(label.to_owned(), 0.9)];
        Prediction {
            ranked,
            slots: Vec::new(),
        }
    }

    /// Gives each of `speakers` the state `playing` in `cache`.
    fn set_playing(cache: &mut StateCache, speakers: &[&str]) {
        let changed: Vec<(&str, i64)> = speakers.iter().map(|&id| (id, 0)).collect();
        restate(cache, "playing", &changed);
    }

    /// Gives `cache` the states of AC-25.1-1, with `tv` for the Apple TV.
    fn playing_three(cache: &mut StateCache, tv: &str) {
        restate(
            cache,
            "unavailable",
            &[("media_player.carson_living_room", 0)],
        );
        restate(cache, tv, &[("media_player.living_room", 0)]);
        set_playing(cache, &THREE);
    }

    /// The `media_player.media_pause` call on `speakers`.
    fn pause_on(speakers: &[&str]) -> ServiceCall {
        let mut call = service("media_player", "media_pause", speakers[0]);
        call.target = speakers.iter().map(|&id| id.to_owned()).collect();
        call
    }

    /// AC-25.2-1.
    #[tokio::test(start_paused = true)]
    async fn ac_25_2_1_pause_calls_each_playing_speaker_of_the_house() -> anyhow::Result<()> {
        for tv in ["idle", "playing"] {
            let change = |cache: &mut StateCache| playing_three(cache, tv);
            let (handled, home) = acted(bare("music_pause"), Some(LIVING_ROOM), change).await?;
            assert_eq!(handled.text, "Pausing the music.", "{tv}");
            assert_eq!(home.calls(), [], "a call before the reply");
            handled.after.expect("a call").await?;
            assert_eq!(home.calls(), [pause_on(&THREE)], "{tv}");
        }
        Ok(())
    }

    /// AC-25.2-2.
    #[tokio::test(start_paused = true)]
    async fn ac_25_2_2_pause_with_nothing_playing_replies_with_no_call() -> anyhow::Result<()> {
        let change = |cache: &mut StateCache| {
            restate(cache, "playing", &[("media_player.living_room", 0)]);
            restate(cache, "paused", &[("media_player.carson_office", 0)]);
        };
        let (handled, home) = acted(bare("music_pause"), Some(LIVING_ROOM), change).await?;
        assert!(
            NOTHING_PLAYING.contains(&handled.text.as_str()),
            "{}",
            handled.text
        );
        assert!(handled.after.is_none() && home.calls().is_empty());
        Ok(())
    }

    /// AC-25.2-5.
    #[tokio::test(start_paused = true)]
    async fn ac_25_2_5_named_group_pauses_only_the_group() -> anyhow::Result<()> {
        let (group, office) = ("media_player.downstairs", "media_player.carson_office");
        for (speakers, target) in [([group, office], group), ([SPEAKER, office], SPEAKER)] {
            let prediction = predicted("music_pause", 0.9, ("area", "downstairs speakers"));
            let change = |cache: &mut StateCache| set_playing(cache, &speakers);
            let (handled, home) = acted(prediction, Some(OFFICE), change).await?;
            handled.after.expect("a call").await?;
            assert_eq!(home.calls(), [pause_on(&[target])], "{speakers:?}");
        }
        Ok(())
    }

    /// AC-25.2-6.
    #[tokio::test(start_paused = true)]
    async fn ac_25_2_6_next_keeps_the_lowest_speaker_of_the_room() -> anyhow::Result<()> {
        let change = |cache: &mut StateCache| playing_three(cache, "idle");
        let (handled, home) = acted(bare("music_next"), Some(LIVING_ROOM), change).await?;
        handled.after.expect("a call").await?;
        let next = service(
            "media_player",
            "media_next_track",
            "media_player.carson_living_room",
        );
        assert_eq!(home.calls(), [next]);
        Ok(())
    }

    /// The prompt of the clip sessions in the pools of the tests.
    const PROMPT: &str = "Say the wake word.";

    /// The parts of a clip test.
    struct Clipping {
        /// The hot cache.
        cache: watch::Sender<StateCache>,
        /// The classifier, which gives `lights_on` with the kitchen area twice.
        classifier: Arc<FakeClassifier>,
        /// The log of the requests.
        log: Arc<FakeLog>,
        /// The store of the clips.
        store: Arc<FakeClipStore>,
        /// The clock of the clip desk.
        clock: Arc<SetClock>,
        /// The conversation, which runs its clip prompts.
        conversation: Conversation,
    }

    /// A [`Clipping`] on `home` with the satellite in the state `value` and the clip desk clock
    /// at the Unix epoch.
    fn clipping(home: &Arc<FakeHome>, value: &str) -> Clipping {
        let classifier = lights();
        classifier.script(predicted("lights_on", 0.9, ("area", "kitchen")));
        let (cache, _changes, mut conversation) =
            still_with(home, value, Arc::clone(&classifier) as _, Arc::default());
        let log = Arc::new(FakeLog::default());
        conversation.recorder.writer = start_writer(Arc::clone(&log) as _).0;
        let clock = Arc::new(SetClock(Mutex::new(Timestamp::UNIX_EPOCH)));
        let (store, clips, prompts) = fakes::clip_desk(Arc::clone(&clock) as _);
        conversation.clips = clips;
        let running = conversation.clone();
        tokio::spawn(async move { running.run_clips(prompts).await });
        Clipping {
            cache,
            classifier,
            log,
            store,
            clock,
            conversation,
        }
    }

    /// Starts the clip session of the satellite and `person.sam` in `clipping`.
    async fn start_clips(clipping: &Clipping) {
        let sam = EntityId("person.sam".to_owned());
        let started = clipping.conversation.clips.start(SATELLITE, sam).await;
        started.expect("a session");
    }

    /// Lets the queue items that wait for the margin run.
    async fn settle() {
        tokio::time::sleep(MARGIN * 2).await;
    }

    /// The satellite and the text of each ask of `home`, in order.
    fn asked_on(home: &FakeHome) -> Vec<(Vec<String>, String)> {
        let calls = home.calls();
        let asks = calls.iter().filter_map(|call| {
            let text = call.data.get("start_message")?.as_str()?;
            Some((call.target.clone(), text.to_owned()))
        });
        asks.collect()
    }

    /// AC-23.2-1.
    #[tokio::test(start_paused = true)]
    async fn ac_23_2_1_the_prompt_waits_for_the_idle_satellite() {
        let home = Arc::new(FakeHome::default());
        let clipping = clipping(&home, "responding");
        start_clips(&clipping).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(asks(&home), [] as [&str; 0], "a prompt came while busy");
        set(&clipping.cache, "idle");
        settle().await;
        let kitchen = vec![SATELLITE.to_owned()];
        assert_eq!(asked_on(&home), [(kitchen, PROMPT.to_owned())]);
    }

    /// The person and the audio of each clip of `store`.
    fn kept(store: &FakeClipStore) -> Vec<(String, Audio)> {
        let clips = store.clips.lock().expect("a lock");
        let kept = clips
            .iter()
            .map(|(clip, audio)| (clip.person.0.clone(), audio.clone()));
        kept.collect()
    }

    /// AC-23.2-2.
    #[tokio::test(start_paused = true)]
    async fn ac_23_2_2_an_answer_is_a_clip_and_no_request() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let clipping = clipping(&home, "idle");
        start_clips(&clipping).await;
        settle().await;
        let audio = utter(&clipping.conversation, "Carson", vec![4, -5, 6], 0);
        let conversation = &clipping.conversation;
        let handled = conversation.handle("Carson", on_satellite()).await?;
        assert_eq!(handled.text, "");
        settle().await;
        assert_eq!(kept(&clipping.store), [("person.sam".to_owned(), audio)]);
        assert_eq!(clipping.classifier.calls(), [], "a prediction");
        assert_eq!(written(&clipping.log).await, [], "a record");
        assert_eq!(asks(&home), [PROMPT, PROMPT]);
        assert_eq!(home.calls().len(), 2, "a service call");
        Ok(())
    }

    /// AC-23.2-3.
    #[tokio::test(start_paused = true)]
    async fn ac_23_2_3_stop_ends_the_session() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let clipping = clipping(&home, "idle");
        start_clips(&clipping).await;
        settle().await;
        let conversation = &clipping.conversation;
        let handled = conversation.handle("stop", on_satellite()).await?;
        assert_eq!(handled.text, "Okay.");
        settle().await;
        assert_eq!(kept(&clipping.store), []);
        assert_eq!(asks(&home), [PROMPT]);
        Ok(())
    }

    /// The reply of "turn on the lights" from `satellite` in `clipping`, and the `turn_on` calls of
    /// `home` and the records after its work.
    async fn lights_from(
        clipping: &Clipping,
        home: &FakeHome,
        satellite: &str,
    ) -> anyhow::Result<(String, usize, usize)> {
        let context = Context {
            satellite_id: Some(satellite.to_owned()),
            ..Context::default()
        };
        let conversation = &clipping.conversation;
        let handled = conversation.handle("turn on the lights", context).await?;
        handled
            .after
            .ok_or_else(|| anyhow::anyhow!("no call"))?
            .await?;
        let calls = home.calls();
        let lights = calls.iter().filter(|call| call.service == "turn_on");
        Ok((
            handled.text,
            lights.count(),
            written(&clipping.log).await.len(),
        ))
    }

    /// AC-23.2-4.
    #[tokio::test(start_paused = true)]
    async fn ac_23_2_4_other_satellites_and_late_answers_are_requests() -> anyhow::Result<()> {
        let home = Arc::new(FakeHome::default());
        let clipping = clipping(&home, "idle");
        start_clips(&clipping).await;
        settle().await;
        let (office, calls, records) = lights_from(&clipping, &home, OFFICE_SATELLITE).await?;
        let replies = ["Lights on.", "Done."];
        assert!(replies.contains(&office.as_str()), "{office:?}");
        assert_eq!((calls, records), (1, 1));
        *clipping.clock.0.lock().expect("a lock") += Duration::from_secs(16);
        let (kitchen, calls, records) = lights_from(&clipping, &home, SATELLITE).await?;
        assert!(replies.contains(&kitchen.as_str()), "{kitchen:?}");
        assert_eq!((calls, records), (2, 2));
        Ok(())
    }

    /// AC-23.2-5.
    #[tokio::test(start_paused = true)]
    async fn ac_23_2_5_stop_drops_the_waiting_prompt() {
        let home = Arc::new(FakeHome::default());
        let clipping = clipping(&home, "responding");
        start_clips(&clipping).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        clipping.conversation.clips.stop(SATELLITE).await;
        set(&clipping.cache, "idle");
        settle().await;
        assert_eq!(asks(&home), [] as [&str; 0]);
    }
}
