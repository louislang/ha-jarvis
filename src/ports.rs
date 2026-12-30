//! Port traits and their data types.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use jiff::Timestamp;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde_json::Map;
use serde_json::Value;

use crate::Device;
use crate::domain::decide::PluginCall;
use crate::domain::decide::Question;
use crate::domain::feedback::Deferred;
use crate::domain::feedback::Interaction;
use crate::domain::feedback::Mark;
use crate::domain::feedback::Spoken;
use crate::domain::learn::LearnedIntent;
use crate::domain::learn::PluginRequest;
use crate::domain::model::Prediction;
use crate::domain::speaker::Person;
use crate::domain::speaker::Source;
use crate::domain::speech::Audio;
use crate::domain::state::EntityId;
use crate::domain::state::Event;
use crate::domain::state::HomeConfig;
use crate::domain::state::ServiceCall;
use crate::domain::state::Snapshot;
use crate::domain::training::TrainingSet;

/// The name and the version that Jarvis gives to HA.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// The program name.
    pub name: String,
    /// The program version.
    pub version: String,
}

/// Background work that the caller starts after it sends the reply.
pub type Work = BoxFuture<'static, anyhow::Result<()>>;

/// The reply to a request and the work after it.
#[must_use]
pub struct Handled {
    /// The text to speak.
    pub text: String,
    /// The background work, if any.
    pub after: Option<Work>,
}

/// The IDs that HA sends with a transcript.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Context {
    /// The HA conversation.
    pub conversation_id: Option<String>,
    /// The HA device of the satellite.
    pub device_id: Option<String>,
    /// The satellite entity.
    pub satellite_id: Option<String>,
}

/// The driving port that the Wyoming server calls.
#[async_trait]
pub trait Assistant: Send + Sync {
    /// The name and the version of the conversation agent.
    fn info(&self) -> Info;

    /// A listen session for the audio of one utterance.
    ///
    /// # Errors
    ///
    /// The session cannot start.
    fn listen(&self) -> anyhow::Result<Box<dyn Listening>>;

    /// The reply to the transcript `text` in `context` and the work after it.
    async fn handle(&self, text: &str, context: Context) -> anyhow::Result<Handled>;

    /// The audio of `text`.
    async fn speak(&self, text: &str) -> anyhow::Result<Arc<Audio>>;
}

/// The house: HA states, registries, events and service calls.
#[async_trait]
pub trait Home: Send + Sync {
    /// Loads the states, the registries, the configuration and the user of the token.
    async fn snapshot(&self) -> anyhow::Result<Snapshot>;

    /// The changes in HA, in order.
    fn events(&self) -> BoxStream<'static, Event>;

    /// Calls a service. Gives the response data when `call.return_response` is true.
    async fn call(&self, call: ServiceCall) -> anyhow::Result<Option<Value>>;

    /// Speaks `text` on the satellite entity `satellite` with no preannounce sound. Returns
    /// after the satellite plays the audio.
    async fn announce(&self, satellite: &str, text: &str) -> anyhow::Result<()>;

    /// Speaks `question` on the satellite entity `satellite`, then listens without the wake word.
    async fn ask(&self, satellite: &str, question: &str) -> anyhow::Result<()>;

    /// Runs `text` through the HA conversation agent for the device of the satellite entity
    /// `satellite`, with no speech.
    async fn assist(&self, satellite: &str, text: &str) -> anyhow::Result<()>;
}

/// The System One model.
#[async_trait]
pub trait Classifier: Send + Sync {
    /// The label probabilities and the slots of the normalized transcript `text` in `context`.
    async fn predict(&self, context: &str, text: &str) -> anyhow::Result<Prediction>;
}

/// System Two: the remote model for the requests that System One cannot classify.
#[async_trait]
pub trait Reasoner: Send + Sync {
    /// Sends one small request when the last request is `openai.warm_idle_s` or more ago, so that
    /// the next request does not open a new connection.
    async fn warm(&self) -> anyhow::Result<()>;

    /// The steps of the answer to `question`, each step as soon as it is complete.
    fn answer(&self, question: &Question) -> BoxStream<'static, anyhow::Result<Step>>;

    /// `n` new responses for the pool `pool`, which has the responses `existing` and can use the
    /// template variables `variables`.
    async fn generate(
        &self,
        pool: &str,
        existing: &[String],
        variables: &BTreeSet<String>,
        n: usize,
    ) -> anyhow::Result<Vec<String>>;

    /// `n` new examples of the label `target` in `[value](slot)` markup, with only the slots
    /// `slots`, from the seed examples of each intent in `seeds`. For `unknown`, `n` requests
    /// that match none of the intents in `seeds`.
    async fn paraphrase(
        &self,
        target: &str,
        seeds: &BTreeMap<String, Vec<String>>,
        slots: &BTreeSet<String>,
        n: usize,
    ) -> anyhow::Result<Vec<String>>;

    /// The embedding of each of `texts`, in order.
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>>;

    /// A learned intent for the requests `texts`, unlike `intents`, with the plugin tools `tools`.
    async fn propose(
        &self,
        texts: &[String],
        intents: &[String],
        tools: &[Tool],
    ) -> anyhow::Result<LearnedIntent>;
}

/// One step of a System Two answer.
#[derive(Debug)]
pub enum Step {
    /// A complete sentence to speak.
    Sentence(String),
    /// A service call to run. The answer continues after the consumer sends the result of the
    /// call on the sender.
    Call(ServiceCall, oneshot::Sender<anyhow::Result<Option<Value>>>),
    /// A read of the entity states of the area with this name or alias. The answer continues
    /// after the consumer sends the states on the sender.
    States(String, oneshot::Sender<anyhow::Result<Option<Value>>>),
    /// A plugin call. The answer continues after the consumer sends the result on the sender.
    Plugin(PluginCall, oneshot::Sender<anyhow::Result<Option<Value>>>),
    /// A question to the user. The answer ends, and the next answer continues it.
    Ask {
        /// The question text.
        question: String,
        /// The ID of the response that asks.
        response_id: String,
        /// The ID of the `ask_user` call.
        call_id: String,
    },
    /// The answer is complete.
    Done,
}

/// Opens System One model folders.
#[async_trait]
pub trait ModelLoader: Send + Sync {
    /// The classifier of the model folder `dir`, run on `device`.
    async fn load(&self, dir: &Path, device: Device) -> anyhow::Result<Arc<dyn Classifier>>;
}

/// The first-pass result of the audio so far, with audio positions in milliseconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Partial {
    /// The decoded text.
    pub text: String,
    /// The end of the last voiced frame, or `None` before any speech.
    pub voice_end_ms: Option<u64>,
    /// The end of the audio that the VAD has decided.
    pub vad_ms: u64,
    /// The length of the finished VAD speech segments.
    pub voiced_ms: u64,
}

/// Speech to text.
pub trait SpeechToText: Send + Sync {
    /// A new first pass of 16 kHz audio.
    ///
    /// # Errors
    ///
    /// The VAD cannot load.
    fn stream(&self) -> anyhow::Result<Box<dyn SttStream>>;

    /// The second-pass text of the 16 kHz `samples` of one utterance, or `None` without a second
    /// pass. It blocks while it decodes.
    ///
    /// # Errors
    ///
    /// The second pass gives no result.
    fn transcribe(&self, samples: &[i16]) -> anyhow::Result<Option<String>>;

    /// Keeps `phrases` as the hotwords of the next `transcribe` calls.
    fn set_hotwords(&self, phrases: &[String]);
}

/// The first pass of one utterance. `accept` blocks while it decodes.
pub trait SttStream: Send {
    /// Decodes the next `samples`.
    fn accept(&mut self, samples: &[i16]);

    /// The result of the audio so far.
    fn partial(&self) -> Partial;

    /// Drops the audio so far.
    fn reset(&mut self);

    /// Ends the open VAD speech segment, so `partial` counts its voice.
    fn flush(&mut self);
}

/// One listen session: the audio of one utterance, chunk by chunk.
#[async_trait]
pub trait Listening: Send {
    /// Accepts the 16 kHz mono `samples` of one audio chunk. Gives the transcript at a commit.
    async fn push(&mut self, samples: Vec<i16>) -> anyhow::Result<Option<String>>;

    /// The transcript of the audio so far.
    async fn finish(self: Box<Self>) -> anyhow::Result<String>;
}

/// Text to speech.
#[async_trait]
pub trait TextToSpeech: Send + Sync {
    /// The audio of `text`. Empty text gives no samples.
    async fn synth(&self, text: &str) -> anyhow::Result<Audio>;
}

/// Voice embeddings of speech.
pub trait VoiceEmbedder: Send + Sync {
    /// The voice embedding of `audio`. It blocks while it computes.
    ///
    /// # Errors
    ///
    /// The audio is too short, or the model gives no embedding.
    fn embed(&self, audio: &Audio) -> anyhow::Result<Vec<f32>>;
}

/// The voice profiles of the people.
#[async_trait]
pub trait VoiceProfiles: Send + Sync {
    /// Adds `embedding` as the voice sample of the interaction `id` to the profile of `person`.
    /// An `id` that has a sample or a pick changes nothing.
    ///
    /// # Errors
    ///
    /// The store cannot save.
    async fn enroll(&self, person: &EntityId, id: u64, embedding: &[f32]) -> anyhow::Result<()>;

    /// Sets the pick of the interaction `id` to `person`, and moves the voice sample of `id`
    /// to the profile of `person`, or removes it when `person` is `None`.
    ///
    /// # Errors
    ///
    /// The store cannot save.
    async fn assign(
        &self,
        id: u64,
        person: Option<&EntityId>,
        embedding: &[f32],
    ) -> anyhow::Result<()>;

    /// The voice similarity of `embedding` to each profile, by `person` entity ID.
    ///
    /// # Errors
    ///
    /// A sample has another length than `embedding`.
    async fn similarities(&self, embedding: &[f32]) -> anyhow::Result<BTreeMap<String, f32>>;

    /// The number of samples in the profile of `person`.
    fn sample_count(&self, person: &EntityId) -> usize;
}

/// A value that survives a restart.
pub trait Store<T>: Send + Sync {
    /// The saved value, or `None` when no value is saved.
    ///
    /// # Errors
    ///
    /// The value cannot be read or parsed.
    fn load(&self) -> anyhow::Result<Option<T>>;

    /// Saves `value`. A stop during the save keeps the last saved value.
    ///
    /// # Errors
    ///
    /// The value cannot be serialized or written.
    fn save(&self, value: &T) -> anyhow::Result<()>;
}

/// A tool that a model can call.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    /// The name of the tool.
    pub name: String,
    /// What the tool gives, for the model.
    pub description: String,
    /// The JSON schema of the arguments.
    pub parameters: Value,
}

/// A data source for one remote API.
#[async_trait]
pub trait Plugin: Send + Sync {
    /// The tool that calls the plugin.
    fn tool(&self) -> Tool;

    /// The typed result for `arguments` in the house with the HA configuration `home`.
    async fn fetch(
        &self,
        arguments: &Map<String, Value>,
        home: &HomeConfig,
    ) -> anyhow::Result<Value>;
}

/// One title of a media library.
#[derive(Clone, Debug, PartialEq)]
pub struct Title {
    /// The name in the library.
    pub name: String,
    /// The type of its section: `movie` or `show`.
    pub kind: String,
    /// The item key in the library, the Plex `ratingKey`.
    pub key: String,
    /// The ID of the server of the library, the Plex `machineIdentifier`.
    pub server: String,
}

/// The movie and show titles of a media library.
#[async_trait]
pub trait MediaLibrary: Send + Sync {
    /// Each movie and show title, in library order.
    ///
    /// # Errors
    ///
    /// A request fails or a reply does not parse.
    async fn titles(&self) -> anyhow::Result<Vec<Title>>;

    /// The key of episode `episode` of season `season` of the show with the key `show`.
    ///
    /// # Errors
    ///
    /// A request fails, a reply does not parse, or the show has no such episode.
    async fn episode(&self, show: &str, season: u64, episode: u64) -> anyhow::Result<String>;
}

/// Trains System One models.
#[async_trait]
pub trait Trainer: Send + Sync {
    /// The model folder of the run `run_id`, trained on `set`.
    ///
    /// # Errors
    ///
    /// The run fails or times out. The model folder of the run then does not exist.
    async fn train(&self, run_id: &str, set: &TrainingSet) -> anyhow::Result<PathBuf>;
}

/// The model sessions of Jarvis, which a local training run frees.
#[async_trait]
pub trait Models: Send + Sync {
    /// Drops the model sessions after the uses in progress end. Each later use fails at once
    /// until `restore`.
    async fn release(&self);

    /// Loads the model sessions again.
    ///
    /// # Errors
    ///
    /// A model cannot load. Each use then still fails.
    async fn restore(&self) -> anyhow::Result<()>;
}

/// The current time.
pub trait Clock: Send + Sync {
    /// The time now.
    fn now(&self) -> Timestamp;
}

/// Requests for new plugins, for Claude.
pub trait PluginRequests: Send + Sync {
    /// Writes `request` and gives the path of its file.
    ///
    /// # Errors
    ///
    /// The file cannot be written. The error names the path.
    fn write(&self, request: &PluginRequest) -> anyhow::Result<PathBuf>;
}

/// A change to a logged interaction.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Adds a later announce or question to the responses.
    Response(Spoken),
    /// Sets the speaker and the source, and stores the voice embedding.
    Speaker {
        /// The `person` entity of the speaker, or `None` when no speaker is known.
        speaker: Option<EntityId>,
        /// The signal that identified the speaker.
        source: Option<Source>,
        /// The voice embedding of the request, or `None` to keep the stored one.
        embedding: Option<Vec<f32>>,
    },
}

/// The interactions that `list` keeps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Filter {
    /// Every interaction.
    All,
    /// The interactions with a bad mark.
    Bad,
}

/// One page of a list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Page {
    /// The page number, from 0.
    pub number: usize,
    /// The number of items on a page.
    pub size: usize,
}

/// The log of the requests with their audio.
#[async_trait]
pub trait InteractionLog: Send + Sync {
    /// Stores `interaction` with its 16 kHz `audio`.
    async fn append(&self, interaction: Interaction, audio: Option<Audio>) -> anyhow::Result<()>;

    /// Applies `change` to the interaction `id`.
    async fn update(&self, id: u64, change: Change) -> anyhow::Result<()>;

    /// The interactions of `page` that `filter` keeps, newest first.
    async fn list(&self, filter: Filter, page: Page) -> anyhow::Result<Vec<Interaction>>;

    /// The interaction `id`, or `None` when it does not exist.
    async fn get(&self, id: u64) -> anyhow::Result<Option<Interaction>>;

    /// The audio of the interaction `id`, or `None` when it has none.
    async fn audio(&self, id: u64) -> anyhow::Result<Option<Audio>>;

    /// The voice embedding of the interaction `id`, or `None` when it has none.
    async fn embedding(&self, id: u64) -> anyhow::Result<Option<Vec<f32>>>;

    /// Stores `mark` instead of the earlier mark of its interaction and target. A `None` value
    /// removes the earlier mark.
    async fn mark(&self, mark: Mark) -> anyhow::Result<()>;

    /// The interactions with a mark, oldest first.
    async fn marked(&self) -> anyhow::Result<Vec<Interaction>>;

    /// The System Two requests after `since` without a bad action mark, oldest first. A dialog
    /// answer is not a request.
    async fn deferred(&self, since: Timestamp) -> anyhow::Result<Vec<Deferred>>;

    /// Deletes the audio older than `log.audio_days`, and the unmarked records older than
    /// `log.record_days` that no marked record links to.
    async fn prune(&self, now: Timestamp) -> anyhow::Result<()>;
}

/// A value that one row of `jarvis.db` keeps.
#[async_trait]
pub trait RowStore<T>: Send + Sync {
    /// The saved value, or the default value when none is saved.
    async fn load(&self) -> anyhow::Result<T>;

    /// Saves `value` instead of the saved value.
    async fn save(&self, value: &T) -> anyhow::Result<()>;
}

/// One recording of the wake word by one person through one satellite.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    /// The time of the answer.
    pub time: Timestamp,
    /// The satellite entity that recorded it.
    pub satellite: EntityId,
    /// The `person` entity of the speaker.
    pub person: EntityId,
    /// The transcript of the answer.
    pub transcript: String,
}

/// The stored clips of the wake word.
#[async_trait]
pub trait ClipStore: Send + Sync {
    /// Stores `clip` with its 16 kHz `audio`.
    async fn add(&self, clip: Clip, audio: Audio) -> anyhow::Result<()>;
}

/// The driving port that the web server calls to review the logged interactions.
#[async_trait]
pub trait Review: Send + Sync {
    /// The interactions of `page` that `filter` keeps, newest first.
    async fn list(&self, filter: Filter, page: Page) -> anyhow::Result<Vec<Interaction>>;

    /// The audio of the interaction `id`, or `None` when it has none.
    async fn audio(&self, id: u64) -> anyhow::Result<Option<Audio>>;

    /// Stores `mark` in the log and applies it to the feedback model.
    ///
    /// # Errors
    ///
    /// The correction is not an intent name, the interaction does not exist, or the log fails.
    async fn mark(&self, mark: Mark) -> anyhow::Result<()>;

    /// The names that a correction can have.
    fn intents(&self) -> Vec<String>;

    /// The `pending` learned entries, in file order.
    ///
    /// # Errors
    ///
    /// The learned intents file cannot load.
    fn proposals(&self) -> anyhow::Result<Vec<LearnedIntent>>;

    /// Sets the `pending` learned entry `name` to `active` with `approve`, else to `rejected`.
    ///
    /// # Errors
    ///
    /// No `pending` entry has the name, or the file cannot load or save. The file does not
    /// change.
    async fn resolve(&self, name: &str, approve: bool) -> Result<(), Unresolved>;

    /// The people of the house, from the hot cache.
    fn people(&self) -> Vec<Person>;

    /// Sets `person` as the speaker of the interaction `id`, and moves its voice sample to the
    /// profile of `person`, or removes it when `person` is `None`.
    ///
    /// # Errors
    ///
    /// `person` is not one of `people`, the interaction has no embedding, or a store fails.
    async fn assign(&self, id: u64, person: Option<EntityId>) -> Result<(), Unassigned>;
}

/// Why a review does not resolve a learned entry.
#[must_use]
#[derive(Debug)]
pub enum Unresolved {
    /// No `pending` entry has the name.
    NotPending,
    /// The learned intents file cannot load or save, or the pools task stopped.
    Failed(anyhow::Error),
}

/// Why a review does not assign the speaker of an interaction.
#[must_use]
#[derive(Debug)]
pub enum Unassigned {
    /// The person is not one of the people of the house.
    NotPerson,
    /// The interaction has no voice embedding.
    NotFound,
    /// The voice profiles or the log fail.
    Failed(anyhow::Error),
}

/// What Jarvis does now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Jarvis answers requests.
    #[default]
    Online,
    /// A local training run uses the GPU.
    Training,
    /// Jarvis restarts.
    Restarting,
    /// Jarvis does not answer.
    Offline,
}

/// The status of Jarvis in the Jarvis tab.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Status {
    /// What Jarvis does now.
    pub state: State,
    /// A message for the user, for example a rollback.
    pub message: Option<String>,
}

/// A field of the settings form with its value in the configuration file.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Setting {
    /// The group of the field in the form.
    pub group: &'static str,
    /// The dotted name, for example `asr.endpoint_ms`.
    pub name: String,
    /// A JSON number, string or list of strings.
    pub value: Value,
}

/// The longest wait of a service check for an answer.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a service check of the setup page fails.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CheckFailure {
    /// No connection, or no answer within [`CHECK_TIMEOUT`].
    Unreachable,
    /// The service refuses the token or the user.
    Refused,
}

impl CheckFailure {
    /// The result of an HTTP check from the status `status`, or `None` without an answer.
    ///
    /// # Errors
    ///
    /// 401 gives `Refused`. Each other status except 200, or no answer, gives `Unreachable`.
    pub fn http(status: Option<u16>) -> Result<(), Self> {
        match status {
            Some(200) => Ok(()),
            Some(401) => Err(Self::Refused),
            _ => Err(Self::Unreachable),
        }
    }
}

/// A service that the setup page checks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Service {
    /// Home Assistant.
    Home,
    /// The `OpenAI` API.
    OpenAi,
    /// The Plex server.
    Plex,
    /// The MQTT broker.
    Mqtt,
}

/// The values of the setup page.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SetupForm {
    /// The setup code, which is `JARVIS_WEB_TOKEN`.
    pub code: String,
    /// The URL of HA, for example `http://homeassistant.local:8123`.
    pub ha_url: String,
    /// The long-lived access token of HA.
    pub ha_token: String,
    /// The `OpenAI` API key.
    pub openai_key: String,
    /// The URL of the Plex server, or `None` for no Plex plugin.
    #[serde(default, deserialize_with = "filled")]
    pub plex_url: Option<String>,
    /// The Plex token.
    #[serde(default, deserialize_with = "filled")]
    pub plex_token: Option<String>,
    /// The URL of the MQTT broker, or `None` for no status entity.
    #[serde(default, deserialize_with = "filled")]
    pub mqtt_url: Option<String>,
    /// The user of the MQTT broker.
    #[serde(default, deserialize_with = "filled")]
    pub mqtt_username: Option<String>,
    /// The password of the MQTT user.
    #[serde(default, deserialize_with = "filled")]
    pub mqtt_password: Option<String>,
}

/// `None` for an empty field, because a form sends each field, also an empty one.
fn filled<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let value: Option<String> = Option::deserialize(deserializer)?;
    Ok(value.filter(|text| !text.is_empty()))
}

/// The driving port that the setup page calls to check and save the values of a new host.
#[async_trait]
pub trait Setup: Send + Sync {
    /// Checks each service of `form`, then saves its values.
    ///
    /// # Errors
    ///
    /// Each failed check, with its service. Nothing is saved.
    async fn save(&self, form: SetupForm) -> Result<(), Vec<(Service, CheckFailure)>>;
}

/// Why Jarvis refuses a save of the settings.
#[must_use]
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// The new file does not pass the checks of the start. The message names the field.
    Invalid(String),
    /// Another save restarts Jarvis, or a training run is active.
    Busy,
    /// The satellite has no mute switch.
    Missing,
}

/// A muted satellite in the Jarvis tab.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Muted {
    /// The `assist_satellite` entity.
    pub satellite: EntityId,
    /// The name of the satellite entity.
    pub name: String,
    /// The end of its timed voice mute.
    pub until: Option<Timestamp>,
}

/// A satellite in the clip list of the Jarvis tab.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Satellite {
    /// The `assist_satellite` entity.
    pub satellite: EntityId,
    /// The name of the satellite entity.
    pub name: String,
}

/// A live clip session in the Jarvis tab.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ClipSession {
    /// The `assist_satellite` entity.
    pub satellite: EntityId,
    /// The `person` entity of the speaker.
    pub person: EntityId,
    /// The number of stored clips.
    pub clips: u64,
}

/// The satellites and the live clip sessions in the Jarvis tab.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Clips {
    /// Each `assist_satellite` entity, in entity ID order.
    pub satellites: Vec<Satellite>,
    /// Each live session, in satellite order.
    pub sessions: Vec<ClipSession>,
}

/// What Jarvis does besides requests. Each change checks the old value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Activity {
    /// Nothing.
    #[default]
    Idle,
    /// A save restarts Jarvis.
    Restarting,
    /// A training run is active.
    Training,
}

/// The driving port that the web server calls to read and control Jarvis.
#[async_trait]
pub trait Control: Send + Sync {
    /// The current status.
    fn status(&self) -> Status;

    /// The fields of the settings form with their values in the configuration file.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or a field is missing.
    fn settings(&self) -> anyhow::Result<Vec<Setting>>;

    /// Sets each field of `changes` in the configuration file, keeps the old file as the backup
    /// and restarts Jarvis.
    ///
    /// # Errors
    ///
    /// Another save runs, or the new file does not pass the checks of the start. The file does
    /// not change.
    fn save(&self, changes: BTreeMap<String, Value>) -> Result<(), Refusal>;

    /// The satellites whose mute switch is `on`.
    async fn mutes(&self) -> Vec<Muted>;

    /// Turns off the mute switch of `satellite`.
    ///
    /// # Errors
    ///
    /// A training run is active, or the satellite has no mute switch.
    async fn unmute(&self, satellite: &str) -> Result<(), Refusal>;

    /// The satellites and the live clip sessions.
    async fn clips(&self) -> Clips;

    /// Starts a clip session of `satellite` and `person`.
    ///
    /// # Errors
    ///
    /// A training run is active, or the satellite or the person is not in the house.
    async fn start_clips(&self, satellite: &str, person: EntityId) -> Result<(), Refusal>;

    /// Ends the clip session of `satellite`.
    async fn stop_clips(&self, satellite: &str);
}
