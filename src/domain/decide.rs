//! `decide`: a prediction and a request to a decision.

use std::collections::BTreeSet;

use jiff::Timestamp;
use jiff::civil::DateTime;
use minijinja::value::Serde;
use rand::rngs::StdRng;
use serde::Deserialize;
use serde_json::Map;
use serde_json::Value;
use vstd::prelude::*;

use crate::domain::catalog;
use crate::domain::catalog::Catalog;
use crate::domain::catalog::Intent;
use crate::domain::catalog::Kind;
use crate::domain::catalog::Target;
use crate::domain::dialog::Pending;
use crate::domain::intent;
use crate::domain::model::Prediction;
use crate::domain::model::Slot;
use crate::domain::mute::MuteRequest;
use crate::domain::responses;
use crate::domain::responses::Pools;
use crate::domain::select;
use crate::domain::state::AreaId;
use crate::domain::state::EntityId;
use crate::domain::state::ServiceCall;
use crate::domain::state_cache::StateCache;
use crate::domain::timers::TimerRequest;

/// What Jarvis does for a request.
#[verus_verify]
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// Speak the reply and make the call.
    Reply {
        /// The reply.
        reply: Chosen,
        /// The service call, if any.
        call: Option<ServiceCall>,
    },
    /// Speak the filler and run the job.
    Defer {
        /// The filler.
        filler: Chosen,
        /// The deferred work.
        job: Job,
    },
    /// Ask the question and wait for the answer.
    Ask {
        /// The question.
        question: Chosen,
        /// What the answer fills.
        pending: Pending,
    },
    /// Start a training run and speak the reply, or speak `busy` when a run is active.
    Train {
        /// The reply when the run starts.
        reply: Chosen,
        /// The reply when a run is active.
        busy: Chosen,
    },
    /// Act on a timer.
    Timer(TimerRequest),
    /// Mute the satellite.
    Mute(MuteRequest),
}

/// A selected response.
#[verus_verify]
#[derive(Clone, Debug, PartialEq)]
pub struct Chosen {
    /// The text to speak.
    pub text: String,
    /// The pool name.
    pub pool: String,
    /// The index of the response in the pool.
    pub index: usize,
}

/// Work that System One defers.
#[verus_verify]
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    /// Ask System Two this question.
    Llm(String),
    /// Fetch from the plugin and announce its result with a reply from the pool.
    Fetch {
        /// The plugin call.
        call: PluginCall,
        /// The pool name of the announced reply.
        pool: String,
    },
}

/// A call of a plugin.
#[verus_verify]
#[derive(Clone, Debug, PartialEq)]
pub struct PluginCall {
    /// The tool name of the plugin.
    pub plugin: String,
    /// The arguments.
    pub arguments: Map<String, Value>,
}

/// The lists of a Music Assistant search response that `best_match` reads. A missing list is empty.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct SearchResults {
    /// The playlists.
    pub playlists: Vec<MediaItem>,
    /// The artists.
    pub artists: Vec<MediaItem>,
    /// The albums.
    pub albums: Vec<MediaItem>,
    /// The tracks.
    pub tracks: Vec<MediaItem>,
}

/// One item of a Music Assistant search response.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct MediaItem {
    /// For example `playlist` or `artist`.
    pub media_type: String,
    /// For example `library://playlist/82`.
    pub uri: String,
    /// The name that Music Assistant shows.
    pub name: String,
    /// The artists of a track. A missing list is empty.
    #[serde(default)]
    pub artists: Vec<Artist>,
}

/// One artist of a track in a Music Assistant search response.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Artist {
    /// The name that Music Assistant shows.
    pub name: String,
}

/// How the name of an item matches a searched name.
#[verus_verify]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Matching {
    /// The names are equal.
    Equal,
    /// The name of the item contains the searched name.
    Containing,
    /// An artist of the item has the searched name.
    Artist,
}

/// The transcript, the satellite area, the time and the speaker's form of address of a request.
#[verus_verify]
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// The transcript.
    pub transcript: String,
    /// The area of the satellite.
    pub area: Option<AreaId>,
    /// The time of the request.
    pub now: Timestamp,
    /// The form of address of the speaker.
    pub address: Option<String>,
}

/// A System Two question with the context of its area.
#[verus_verify]
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    /// The request text.
    pub text: String,
    /// The area of the satellite.
    pub area: Option<AreaId>,
    /// The HA location name.
    pub location: String,
    /// The entities of `area` that `select` does not skip and that have a state.
    pub entities: Vec<EntityState>,
    /// The names of all areas of the hot cache.
    pub areas: Vec<String>,
    /// The entities with no area and a domain of the read services that `select` does not skip
    /// and that have a state.
    pub unassigned: Vec<EntityState>,
    /// The local time in the HA time zone.
    pub now: DateTime,
    /// The `ask_user` call that `text` answers, or `None` for a new request.
    pub answers: Option<AskCall>,
    /// The form of address of the speaker.
    pub address: Option<String>,
}

/// One `ask_user` call of System Two.
#[verus_verify]
#[derive(Clone, Debug, PartialEq)]
pub struct AskCall {
    /// The ID of the response that asked.
    pub response_id: String,
    /// The ID of the tool call.
    pub call_id: String,
}

/// The name, the entity ID and the state of one entity.
#[verus_verify]
#[derive(Clone, Debug, PartialEq)]
pub struct EntityState {
    /// The name that HA shows.
    pub name: String,
    /// For example `light.overhead`.
    pub entity_id: String,
    /// For example `on` or `64.0`.
    pub state: String,
}

/// The question `text` from `area` at `location` at the local time `now`, with the entities of
/// `area` in `cache` and the entities with no area in `domains`.
#[verus_spec(asked =>
    ensures
        area is None ==> asked.entities@.len() == 0,
        area matches Some(found) ==> forall|position: int| 0 <= position < asked.entities@.len()
            ==> #[trigger] described(*cache, *found, asked.entities@[position]),
        forall|position: int| 0 <= position < asked.unassigned@.len()
            ==> #[trigger] described_unassigned(*cache, domains@, asked.unassigned@[position]),
)]
#[must_use]
pub fn question(
    text: &str,
    area: Option<&AreaId>,
    location: &str,
    now: DateTime,
    cache: &StateCache,
    domains: &[&str],
) -> Question {
    let (area, entities) = match area {
        Some(area) => (Some(area.clone()), area_entities(area, cache)),
        None => (None, Vec::new()),
    };
    Question {
        text: text.to_owned(),
        area,
        location: location.to_owned(),
        entities,
        areas: area_names(cache),
        unassigned: unassigned_entities(domains, cache),
        now,
        answers: None,
        address: None,
    }
}

/// The name of each area of `cache`.
#[verus_verify]
fn area_names(cache: &StateCache) -> Vec<String> {
    let mut names = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.areas@.len(),
        decreases cache.areas@.len() - index,
    ))]
    while index < cache.areas.len() {
        names.push(cache.areas[index].name.clone());
        index += 1;
    }
    names
}

/// The entities of the area with the name or alias `name` in `cache`, as `question` gives them,
/// or `None` when `cache` has no such area.
#[verus_spec(found =>
    ensures
        found matches Some(entities) ==> forall|position: int| 0 <= position < entities@.len()
            ==> #[trigger] in_named_area(*cache, name@, entities@[position]),
)]
#[must_use]
pub fn area_states(name: &str, cache: &StateCache) -> Option<Vec<EntityState>> {
    let area = cache.area_by_name(name)?;
    Some(area_entities(area, cache))
}

/// The name and the state of each entity of `area` that `select` does not skip and that has a
/// state.
#[verus_spec(found =>
    ensures
        forall|position: int| 0 <= position < found@.len()
            ==> #[trigger] described(*cache, *area, found@[position]),
)]
fn area_entities(area: &AreaId, cache: &StateCache) -> Vec<EntityState> {
    let mut found = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.entities@.len(),
            forall|position: int| 0 <= position < found@.len()
                ==> #[trigger] described(*cache, *area, found@[position]),
        decreases cache.entities@.len() - index,
    ))]
    while index < cache.entities.len() {
        let entity = &cache.entities[index];
        let present = !select::is_skipped(cache, entity)
            && matches!(cache.entity_area(entity), Some(found) if found.0.as_str() == area.0.as_str());
        if let (true, Some(state)) = (present, cache.state(entity.entity_id.0.as_str())) {
            found.push(EntityState {
                name: entity.name.clone(),
                entity_id: entity.entity_id.0.clone(),
                state: state.state.clone(),
            });
        }
        index += 1;
    }
    found
}

/// The name, the entity ID and the state of each entity of `cache` with no area and a domain of
/// `domains` that `select` does not skip and that has a state.
#[verus_spec(found =>
    ensures
        forall|position: int| 0 <= position < found@.len()
            ==> #[trigger] described_unassigned(*cache, domains@, found@[position]),
)]
fn unassigned_entities(domains: &[&str], cache: &StateCache) -> Vec<EntityState> {
    let mut found = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.entities@.len(),
            forall|position: int| 0 <= position < found@.len()
                ==> #[trigger] described_unassigned(*cache, domains@, found@[position]),
        decreases cache.entities@.len() - index,
    ))]
    while index < cache.entities.len() {
        let entity = &cache.entities[index];
        let id = entity.entity_id.0.as_str();
        let kept = !select::is_skipped(cache, entity)
            && cache.entity_area(entity).is_none()
            && has_domain(id, domains);
        if let (true, Some(state)) = (kept, cache.state(id)) {
            found.push(EntityState {
                name: entity.name.clone(),
                entity_id: entity.entity_id.0.clone(),
                state: state.state.clone(),
            });
        }
        index += 1;
    }
    found
}

/// True when the entity ID `entity_id` is in one of `domains`.
#[verus_spec(found =>
    ensures
        found == in_domains(entity_id@, domains@),
)]
fn has_domain(entity_id: &str, domains: &[&str]) -> bool {
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= domains@.len(),
            forall|earlier: int| 0 <= earlier < index
                ==> !crate::domain::state_cache::in_domain(entity_id@, #[trigger] domains@[earlier]@),
        decreases domains@.len() - index,
    ))]
    while index < domains.len() {
        if StateCache::in_domain(entity_id, domains[index]) {
            return true;
        }
        index += 1;
    }
    false
}

/// The decision for `prediction` of `request`: a System Two job for an `unknown`, uncertain or
/// removed label or a `prefetch`, `Train` for a `train`, `Timer` for a `timer`, `Mute` for a
/// `mute`, else the decision of the command, the query or the fetch in its area.
#[verus_spec(decision =>
    requires
        responses::valid_pools(pools@, *catalog),
    ensures
        decision is Reply ==> prediction.ranked@.len() > 0
            && prediction.ranked@[0].0@ != "unknown"@
            && vstd::std_specs::cmp::ge_ensures::<f32>(prediction.ranked@[0].1, threshold, true),
        prediction.ranked@.len() > 0 && !cataloged(*catalog, prediction.ranked@[0].0@)
            ==> deferred(decision, request.transcript),
        !(decision matches Decision::Defer { job: Job::Llm(_), .. }) && !(decision is Train)
            && !(decision is Timer) && !(decision is Mute)
            ==> exists|index: int| #[trigger] timing(*prediction, *catalog, threshold, index)
            && handled(*prediction, *catalog, threshold, index)
            && placed(catalog.intents@[index], *prediction, *request, *cache, decision),
        decision matches Decision::Timer(made)
            ==> exists|index: int| #[trigger] timing(*prediction, *catalog, threshold, index)
            && catalog.intents@[index].kind is Timer && catalog.intents@[index].timer == Some(made.action),
        decision is Mute ==> exists|index: int| #[trigger] timing(*prediction, *catalog, threshold, index)
            && catalog.intents@[index].kind is Mute,
)]
#[must_use]
pub fn decide(
    prediction: &Prediction,
    request: &Request,
    catalog: &Catalog,
    cache: &StateCache,
    pools: &Pools,
    threshold: f32,
    rng: &mut StdRng,
) -> Decision {
    let Some((label, probability)) = prediction.ranked.as_slice().first() else {
        return defer(request, pools, rng);
    };
    let (Some(index), true) = (
        intent_index(catalog, label.as_str()),
        *probability >= threshold,
    ) else {
        return defer(request, pools, rng);
    };
    proof! {
        assert(timing(*prediction, *catalog, threshold, index as int));
    }
    let intent = &catalog.intents[index];
    if label.as_str() != "unknown"
        && matches!(intent.kind, Kind::Command | Kind::Query | Kind::Fetch)
    {
        act(intent, prediction, request, cache, pools, rng)
    } else {
        direct(intent, prediction, request, pools, rng)
    }
}

/// The decision of the command `intent` on the player that `select::playing_player` gives, with the
/// form of address of `request`, or a reply from `nothing_playing` with no call when no player plays.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        pools@.contains_key(crate::domain::contracts::string_key("nothing_playing"@)),
        pools@.contains_key(crate::domain::contracts::string_key("filler"@)),
        responses::filled(pools@),
    ensures
        (forall|index: int| !#[trigger] select::live(*intent, *cache, index))
            ==> (decision matches Decision::Reply { reply, call: None } && reply.pool@ == "nothing_playing"@),
        (exists|index: int| #[trigger] select::live(*intent, *cache, index))
            ==> deferred(decision, request.transcript)
            || (decision matches Decision::Reply { call: Some(made), .. }
            && (intent.service matches Some(service) && served(service@, made))
            && exists|id: EntityId| #[trigger] select::foremost(*intent, *cache, request.area, id)
                && entity_ids(made.target@) == seq![id]),
)]
#[must_use]
pub fn on_playing(
    intent: &Intent,
    request: &Request,
    cache: &StateCache,
    pools: &Pools,
    rng: &mut StdRng,
) -> Decision {
    match select::playing_player(intent, request.area.as_ref(), cache) {
        Some(player) => on_players(intent, request, &[player], pools, rng),
        None => on_players(intent, request, &[], pools, rng),
    }
}

/// The decision of the command `intent` on all of its candidates that play: in the area of the
/// first area slot of `prediction`, else in the house. `None` when that slot names no area and not
/// the house.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        pools@.contains_key(crate::domain::contracts::string_key("nothing_playing"@)),
        pools@.contains_key(crate::domain::contracts::string_key("filler"@)),
        responses::filled(pools@),
    ensures
        decision is None <==> unnamed(prediction.slots@, *cache),
        decision matches Some(made) ==> exists|area: Option<AreaId>| #[trigger] scoped(*prediction, *cache, area)
            && on_all(*intent, *request, *cache, area, made),
)]
#[must_use]
pub fn on_all_playing(
    intent: &Intent,
    prediction: &Prediction,
    request: &Request,
    cache: &StateCache,
    pools: &Pools,
    rng: &mut StdRng,
) -> Option<Decision> {
    let area = match area_slot(&prediction.slots) {
        None => None,
        Some(slot) => {
            let name = prediction.slots[slot].value.as_str();
            let area = cache.area_by_name(name);
            if area.is_none() && !is_house_name(name) {
                return None;
            }
            area
        }
    };
    let players = select::playing_players(intent, area, cache);
    proof! {
        assert(select::texts_of(players@).len() == players@.len());
        assert(scoped(*prediction, *cache, crate::domain::state_cache::owned(area)));
    }
    Some(on_players(intent, request, &players, pools, rng))
}

/// The decision of the command `intent` on `players`, with the form of address of `request`, or a
/// reply from `nothing_playing` with no call when `players` is empty.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        pools@.contains_key(crate::domain::contracts::string_key("nothing_playing"@)),
        pools@.contains_key(crate::domain::contracts::string_key("filler"@)),
        responses::filled(pools@),
    ensures
        players@.len() == 0 ==> (decision matches Decision::Reply { reply, call: None } && reply.pool@ == "nothing_playing"@),
        players@.len() > 0 ==> deferred(decision, request.transcript)
            || (decision matches Decision::Reply { call: Some(made), .. }
            && (intent.service matches Some(service) && served(service@, made))
            && entity_ids(made.target@) == players@),
)]
fn on_players(
    intent: &Intent,
    request: &Request,
    players: &[EntityId],
    pools: &Pools,
    rng: &mut StdRng,
) -> Decision {
    if players.is_empty() {
        return Decision::Reply {
            reply: choose(pools, "nothing_playing", None, rng),
            call: None,
        };
    }
    let mut context = Map::new();
    if let Some(address) = &request.address {
        context.insert("address".to_owned(), Value::from(address.clone()));
    }
    match serve(intent, players, &context, pools, rng) {
        Some(decision) => decision,
        None => defer(request, pools, rng),
    }
}

/// The decision of `intent` in the area of the area slot, else of the satellite, or the decision of
/// `situation`. A System Two job when a query has no area or a later step fails. A fetch and a
/// `house` query need no area.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        pools@.contains_key(crate::domain::contracts::string_key("filler"@)),
        pools@.contains_key(crate::domain::contracts::string_key("ask_area"@)),
        responses::filled(pools@),
    ensures
        placed(*intent, *prediction, *request, *cache, decision),
        !(decision is Train),
        !(decision is Timer),
        !(decision is Mute),
)]
fn act(
    intent: &Intent,
    prediction: &Prediction,
    request: &Request,
    cache: &StateCache,
    pools: &Pools,
    rng: &mut StdRng,
) -> Decision {
    let decision = match situation(intent, prediction, request, cache, pools, rng) {
        Err(decision) => return *decision,
        Ok((area, context)) => match (intent.kind, &intent.service, area) {
            (Kind::Fetch, _, _) => fetch(intent, &context, pools, rng),
            (Kind::Query, _, _) => query(intent, area, context, cache, request.now, pools, rng),
            (Kind::Command, None, _) => respond(intent, &context, None, pools, rng),
            (_, Some(_), Some(area)) => call(intent, area, context, cache, request.now, pools, rng),
            _ => None,
        },
    };
    match decision {
        Some(decision) => decision,
        None => defer(request, pools, rng),
    }
}

/// The area of a request and its template context.
type Situated<'a> = (Option<&'a AreaId>, Map<String, Value>);

/// The area of the first area slot of `prediction`, else of `request`, and the template context of
/// `intent` in it with the form of address of `request`. Else the decision for a missing slot, of
/// `place`, or for a service with no area.
#[verus_spec(found =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        pools@.contains_key(crate::domain::contracts::string_key("filler"@)),
        pools@.contains_key(crate::domain::contracts::string_key("ask_area"@)),
        responses::filled(pools@),
    ensures
        match found {
            Ok((Some(area), _)) => located(*prediction, *request, *cache, *area),
            Ok((None, _)) => (unslotted(prediction.slots@) || house_slotted(prediction.slots@, *cache))
                && request.area is None,
            Err(decision) => deferred(*decision, request.transcript) || asked(*intent, *request, *cache, *decision)
                || unplaced(*intent, *prediction, *cache, *decision),
        },
)]
fn situation<'a>(
    intent: &Intent,
    prediction: &Prediction,
    request: &'a Request,
    cache: &'a StateCache,
    pools: &Pools,
    rng: &mut StdRng,
) -> Result<Situated<'a>, Box<Decision>> {
    let Some(slots) = slots(intent, prediction) else {
        return Err(Box::new(defer(request, pools, rng)));
    };
    let area = place(intent, prediction, request, &slots, cache, pools, rng)?;
    if area.is_none() && matches!((intent.kind, &intent.service), (Kind::Command, Some(_))) {
        return Err(ask(intent, prediction, request, cache, pools, rng));
    }
    let mut context = context(slots, area, cache);
    if let Some(address) = &request.address {
        context.insert("address".to_owned(), Value::from(address.clone()));
    }
    Ok((area, context))
}

/// The question from `ask_area` for the area of `intent`, with the slots of `prediction`, the name
/// and the aliases of each area of `cache` as the choices, and the transcript of `request`.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key("ask_area"@)),
        responses::filled(pools@),
    ensures
        asked(*intent, *request, *cache, *decision),
)]
fn ask(
    intent: &Intent,
    prediction: &Prediction,
    request: &Request,
    cache: &StateCache,
    pools: &Pools,
    rng: &mut StdRng,
) -> Box<Decision> {
    Box::new(Decision::Ask {
        question: choose(pools, "ask_area", None, rng),
        pending: Pending::Slot {
            intent: intent.name.clone(),
            slots: prediction.slots.clone(),
            missing: "area".to_owned(),
            choices: area_choices(cache),
            transcript: request.transcript.clone(),
        },
    })
}

/// The area of the first area slot of `prediction`, else of `request`. Else the call of the command
/// `intent` with `slots` on the group player that the slot names, or a question for the area.
#[verus_spec(found =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        pools@.contains_key(crate::domain::contracts::string_key("ask_area"@)),
        responses::filled(pools@),
    ensures
        match found {
            Ok(Some(area)) => located(*prediction, *request, *cache, *area),
            Ok(None) => (unslotted(prediction.slots@) || house_slotted(prediction.slots@, *cache))
                && request.area is None,
            Err(decision) => asked(*intent, *request, *cache, *decision)
                || unplaced(*intent, *prediction, *cache, *decision),
        },
        house_slotted(prediction.slots@, *cache) ==> found is Ok,
)]
fn place<'a>(
    intent: &Intent,
    prediction: &Prediction,
    request: &'a Request,
    slots: &Map<String, Value>,
    cache: &'a StateCache,
    pools: &Pools,
    rng: &mut StdRng,
) -> Result<Option<&'a AreaId>, Box<Decision>> {
    let Some(slot) = area_slot(&prediction.slots) else {
        return Ok(request.area.as_ref());
    };
    let name = prediction.slots[slot].value.as_str();
    if let Some(area) = cache.area_by_name(name) {
        return Ok(Some(area));
    }
    if is_house_name(name) {
        return Ok(request.area.as_ref());
    }
    match group_call(intent, name, slots, cache, pools, rng) {
        Some(decision) => Err(Box::new(decision)),
        None => Err(ask(intent, prediction, request, cache, pools, rng)),
    }
}

/// The call of the command `intent` with `slots` on the group player of `text`, or `None`.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        responses::filled(pools@),
    ensures
        decision matches Some(made) ==> grouped(*intent, *cache, text@, made),
)]
fn group_call(
    intent: &Intent,
    text: &str,
    slots: &Map<String, Value>,
    cache: &StateCache,
    pools: &Pools,
    rng: &mut StdRng,
) -> Option<Decision> {
    match (intent.kind, select::group(intent, text, cache)) {
        (Kind::Command, Some(group)) => {
            serve(intent, &aim(intent, group, cache), slots, pools, rng)
        }
        _ => None,
    }
}

/// The target of the command `intent` on the group player `group`: the group for a service in the
/// domain `music_assistant`, else `select::played`.
#[verus_spec(target =>
    ensures
        target@.len() > 0 && aimed_at(*intent, *cache, group, target@),
)]
fn aim(intent: &Intent, group: EntityId, cache: &StateCache) -> Vec<EntityId> {
    let music = match &intent.service {
        Some(service) => StateCache::in_domain(service.as_str(), "music_assistant"),
        None => false,
    };
    if music {
        proof_decl! {
            let ghost wanted = group;
        }
        let target = vec![group];
        proof! {
            assert(target@ =~= seq![wanted]);
        }
        return target;
    }
    let target = select::played(&group, cache);
    proof! {
        assert(select::texts_of(target@).len() == target@.len());
    }
    target
}

/// The name and then the aliases of each area of `cache`.
#[verus_spec(choices =>
    ensures
        choices@ == offered(cache.areas@),
)]
fn area_choices(cache: &StateCache) -> Vec<String> {
    let mut choices = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.areas@.len(),
            choices@ == offered(cache.areas@.take(index as int)),
        decreases cache.areas@.len() - index,
    ))]
    while index < cache.areas.len() {
        proof! {
            assert(cache.areas@.take(index + 1).drop_last() =~= cache.areas@.take(index as int));
        }
        choices.push(cache.areas[index].name.clone());
        choices.extend_from_slice(cache.areas[index].aliases.as_slice());
        index += 1;
    }
    proof! {
        assert(cache.areas@.take(index as int) =~= cache.areas@);
    }
    choices
}

/// The reply of the query `intent` rendered with its selection in `area` at `now`, or `None` when
/// the selection is empty, the reply does not render, or `area` is `None` for a target that is not
/// `house`. A list query also gets the kept entities of its selection as `entities`.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        responses::filled(pools@),
    ensures
        area is None && !(intent.target is House) ==> decision is None,
        decision is None || (decision matches Some(Decision::Reply { call: None, .. })
            && exists|known: AreaId, selected: Seq<EntityId>| selected.len() > 0
                && #[trigger] targeted(*intent, *cache, known, selected)
                && (area matches Some(area) ==> known == *area)),
)]
fn query(
    intent: &Intent,
    area: Option<&AreaId>,
    mut context: Map<String, Value>,
    cache: &StateCache,
    now: Timestamp,
    pools: &Pools,
    rng: &mut StdRng,
) -> Option<Decision> {
    let anywhere = AreaId(String::new());
    let area = match (area, intent.target) {
        (Some(area), _) => area,
        // `select` does not read the area of a `house` target.
        (None, Target::House) => &anywhere,
        (None, _) => return None,
    };
    let selected = selection(intent, area, &mut context, cache, now)?;
    if !matches!(intent.target, Target::Entity) {
        let ids = kept(&selected, intent.state.as_ref(), cache);
        context.insert("entities".to_owned(), entities(&ids, cache, now));
    }
    respond(intent, &context, None, pools, rng)
}

/// The reply and the call of the service of `intent` with its data on its selection in `area` at
/// `now`, or `None` when `intent` has no service, the service has no dot, the selection is empty
/// or a template does not render.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        responses::filled(pools@),
    ensures
        decision is None
            || (decision matches Some(Decision::Reply { call: Some(made), .. })
            && made.target@.len() > 0
            && (intent.service matches Some(service) && served(service@, made))
            && targeted(*intent, *cache, *area, entity_ids(made.target@))
            && stringed(*intent, made.data)),
)]
fn call(
    intent: &Intent,
    area: &AreaId,
    mut context: Map<String, Value>,
    cache: &StateCache,
    now: Timestamp,
    pools: &Pools,
    rng: &mut StdRng,
) -> Option<Decision> {
    let selection = selection(intent, area, &mut context, cache, now)?;
    serve(intent, &selection, &context, pools, rng)
}

/// The reply of `intent` and the call of its service with its data on `selection`, rendered with
/// `context`, or `None` when it has no service with a dot or a template does not render.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        responses::filled(pools@),
    ensures
        decision is None
            || (decision matches Some(Decision::Reply { call: Some(made), .. })
            && entity_ids(made.target@) == selection@
            && (intent.service matches Some(service) && served(service@, made))
            && stringed(*intent, made.data)),
)]
fn serve(
    intent: &Intent,
    selection: &[EntityId],
    context: &Map<String, Value>,
    pools: &Pools,
    rng: &mut StdRng,
) -> Option<Decision> {
    let service = intent.service.as_ref()?;
    let (domain, name) = service.as_str().split_once('.')?;
    let data = data(intent, context)?;
    let call = ServiceCall {
        domain: domain.to_owned(),
        service: name.to_owned(),
        target: texts(selection),
        data,
        return_response: false,
    };
    respond(intent, context, Some(call), pools, rng)
}

/// The filler and the fetch of the plugin of `intent` with its `data` rendered with `context` as
/// the arguments, or `None` when `intent` has no plugin or a data value does not render.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key("filler"@)),
        responses::filled(pools@),
    ensures
        intent.plugin is None ==> decision is None,
        decision matches Some(decision) ==> fetched(*intent, decision),
)]
fn fetch(
    intent: &Intent,
    context: &Map<String, Value>,
    pools: &Pools,
    rng: &mut StdRng,
) -> Option<Decision> {
    let plugin = intent.plugin.as_ref()?;
    let arguments = data(intent, context)?;
    let call = PluginCall {
        plugin: plugin.clone(),
        arguments,
    };
    let pool = intent.name.clone();
    Some(Decision::Defer {
        filler: choose(pools, "filler", None, rng),
        job: Job::Fetch { call, pool },
    })
}

/// The selection of `intent` in `area`, with the `entity` text rendered with `context`, and with
/// the first selected entity at `now` as `entity` in `context` for `target = "entity"`. `None`
/// when the selection is empty, the `entity` text does not render or the cache has no state for
/// `entity`.
#[verus_spec(selected =>
    ensures
        selected matches Some(selected)
            ==> selected@.len() > 0 && targeted(*intent, *cache, *area, selected@),
)]
fn selection(
    intent: &Intent,
    area: &AreaId,
    context: &mut Map<String, Value>,
    cache: &StateCache,
    now: Timestamp,
) -> Option<Vec<EntityId>> {
    let selected = match (intent.target, &intent.entity) {
        (Target::Entity, Some(entity)) => {
            vec![EntityId(responses::render(entity.as_str(), context).ok()?)]
        }
        _ => select::select(intent, area, cache),
    };
    let first = selected.first()?;
    if let Target::Entity = intent.target {
        context.insert("entity".to_owned(), entity(cache, first, now)?);
    }
    Some(selected)
}

/// The `data` of `intent` rendered with `context`, or `None` when a value does not render.
#[verus_spec(data =>
    ensures
        data matches Some(data) ==> stringed(*intent, data),
)]
#[must_use]
pub fn data(intent: &Intent, context: &Map<String, Value>) -> Option<Map<String, Value>> {
    let mut data = Map::new();
    let entries = intent.data.iter();
    proof_decl! {
        let ghost all = vstd::std_specs::iter::IteratorSpec::remaining(&entries);
    }
    #[cfg_attr(verus_only, verus_spec(entry_iter =>
        invariant
            entry_iter.seq() == all,
            listed(*intent, all),
            forall|seen: int| 0 <= seen < entry_iter.index() ==> strung(data, #[trigger] all[seen]),
    ))]
    for (key, template) in entries {
        data.insert(key.clone(), rendered(template.as_str(), context)?);
    }
    proof! {
        lemma_stringed(*intent, all, data);
    }
    Some(data)
}

/// `template` rendered with `context`: the result of one `{{ expression }}` with its type, else
/// the rendered text. `None` when `template` does not render.
#[verus_spec(result =>
    ensures
        result matches Some(value)
            ==> (!braced(template@) ==> crate::domain::contracts::text(value) is Some),
)]
fn rendered(template: &str, context: &Map<String, Value>) -> Option<Value> {
    if let Some(source) = expression(template) {
        return evaluate(source, context);
    }
    match responses::render(template, context) {
        Ok(text) => Some(Value::from(text)),
        Err(_) => None,
    }
}

/// The text between `{{` at the start and `}}` at the end of `template`, when it has no other `}}`.
#[verus_spec(source =>
    ensures
        source is Some ==> braced(template@),
)]
fn expression(template: &str) -> Option<&str> {
    let (before, rest) = template.split_once("{{")?;
    let (source, after) = rest.split_once("}}")?;
    if before.is_empty() && after.is_empty() {
        proof! {
            assert(template@ =~= ("{{"@ + source@) + "}}"@);
        }
        Some(source)
    } else {
        None
    }
}

/// The result of the expression `source` with `context`, or `None` when it does not compile or
/// evaluate, or its result is undefined.
#[verus_verify]
fn evaluate(source: &str, context: &Map<String, Value>) -> Option<Value> {
    let environment = responses::environment();
    let expression = environment.compile_expression(source).ok()?;
    let value = expression.eval(Serde(context)).ok()?;
    if value.is_undefined() {
        return None;
    }
    serde_json::to_value(value).ok()
}

/// `Reply` with `call` and the reply of `intent` for the `address` of `context`, rendered with
/// `context`, or `None` when the reply does not render.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        responses::filled(pools@),
    ensures
        decision is None || (decision matches Some(Decision::Reply { call: made, .. }) && made == call),
)]
fn respond(
    intent: &Intent,
    context: &Map<String, Value>,
    call: Option<ServiceCall>,
    pools: &Pools,
    rng: &mut StdRng,
) -> Option<Decision> {
    let address = match context.get("address") {
        Some(value) => value.as_str(),
        None => None,
    };
    let mut reply = choose(pools, intent.name.as_str(), address, rng);
    reply.text = responses::render(reply.text.as_str(), context).ok()?;
    Some(Decision::Reply { reply, call })
}

/// The template context: the slots of `context` and the name of `area` in lowercase.
#[verus_verify]
#[must_use]
pub fn context(
    mut context: Map<String, Value>,
    area: Option<&AreaId>,
    cache: &StateCache,
) -> Map<String, Value> {
    let found = match area {
        Some(area) => cache.areas.iter().find(|known| known.area_id.0 == area.0),
        None => None,
    };
    if let Some(found) = found {
        context.insert("area".to_owned(), Value::from(found.name.to_lowercase()));
    }
    context
}

/// The value in `prediction` of each slot of `intent` except `area`, with an empty string for a
/// missing `optional` slot, or `None` when another slot is missing.
#[verus_verify]
fn slots(intent: &Intent, prediction: &Prediction) -> Option<Map<String, Value>> {
    let mut names = BTreeSet::new();
    catalog::insert_slots(intent, &mut names);
    names.remove("area");
    let mut slots = Map::new();
    let names = names.iter();
    for name in names {
        let value = match prediction.slots.iter().find(|slot| slot.name == *name) {
            Some(slot) => slot.value.clone(),
            None if intent.optional.contains(name) => String::new(),
            None => return None,
        };
        slots.insert(name.clone(), Value::from(value));
    }
    Some(slots)
}

/// The state, the attributes, the name and the play position at `now` of the entity `id`, or
/// `None` when the cache has no state for it.
#[verus_verify]
fn entity(cache: &StateCache, id: &EntityId, now: Timestamp) -> Option<Value> {
    let state = cache.state(id.0.as_str())?;
    let mut entity = Map::new();
    entity.insert("state".to_owned(), Value::from(state.state.clone()));
    entity.insert(
        "attributes".to_owned(),
        Value::from(state.attributes.clone()),
    );
    if let Some(seconds) = position(state.state.as_str(), &state.attributes, now) {
        entity.insert("position".to_owned(), Value::from(seconds));
    }
    let registered = cache
        .entities
        .iter()
        .find(|known| known.entity_id.0 == id.0);
    if let Some(registered) = registered {
        entity.insert("name".to_owned(), Value::from(registered.name.clone()));
    }
    Some(Value::from(entity))
}

/// The IDs of `ids` that have a state in `cache`, and the state `state` when it is `Some`, in
/// order.
#[verus_spec(found =>
    ensures
        forall|position: int| 0 <= position < found@.len() ==> ids@.contains(#[trigger] found@[position])
            && stated(*cache, crate::domain::state_cache::optional(state), found@[position]),
        forall|index: int| 0 <= index < ids@.len()
            && stated(*cache, crate::domain::state_cache::optional(state), #[trigger] ids@[index])
            ==> found@.contains(ids@[index]),
)]
fn kept(ids: &[EntityId], state: Option<&String>, cache: &StateCache) -> Vec<EntityId> {
    let mut found = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= ids@.len(),
            forall|position: int| 0 <= position < found@.len() ==> ids@.contains(#[trigger] found@[position])
                && stated(*cache, crate::domain::state_cache::optional(state), found@[position]),
            forall|earlier: int| 0 <= earlier < index
                && stated(*cache, crate::domain::state_cache::optional(state), #[trigger] ids@[earlier])
                ==> found@.contains(ids@[earlier]),
        decreases ids@.len() - index,
    ))]
    while index < ids.len() {
        if is_stated(&ids[index], state, cache) {
            found.push(EntityId(ids[index].0.clone()));
        }
        index += 1;
    }
    found
}

/// True when `cache` has a state for `id`, and it is `state` when `state` is `Some`.
#[verus_spec(found =>
    ensures
        found == stated(*cache, crate::domain::state_cache::optional(state), *id),
)]
fn is_stated(id: &EntityId, state: Option<&String>, cache: &StateCache) -> bool {
    match (cache.states.get(id.0.as_str()), state) {
        (Some(known), Some(state)) => known.state.as_str() == state.as_str(),
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// The play position in seconds of a player in `state` with `attributes` at `now`:
/// `media_position`, plus the seconds from `media_position_updated_at` to `now` when `state` is
/// `playing`. `None` when a value is missing or does not parse.
#[verus_spec(found =>
    ensures
        match (reading(*attributes), found) {
            (Some((start, updated)), Some(found)) => if state@ == "playing"@ {
                vstd::std_specs::ops::add_ensures::<f64>(start, elapsed(now, updated), found)
            } else {
                found == start
            },
            (None, None) => true,
            _ => false,
        },
)]
fn position(state: &str, attributes: &Map<String, Value>, now: Timestamp) -> Option<f64> {
    use std::str::FromStr;
    let start = attributes.get("media_position")?.as_f64()?;
    let updated = attributes.get("media_position_updated_at")?.as_str()?;
    let updated = Timestamp::from_str(updated).ok()?;
    if state == "playing" {
        Some(start + now.duration_since(updated).as_secs_f64())
    } else {
        Some(start)
    }
}

/// The `entity` object at `now` of each ID of `ids` that has a state in `cache`, in order.
#[verus_verify]
fn entities(ids: &[EntityId], cache: &StateCache, now: Timestamp) -> Value {
    let mut entities = Vec::new();
    for id in ids {
        if let Some(found) = entity(cache, id, now) {
            entities.push(found);
        }
    }
    Value::from(entities)
}

/// The text of each ID of `ids`.
#[verus_spec(texts =>
    ensures
        entity_ids(texts@) == ids@,
)]
fn texts(ids: &[EntityId]) -> Vec<String> {
    let mut texts = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= ids@.len(),
            texts@.len() == index,
            entity_ids(texts@) == ids@.take(index as int),
        decreases ids@.len() - index,
    ))]
    while index < ids.len() {
        proof_decl! {
            let ghost before = texts@;
        }
        texts.push(ids[index].0.clone());
        proof! {
            assert forall|position: int| 0 <= position <= index
                implies #[trigger] entity_ids(texts@)[position] == ids@[position] by {
                if position < index {
                    assert(entity_ids(before)[position] == ids@.take(index as int)[position]);
                }
            }
            assert(entity_ids(texts@) =~= ids@.take(index + 1));
        }
        index += 1;
    }
    proof! {
        assert(ids@.take(index as int) =~= ids@);
    }
    texts
}

/// True when `text` names the whole house.
#[verus_spec(found =>
    ensures
        found == house_name(text@),
)]
fn is_house_name(text: &str) -> bool {
    let lower = text.to_lowercase();
    let lower = lower.as_str();
    lower == "house"
        || lower == "home"
        || lower == "the house"
        || lower == "whole house"
        || lower == "the whole house"
}

/// The index of the first `area` slot of `slots`.
#[verus_spec(found =>
    ensures
        match found {
            Some(index) => first_area(slots@, index as int),
            None => unslotted(slots@),
        },
)]
fn area_slot(slots: &[Slot]) -> Option<usize> {
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= slots@.len(),
            forall|earlier: int| 0 <= earlier < index ==> #[trigger] slots@[earlier].name@ != "area"@,
        decreases slots@.len() - index,
    ))]
    while index < slots.len() {
        if slots[index].name.as_str() == "area" {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// `Train` with a reply from the pool of `intent` and a reply from `training_busy`.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        pools@.contains_key(crate::domain::contracts::string_key("training_busy"@)),
        responses::filled(pools@),
    ensures
        decision matches Decision::Train { reply, busy }
            && reply.pool@ == intent.name@ && busy.pool@ == "training_busy"@,
)]
fn train(intent: &Intent, pools: &Pools, rng: &mut StdRng) -> Decision {
    Decision::Train {
        reply: choose(pools, intent.name.as_str(), None, rng),
        busy: choose(pools, "training_busy", None, rng),
    }
}

/// `Train` for a train `intent`, else for a timer `intent` the request with its action, the
/// `timer` and `duration` slots of `prediction` and the transcript of `request`, else for a mute
/// `intent` the request with its `duration` slot and the transcript, else a System Two job.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(intent.name@)),
        pools@.contains_key(crate::domain::contracts::string_key("training_busy"@)),
        pools@.contains_key(crate::domain::contracts::string_key("filler"@)),
        responses::filled(pools@),
    ensures
        decision matches Decision::Timer(made)
            ==> intent.kind is Timer && intent.timer == Some(made.action),
        decision is Mute ==> intent.kind is Mute,
        !(decision is Train) && !(decision is Timer) && !(decision is Mute)
            ==> deferred(decision, request.transcript),
)]
fn direct(
    intent: &Intent,
    prediction: &Prediction,
    request: &Request,
    pools: &Pools,
    rng: &mut StdRng,
) -> Decision {
    match (intent.kind, intent.timer, slots(intent, prediction)) {
        (Kind::Train, _, _) => train(intent, pools, rng),
        (Kind::Timer, Some(action), Some(slots)) => Decision::Timer(TimerRequest {
            intent: intent.name.clone(),
            action,
            timer: filled(&slots, "timer"),
            duration: filled(&slots, "duration"),
            transcript: request.transcript.clone(),
        }),
        (Kind::Mute, _, Some(slots)) => Decision::Mute(MuteRequest {
            intent: intent.name.clone(),
            duration: filled(&slots, "duration"),
            transcript: request.transcript.clone(),
        }),
        _ => defer(request, pools, rng),
    }
}

/// The value of the slot `name` of `slots`, or `None` when it is missing or empty.
#[verus_verify]
fn filled(slots: &Map<String, Value>, name: &str) -> Option<String> {
    let value = slots.get(name)?.as_str()?;
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

/// A filler and a System Two job with the transcript of `request`.
#[verus_spec(decision =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key("filler"@)),
        responses::filled(pools@),
    ensures
        deferred(decision, request.transcript),
)]
#[must_use]
pub fn defer(request: &Request, pools: &Pools, rng: &mut StdRng) -> Decision {
    Decision::Defer {
        filler: choose(pools, "filler", None, rng),
        job: Job::Llm(request.transcript.clone()),
    }
}

/// A random response of the pool `name` for the form of address `address`, with its template as
/// the text.
#[verus_spec(chosen =>
    requires
        pools@.contains_key(crate::domain::contracts::string_key(name@)),
        responses::filled(pools@),
    ensures
        chosen.pool@ == name@,
)]
fn choose(pools: &Pools, name: &str, address: Option<&str>, rng: &mut StdRng) -> Chosen {
    let pool = pools.get(name).expect("the pool exists");
    let index = responses::select(pool, rng, address);
    Chosen {
        text: pool.responses[index].text.clone(),
        pool: name.to_owned(),
        index,
    }
}

/// The index of the intent of `catalog` with the name `name`.
#[verus_spec(found =>
    ensures
        match found {
            Some(index) => index < catalog.intents@.len() && catalog.intents@[index as int].name@ == name@,
            None => !cataloged(*catalog, name@),
        },
)]
fn intent_index(catalog: &Catalog, name: &str) -> Option<usize> {
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= catalog.intents@.len(),
            forall|earlier: int| 0 <= earlier < index
                ==> #[trigger] catalog.intents@[earlier].name@ != name@,
        decreases catalog.intents@.len() - index,
    ))]
    while index < catalog.intents.len() {
        if catalog.intents[index].name.as_str() == name {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// The best item of `results` for `name`, with `normalize` of each name: the first playlist with
/// the name, else the first playlist whose name contains it, else the first artist, album or track
/// with the name.
#[verus_spec(found =>
    ensures
        match found {
            Some(item) => candidates(*results, name@).len() > 0 && *item == candidates(*results, name@)[0],
            None => candidates(*results, name@).len() == 0,
        },
)]
#[must_use]
pub fn best_match<'a>(results: &'a SearchResults, name: &str) -> Option<&'a MediaItem> {
    use Matching::Containing;
    use Matching::Equal;
    let normal = intent::normalize(name);
    let (name, playlists) = (normal.as_str(), results.playlists.as_slice());
    if let Some(found) = first_match(playlists, name, Equal) {
        return Some(found);
    }
    if let Some(found) = first_match(playlists, name, Containing) {
        return Some(found);
    }
    if let Some(found) = first_match(results.artists.as_slice(), name, Equal) {
        return Some(found);
    }
    if let Some(found) = first_match(results.albums.as_slice(), name, Equal) {
        return Some(found);
    }
    first_match(results.tracks.as_slice(), name, Equal)
}

/// The first track of `results` with an artist whose name is `artist`, with `normalize` of each
/// name.
#[verus_spec(found =>
    ensures
        match found {
            Some(item) => credited_tracks(*results, artist@).len() > 0
                && *item == credited_tracks(*results, artist@)[0],
            None => credited_tracks(*results, artist@).len() == 0,
        },
)]
#[must_use]
pub fn first_track<'a>(results: &'a SearchResults, artist: &str) -> Option<&'a MediaItem> {
    let normal = intent::normalize(artist);
    first_match(results.tracks.as_slice(), normal.as_str(), Matching::Artist)
}

/// The first item of `items` whose normalized name matches `name` as `how` says.
#[verus_spec(found =>
    ensures
        match found {
            Some(item) => matched(items@, name@, how).len() > 0 && *item == matched(items@, name@, how)[0],
            None => matched(items@, name@, how).len() == 0,
        },
)]
fn first_match<'a>(items: &'a [MediaItem], name: &str, how: Matching) -> Option<&'a MediaItem> {
    let mut index = 0;
    proof! {
        assert(items@.skip(0) =~= items@);
    }
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= items@.len(),
            matched(items@, name@, how) == matched(items@.skip(index as int), name@, how),
        decreases items@.len() - index,
    ))]
    while index < items.len() {
        proof! {
            lemma_matched_step(items@, index as int, name@, how);
        }
        if is_match(&items[index], name, how) {
            return Some(&items[index]);
        }
        index += 1;
    }
    proof! {
        items@.skip(index as int).lemma_filter_len(matcher(name@, how));
    }
    None
}

/// True when the normalized name of `item` matches `name` as `how` says.
#[verus_spec(found =>
    ensures
        found == matches_name(*item, name@, how),
)]
fn is_match(item: &MediaItem, name: &str, how: Matching) -> bool {
    let normal = intent::normalize(item.name.as_str());
    match how {
        Matching::Equal => normal.as_str() == name,
        Matching::Containing => normal.as_str().contains(name),
        Matching::Artist => credits(item.artists.as_slice(), name),
    }
}

/// True when the normalized name of an artist of `artists` is `name`.
#[verus_spec(found =>
    ensures
        found == credited(artists@, name@),
)]
fn credits(artists: &[Artist], name: &str) -> bool {
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= artists@.len(),
            forall|earlier: int| 0 <= earlier < index
                ==> intent::normalized(#[trigger] artists@[earlier].name@) != name@,
        decreases artists@.len() - index,
    ))]
    while index < artists.len() {
        let normal = intent::normalize(artists[index].name.as_str());
        if normal.as_str() == name {
            return true;
        }
        index += 1;
    }
    false
}

verus! {

broadcast use {
    crate::domain::contracts::axiom_string_obeys_cmp,
    crate::domain::contracts::axiom_string_borrow,
    crate::domain::contracts::axiom_string_contains_borrowed_key,
    crate::domain::contracts::axiom_string_maps_borrowed_key,
    crate::domain::contracts::axiom_char_pattern,
    crate::domain::contracts::axiom_str_pattern,
    crate::domain::contracts::axiom_arc_str_obeys_cmp,
    crate::domain::contracts::axiom_arc_str_borrow,
    crate::domain::contracts::axiom_arc_str_contains_borrowed_key,
    crate::domain::contracts::axiom_arc_str_maps_borrowed_key,
    vstd::seq_lib::lemma_seq_contains_after_push,
};

/// True when `catalog` has an intent with the name `name`.
pub open spec fn cataloged(catalog: Catalog, name: Seq<char>) -> bool {
    exists|index: int| 0 <= index < catalog.intents@.len() && #[trigger] catalog.intents@[index].name@ == name
}

/// True when `entity` is in `area` and `select` does not skip it.
pub open spec fn present(cache: StateCache, area: AreaId, entity: crate::domain::state::Entity) -> bool {
    &&& !select::skipped(cache, entity)
    &&& crate::domain::state_cache::entity_area(cache, entity) matches Some(found) && found.0@ == area.0@
}

/// True when `item` has the name of an entity of `cache` that is present in `area`.
pub open spec fn described(cache: StateCache, area: AreaId, item: EntityState) -> bool {
    exists|index: int| 0 <= index < cache.entities@.len()
        && #[trigger] cache.entities@[index].name == item.name
        && present(cache, area, cache.entities@[index])
}

/// True when `entity` has no area and a domain of `domains`, and `select` does not skip it.
pub open spec fn unassigned(cache: StateCache, domains: Seq<&str>, entity: crate::domain::state::Entity) -> bool {
    &&& !select::skipped(cache, entity)
    &&& crate::domain::state_cache::entity_area(cache, entity) is None
    &&& in_domains(entity.entity_id.0@, domains)
}

/// True when the entity ID `entity_id` is in one of `domains`.
pub open spec fn in_domains(entity_id: Seq<char>, domains: Seq<&str>) -> bool {
    exists|index: int| 0 <= index < domains.len()
        && crate::domain::state_cache::in_domain(entity_id, #[trigger] domains[index]@)
}

/// True when `item` has the name of an entity of `cache` that is unassigned in `domains`.
pub open spec fn described_unassigned(cache: StateCache, domains: Seq<&str>, item: EntityState) -> bool {
    exists|index: int| 0 <= index < cache.entities@.len()
        && #[trigger] cache.entities@[index].name == item.name
        && unassigned(cache, domains, cache.entities@[index])
}

/// True when `item` is described in an area of `cache` with the name or alias `name`.
pub open spec fn in_named_area(cache: StateCache, name: Seq<char>, item: EntityState) -> bool {
    exists|index: int| 0 <= index < cache.areas@.len()
        && crate::domain::state_cache::named(
            #[trigger] cache.areas@[index],
            crate::domain::contracts::lowercase(name),
        )
        && described(cache, cache.areas@[index].area_id, item)
}

/// True when `decision` asks System Two `question`.
pub open spec fn deferred(decision: Decision, question: String) -> bool {
    decision matches Decision::Defer { job: Job::Llm(asked), .. } && asked@ == question@
}

/// True when the top label of `prediction` is confident and names the command, the query or the
/// fetch at `index` of `catalog`.
pub open spec fn handled(prediction: Prediction, catalog: Catalog, threshold: f32, index: int) -> bool {
    &&& prediction.ranked@.len() > 0
    &&& prediction.ranked@[0].0@ != "unknown"@
    &&& vstd::std_specs::cmp::ge_ensures::<f32>(prediction.ranked@[0].1, threshold, true)
    &&& 0 <= index < catalog.intents@.len()
    &&& catalog.intents@[index].name@ == prediction.ranked@[0].0@
    &&& (catalog.intents@[index].kind is Command || catalog.intents@[index].kind is Query
        || catalog.intents@[index].kind is Fetch)
}

/// True when the top label of `prediction` is confident and names the intent at `index` of
/// `catalog`.
pub open spec fn timing(prediction: Prediction, catalog: Catalog, threshold: f32, index: int) -> bool {
    &&& prediction.ranked@.len() > 0
    &&& vstd::std_specs::cmp::ge_ensures::<f32>(prediction.ranked@[0].1, threshold, true)
    &&& 0 <= index < catalog.intents@.len()
    &&& catalog.intents@[index].name@ == prediction.ranked@[0].0@
}

/// True when `decision` for `intent` obeys the area rules: an area slot that names no area and not
/// the house, or a service without an area, defers the request to System Two, and no service gives no call. A
/// call makes the service of the intent on its selection in the area of the request. A query gives
/// no call and reads a selection in the area of the request. A fetch needs no area and defers to
/// System Two or gives a fetch job, and a fetch with no plugin defers to System Two. A `house`
/// query needs no area and reads the selection of the house.
pub open spec fn acted(intent: Intent, prediction: Prediction, request: Request, cache: StateCache, decision: Decision) -> bool {
    &&& forall|slot: int| #[trigger] first_area(prediction.slots@, slot)
        && !area_named(cache, prediction.slots@[slot].value@) && !house_name(prediction.slots@[slot].value@)
        ==> deferred(decision, request.transcript)
            || unplaced(intent, prediction, cache, decision)
    &&& unslotted(prediction.slots@) && request.area is None && intent.service is Some
        && !(intent.kind is Fetch) && !housing(intent) ==> deferred(decision, request.transcript)
    &&& intent.service is None && !(intent.kind is Fetch) ==> (deferred(decision, request.transcript)
        || decision matches Decision::Reply { call: None, .. })
    &&& decision matches Decision::Reply { call: Some(made), .. } ==> made.target@.len() > 0
        && (intent.service matches Some(service) && served(service@, made))
        && (aimed(intent, prediction, request, cache, made) || unplaced(intent, prediction, cache, decision))
        && stringed(intent, made.data)
    &&& housing(intent) ==> deferred(decision, request.transcript)
        || (decision matches Decision::Reply { call: None, .. }
        && exists|selected: Seq<EntityId>| selected.len() > 0 && #[trigger] select::housed(intent, cache, selected))
    &&& intent.kind is Query && !housing(intent) ==> deferred(decision, request.transcript)
        || (decision matches Decision::Reply { call: None, .. }
        && exists|area: AreaId, selected: Seq<EntityId>|
            #![trigger located(prediction, request, cache, area), targeted(intent, cache, area, selected)]
            located(prediction, request, cache, area) && selected.len() > 0
            && targeted(intent, cache, area, selected))
    &&& intent.kind is Fetch && intent.plugin is None ==> deferred(decision, request.transcript)
    &&& intent.kind is Fetch ==> deferred(decision, request.transcript) || fetched(intent, decision)
}

/// True when the first area slot of `prediction` names no area and `decision` is `grouped` for it.
pub open spec fn unplaced(intent: Intent, prediction: Prediction, cache: StateCache, decision: Decision) -> bool {
    exists|slot: int| #[trigger] first_area(prediction.slots@, slot)
        && !area_named(cache, prediction.slots@[slot].value@)
        && grouped(intent, cache, prediction.slots@[slot].value@, decision)
}

/// True when `decision` calls the command `intent` on the group player of `text` in `cache`.
pub open spec fn grouped(intent: Intent, cache: StateCache, text: Seq<char>, decision: Decision) -> bool {
    decision matches Decision::Reply { call: Some(made), .. }
        && intent.kind is Command
        && (intent.service matches Some(service) && served(service@, made))
        && made.target@.len() > 0
        && exists|group: EntityId| #[trigger] select::leading(intent, cache, text, group)
            && aimed_at(intent, cache, group, entity_ids(made.target@))
        && stringed(intent, made.data)
}

/// True when `target` is `group` for a service of `intent` in the domain `music_assistant`, else
/// the target of a control on `group`.
pub open spec fn aimed_at(intent: Intent, cache: StateCache, group: EntityId, target: Seq<EntityId>) -> bool {
    if intent.service matches Some(service) && crate::domain::state_cache::in_domain(service@, "music_assistant"@) {
        target == seq![group]
    } else {
        select::texts_of(target) == select::control_target(cache, group.0@)
    }
}

/// True when `decision` asks for the area of `intent`, or is not a question and obeys `acted`.
pub open spec fn placed(intent: Intent, prediction: Prediction, request: Request, cache: StateCache, decision: Decision) -> bool {
    if decision is Ask { asked(intent, request, cache, decision) } else { acted(intent, prediction, request, cache, decision) }
}

/// True when `decision` asks from `ask_area` for the area of `intent`, with the name and the
/// aliases of each area of `cache` as the choices and the transcript of `request`.
pub open spec fn asked(intent: Intent, request: Request, cache: StateCache, decision: Decision) -> bool {
    decision matches Decision::Ask { question, pending: Pending::Slot { intent: name, missing, choices, transcript, .. } }
        && question.pool@ == "ask_area"@ && name@ == intent.name@ && missing@ == "area"@
        && choices@ == offered(cache.areas@) && transcript@ == request.transcript@
}

/// The name and then the aliases of each area of `areas`, in order.
pub open spec fn offered(areas: Seq<crate::domain::state::Area>) -> Seq<String>
    decreases areas.len(),
{
    if areas.len() == 0 { Seq::empty() } else { offered(areas.drop_last()).push(areas.last().name) + areas.last().aliases@ }
}

/// True when `intent` is a query with `target = "house"`.
pub open spec fn housing(intent: Intent) -> bool {
    intent.kind is Query && intent.target is House
}

/// The `media_position` of `attributes` and the time of its `media_position_updated_at`, or `None`
/// when one is missing or does not parse.
pub open spec fn reading(attributes: Map<String, Value>) -> Option<(f64, Timestamp)> {
    let start = crate::domain::contracts::attribute(attributes, "media_position");
    let updated = crate::domain::contracts::attribute(attributes, "media_position_updated_at");
    match (start, updated) {
        (Some(start), Some(updated)) => match (
            crate::domain::contracts::number(start),
            crate::domain::contracts::text(updated),
        ) {
            (Some(start), Some(updated)) => match crate::domain::contracts::instant(updated) {
                Some(updated) => Some((start, updated)),
                None => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// The seconds from `updated` to `now`.
pub open spec fn elapsed(now: Timestamp, updated: Timestamp) -> f64 {
    crate::domain::contracts::seconds(crate::domain::contracts::since(now, updated))
}

/// True when the cache has a state for `id`, and it is `state` when `state` is `Some`.
pub open spec fn stated(cache: StateCache, state: Option<Seq<char>>, id: EntityId) -> bool {
    let key = crate::domain::contracts::str_key(id.0@);
    &&& cache.states@.contains_key(key)
    &&& state matches Some(wanted) ==> cache.states@[key].state@ == wanted
}

/// True when `decision` defers a fetch of the plugin of `intent` with the pool of `intent`.
pub open spec fn fetched(intent: Intent, decision: Decision) -> bool {
    decision matches Decision::Defer { job: Job::Fetch { call, pool }, .. }
        && intent.plugin matches Some(plugin) && call.plugin@ == plugin@ && pool@ == intent.name@
}

/// True when each `data` value of `intent` that is not braced is a JSON string in `data`.
pub open spec fn stringed(intent: Intent, data: Map<String, Value>) -> bool {
    forall|key: String| #[trigger] intent.data@.contains_key(key)
        ==> strung(data, (&key, &intent.data@[key]))
}

/// True when each key of `intent.data` is in `all` with its value, and each entry of `all` is an
/// entry of `intent.data`.
pub open spec fn listed(intent: Intent, all: Seq<(&String, &String)>) -> bool {
    &&& forall|key: String| #[trigger] intent.data@.contains_key(key)
        ==> all.contains((&key, &intent.data@[key]))
    &&& forall|seen: int| 0 <= seen < all.len()
        ==> intent.data@[*(#[trigger] all[seen]).0] == *all[seen].1
}

/// True when the value of `entry` is braced, or `data` has a JSON string at the key of `entry`.
pub open spec fn strung(data: Map<String, Value>, entry: (&String, &String)) -> bool {
    !braced(entry.1@) ==> (crate::domain::contracts::attribute(data, entry.0) matches Some(value)
        && crate::domain::contracts::text(value) is Some)
}

/// `stringed` holds when each entry of `all` is strung and `all` lists `intent.data`.
pub proof fn lemma_stringed(intent: Intent, all: Seq<(&String, &String)>, data: Map<String, Value>)
    requires
        listed(intent, all),
        forall|seen: int| 0 <= seen < all.len() ==> strung(data, #[trigger] all[seen]),
    ensures
        stringed(intent, data),
{
    assert forall|key: String| #[trigger] intent.data@.contains_key(key)
        implies strung(data, (&key, &intent.data@[key])) by {
        let seen = choose|seen: int| 0 <= seen < all.len() && all[seen] == (&key, &intent.data@[key]);
    }
}

/// True when `template` is `{{`, a text and `}}`.
pub open spec fn braced(template: Seq<char>) -> bool {
    exists|inner: Seq<char>| template == #[trigger] ("{{"@ + inner) + "}}"@
}

/// True when the target of `call` is the selection of `intent` in the area of the request.
pub open spec fn aimed(intent: Intent, prediction: Prediction, request: Request, cache: StateCache, call: ServiceCall) -> bool {
    exists|area: AreaId| #[trigger] located(prediction, request, cache, area)
        && targeted(intent, cache, area, entity_ids(call.target@))
}

/// True when `area` is the area of the first area slot of `prediction`, else the area of `request`.
/// A first area slot that names no area and names the house gives the area of `request`.
pub open spec fn located(prediction: Prediction, request: Request, cache: StateCache, area: AreaId) -> bool {
    &&& forall|slot: int| #[trigger] first_area(prediction.slots@, slot)
        ==> area_called(cache, prediction.slots@[slot].value@, area)
            || (!area_named(cache, prediction.slots@[slot].value@)
            && house_name(prediction.slots@[slot].value@) && request.area == Some(area))
    &&& unslotted(prediction.slots@) ==> request.area == Some(area)
}

/// True when the first area slot of `slots` names no area of `cache` and not the house.
pub open spec fn unnamed(slots: Seq<Slot>, cache: StateCache) -> bool {
    exists|slot: int| #[trigger] first_area(slots, slot) && !area_named(cache, slots[slot].value@)
        && !house_name(slots[slot].value@)
}

/// True when `area` is the area of the first area slot of `prediction`, or `None` when
/// `prediction` has no area slot or its first area slot names the house and no area.
pub open spec fn scoped(prediction: Prediction, cache: StateCache, area: Option<AreaId>) -> bool {
    &&& forall|slot: int| #[trigger] first_area(prediction.slots@, slot) ==> match area {
        Some(area) => area_called(cache, prediction.slots@[slot].value@, area),
        None => !area_named(cache, prediction.slots@[slot].value@) && house_name(prediction.slots@[slot].value@),
    }
    &&& unslotted(prediction.slots@) ==> area is None
}

/// True when `decision` is a reply from `nothing_playing` with no call when no candidate of `intent`
/// plays in `area`, else a System Two job or the call of the service of `intent` on each of them.
pub open spec fn on_all(intent: Intent, request: Request, cache: StateCache, area: Option<AreaId>, decision: Decision) -> bool {
    let players = select::playing_ids(intent, cache, area, cache.entities@.len() as int);
    &&& players.len() == 0 ==> (decision matches Decision::Reply { reply, call: None } && reply.pool@ == "nothing_playing"@)
    &&& players.len() > 0 ==> deferred(decision, request.transcript)
        || (decision matches Decision::Reply { call: Some(made), .. }
        && (intent.service matches Some(service) && served(service@, made))
        && select::texts_of(entity_ids(made.target@)) == players)
}

/// True when the first area slot of `slots` names no area of `cache` and names the house.
pub open spec fn house_slotted(slots: Seq<Slot>, cache: StateCache) -> bool {
    exists|slot: int| #[trigger] first_area(slots, slot) && !area_named(cache, slots[slot].value@)
        && house_name(slots[slot].value@)
}

/// True when `text` in lowercase is a name of the whole house.
pub open spec fn house_name(text: Seq<char>) -> bool {
    let lower = crate::domain::contracts::lowercase(text);
    lower == "house"@ || lower == "home"@ || lower == "the house"@ || lower == "whole house"@
        || lower == "the whole house"@
}

/// True when `area` is the ID of an area of `cache` whose name or alias is `text`, without case.
pub open spec fn area_called(cache: StateCache, text: Seq<char>, area: AreaId) -> bool {
    exists|index: int| 0 <= index < cache.areas@.len() && area == #[trigger] cache.areas@[index].area_id
        && crate::domain::state_cache::named(cache.areas@[index], crate::domain::contracts::lowercase(text))
}

/// True when an area of `cache` has the name or alias `text`, without case.
pub open spec fn area_named(cache: StateCache, text: Seq<char>) -> bool {
    exists|index: int| 0 <= index < cache.areas@.len()
        && crate::domain::state_cache::named(#[trigger] cache.areas@[index], crate::domain::contracts::lowercase(text))
}

/// True when `index` is the first `area` slot of `slots`.
pub open spec fn first_area(slots: Seq<Slot>, index: int) -> bool {
    &&& 0 <= index < slots.len()
    &&& slots[index].name@ == "area"@
    &&& forall|earlier: int| 0 <= earlier < index ==> #[trigger] slots[earlier].name@ != "area"@
}

/// True when `slots` has no `area` slot.
pub open spec fn unslotted(slots: Seq<Slot>) -> bool {
    forall|index: int| 0 <= index < slots.len() ==> #[trigger] slots[index].name@ != "area"@
}

/// True when `service` is the domain of `call`, a dot and the service of `call`, and the domain
/// has no dot.
pub open spec fn served(service: Seq<char>, call: ServiceCall) -> bool {
    service == call.domain@ + seq!['.'] + call.service@ && !call.domain@.contains('.')
}

/// The entity IDs with the texts `texts`.
pub open spec fn entity_ids(texts: Seq<String>) -> Seq<EntityId> {
    texts.map_values(|text: String| EntityId(text))
}

/// True when `selected` has each property that `select` ensures for `intent` in `area`.
pub open spec fn targeted(intent: Intent, cache: StateCache, area: AreaId, selected: Seq<EntityId>) -> bool {
    &&& !select::fixed(intent) ==> forall|position: int| 0 <= position < selected.len()
        ==> #[trigger] select::picked(intent, cache, selected[position])
    &&& intent.target is Entities && select::any_local(intent, cache, area) ==> (forall|position: int|
        0 <= position < selected.len() ==> #[trigger] select::picked_local(intent, cache, area, selected[position]))
        && forall|index: int| 0 <= index < cache.entities@.len()
            && select::local_match(intent, cache, area, #[trigger] cache.entities@[index])
            ==> selected.contains(cache.entities@[index].entity_id)
    &&& intent.target is House ==> select::housed(intent, cache, selected)
    &&& !select::fixed(intent) && !(intent.target is House) && !select::any_local(intent, cache, area)
        ==> selected.len() <= 1
        && (selected.len() == 1 <==> select::count(intent, cache, cache.entities@.len() as int) == 1)
    &&& intent.target is Entity && intent.entity is None && select::any_local(intent, cache, area)
        ==> selected.len() == 1 && select::picked_local(intent, cache, area, selected[0])
            && forall|index: int| 0 <= index < cache.entities@.len()
                && select::local_match(intent, cache, area, #[trigger] cache.entities@[index])
                ==> !select::lower(cache.entities@[index].entity_id.0, selected[0].0)
}

/// True when the normalized name of `item` is `name`, or contains `name`, as `how` says.
pub open spec fn matches_name(item: MediaItem, name: Seq<char>, how: Matching) -> bool {
    match how {
        Matching::Equal => intent::normalized(item.name@) == name,
        Matching::Containing => crate::domain::contracts::infix(name, intent::normalized(item.name@)),
        Matching::Artist => credited(item.artists@, name),
    }
}

/// True when the normalized name of an artist of `artists` is `name`.
pub open spec fn credited(artists: Seq<Artist>, name: Seq<char>) -> bool {
    exists|index: int| 0 <= index < artists.len() && intent::normalized(#[trigger] artists[index].name@) == name
}

/// The test of `matches_name` with `name` and `how`.
pub open spec fn matcher(name: Seq<char>, how: Matching) -> spec_fn(MediaItem) -> bool {
    |item: MediaItem| matches_name(item, name, how)
}

/// The items of `items` that match `name` as `how` says, in order.
pub open spec fn matched(items: Seq<MediaItem>, name: Seq<char>, how: Matching) -> Seq<MediaItem> {
    items.filter(matcher(name, how))
}

/// The matches from `index` are the item at `index` when it matches, then the matches after it.
pub proof fn lemma_matched_step(items: Seq<MediaItem>, index: int, name: Seq<char>, how: Matching)
    requires
        0 <= index < items.len(),
    ensures
        matched(items.skip(index), name, how) == (if matches_name(items[index], name, how) {
            seq![items[index]]
        } else {
            Seq::empty()
        }) + matched(items.skip(index + 1), name, how),
{
    assert(items.skip(index) =~= seq![items[index]] + items.skip(index + 1));
    items.skip(index + 1).lemma_filter_prepend(items[index], matcher(name, how));
}

/// The items that `best_match` can give for `name`, best first.
pub open spec fn candidates(results: SearchResults, name: Seq<char>) -> Seq<MediaItem> {
    let name = intent::normalized(name);
    matched(results.playlists@, name, Matching::Equal)
        + matched(results.playlists@, name, Matching::Containing)
        + matched(results.artists@, name, Matching::Equal)
        + matched(results.albums@, name, Matching::Equal)
        + matched(results.tracks@, name, Matching::Equal)
}

/// The tracks that `first_track` can give for `artist`, in order.
pub open spec fn credited_tracks(results: SearchResults, artist: Seq<char>) -> Seq<MediaItem> {
    matched(results.tracks@, intent::normalized(artist), Matching::Artist)
}

} // verus!

/// Tests of `decide`.
#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;

    use rand::SeedableRng;

    use crate::domain::catalog::Filter;
    use crate::domain::model::Slot;
    use crate::domain::responses::Pool;
    use crate::domain::responses::Response;
    use crate::domain::state::Snapshot;
    use crate::domain::timers::TimerAction;
    use crate::testing::fakes::house;

    /// The value of `model.threshold` in `jarvis.toml`.
    const THRESHOLD: f32 = 0.6;

    /// The temperature sensor of the kitchen thermostat.
    const THERMOSTAT: &str = "sensor.thermostat_current_temperature";

    /// The pool `details`: the name, the state and the friendly name of each entity of a list.
    const DETAILS: &str = "{% for entity in entities %}[{{ entity.name }} {{ entity.state }} \
        {{ entity.attributes.friendly_name }}]{% else %}No entities.{% endfor %}";

    /// The kitchen lights of the reference house.
    const KITCHEN: [&str; 2] = ["light.kitchen", "light.strawberry_lamp"];

    /// The catalog of `intents.toml`.
    fn catalog() -> Catalog {
        toml::from_str(include_str!("../../intents.toml")).expect("intents.toml is a catalog")
    }

    /// One response for each intent of `catalog` and each required pool. The `lights_on` reply
    /// renders the area, and the `fan_on` reply renders the entity.
    fn pools(catalog: &Catalog) -> Pools {
        let names = catalog.intents.iter().map(|intent| intent.name.as_str());
        names
            .chain(["filler", "failure", "ask_area"])
            .map(|name| {
                let text = match name {
                    "lights_on" => "The {{ area }} lights.".to_owned(),
                    "temperature_query" => {
                        "It is {{ entity.state }} degrees in the {{ area }}.".to_owned()
                    }
                    "fan_on" => "The {{ entity.name }} is {{ entity.state }}.".to_owned(),
                    "names" => r#"{{ entities | map(attribute="name") | join(", ") }}"#.to_owned(),
                    "details" => DETAILS.to_owned(),
                    _ => format!("The {name} response."),
                };
                (name.to_owned(), pool(&[text]))
            })
            .collect()
    }

    /// A pool of `texts` with no uses.
    fn pool(texts: &[String]) -> Pool {
        let responses = texts.iter().map(|text| Response {
            text: text.clone(),
            uses: 0,
            generated: false,
        });
        Pool {
            responses: responses.collect(),
            last: None,
        }
    }

    /// The pools of `responses.toml`.
    fn filed() -> Pools {
        let file: BTreeMap<String, BTreeMap<String, BTreeMap<String, Vec<String>>>> =
            toml::from_str(include_str!("../../responses.toml")).expect("responses.toml is TOML");
        let pools = file["pools"].iter();
        pools
            .map(|(name, texts)| (name.clone(), pool(&texts["responses"])))
            .collect()
    }

    /// The decision of `catalog` in `cache` for the top label and probability `top`, the slot
    /// names and values `slots` and `request`.
    fn decided_for(
        catalog: &Catalog,
        top: (&str, f32),
        slots: &[(&str, &str)],
        request: &Request,
        cache: &StateCache,
    ) -> Decision {
        decided_with(catalog, &pools(catalog), top, slots, request, cache)
    }

    /// The decision of `catalog` with `pools` in `cache` for the top label and probability `top`,
    /// the slot names and values `slots` and `request`.
    fn decided_with(
        catalog: &Catalog,
        pools: &Pools,
        top: (&str, f32),
        slots: &[(&str, &str)],
        request: &Request,
        cache: &StateCache,
    ) -> Decision {
        let slots = slots.iter().map(|(name, value)| Slot {
            name: (*name).to_owned(),
            value: (*value).to_owned(),
        });
        let prediction = Prediction {
            ranked: vec![(top.0.to_owned(), top.1), ("fan_on".to_owned(), 0.01)],
            slots: slots.collect(),
        };
        let mut rng = StdRng::seed_from_u64(1);
        decide(
            &prediction,
            request,
            catalog,
            cache,
            pools,
            THRESHOLD,
            &mut rng,
        )
    }

    /// The decision for a top label `label` with `probability` and the transcript `transcript`
    /// on the kitchen satellite.
    fn decided(label: &str, probability: f32, transcript: &str) -> Decision {
        let request = Request {
            transcript: transcript.to_owned(),
            area: Some(AreaId("kitchen".to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let cache = StateCache::load(house());
        decided_for(&catalog(), (label, probability), &[], &request, &cache)
    }

    /// The decision of `catalog` for `label` with the area slot `slot` and the satellite in `area`.
    fn decided_in(
        catalog: &Catalog,
        label: &str,
        slot: Option<&str>,
        area: Option<&str>,
    ) -> Decision {
        let request = Request {
            transcript: String::new(),
            area: area.map(|area| AreaId(area.to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let slots: Vec<(&str, &str)> = slot.map(|value| ("area", value)).into_iter().collect();
        let cache = StateCache::load(house());
        decided_for(catalog, (label, 0.89), &slots, &request, &cache)
    }

    /// The filler response.
    fn filler() -> Chosen {
        Chosen {
            text: "The filler response.".to_owned(),
            pool: "filler".to_owned(),
            index: 0,
        }
    }

    /// The decision that defers `transcript` to System Two with the filler.
    fn deferral(transcript: &str) -> Decision {
        Decision::Defer {
            filler: filler(),
            job: Job::Llm(transcript.to_owned()),
        }
    }

    /// The decision of `catalog` for `label` in `cache` on the satellite in `area`.
    fn decided_at(catalog: &Catalog, label: &str, area: &str, cache: &StateCache) -> Decision {
        let request = Request {
            transcript: String::new(),
            area: Some(AreaId(area.to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        decided_for(catalog, (label, 0.89), &[], &request, cache)
    }

    /// The decision of `timer_set` 0.95 with `slots` on the satellite in `area`.
    fn timer_decision(slots: &[(&str, &str)], area: Option<&str>) -> Decision {
        let request = Request {
            transcript: "set a timer".to_owned(),
            area: area.map(|area| AreaId(area.to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let cache = StateCache::load(house());
        decided_for(&catalog(), ("timer_set", 0.95), slots, &request, &cache)
    }

    /// The `timer_set` decision with the `timer` and `duration` slots.
    fn set_timer(timer: Option<&str>, duration: Option<&str>) -> Decision {
        Decision::Timer(TimerRequest {
            intent: "timer_set".to_owned(),
            action: TimerAction::Set,
            timer: timer.map(str::to_owned),
            duration: duration.map(str::to_owned),
            transcript: "set a timer".to_owned(),
        })
    }

    /// AC-19.5-3.
    #[test]
    fn ac_19_5_3_timer_set_gives_the_timer_request() {
        let slots = [("duration", "five minutes"), ("timer", "chicken")];
        for area in [Some("kitchen"), None] {
            let decision = timer_decision(&slots, area);
            let expected = set_timer(Some("chicken"), Some("five minutes"));
            assert_eq!(decision, expected, "the decision in {area:?}");
        }
    }

    /// AC-19.5-4.
    #[test]
    fn ac_19_5_4_timer_set_without_slots_has_none() {
        assert_eq!(timer_decision(&[], None), set_timer(None, None));
    }

    /// AC-20.6-2.
    #[test]
    fn ac_20_6_2_mute_gives_the_mute_request() {
        let transcript = "mute for ten minutes";
        let cache = StateCache::load(house());
        for area in [Some("kitchen"), None] {
            let request = Request {
                transcript: transcript.to_owned(),
                area: area.map(|area| AreaId(area.to_owned())),
                now: Timestamp::UNIX_EPOCH,
                address: None,
            };
            let slots = [("duration", "ten minutes")];
            let decision = decided_for(&catalog(), ("mute", 0.95), &slots, &request, &cache);
            let expected = Decision::Mute(MuteRequest {
                intent: "mute".to_owned(),
                duration: Some("ten minutes".to_owned()),
                transcript: transcript.to_owned(),
            });
            assert_eq!(decision, expected, "the decision in {area:?}");
        }
    }

    /// The reference house with the state `state` for the entity `id`.
    fn changed(id: &str, state: &str) -> StateCache {
        let mut snapshot = house();
        let mut states = snapshot.states.iter();
        let position = states.position(|known| known.entity_id == id);
        let position = position.expect("the house has the entity");
        snapshot.states[position].state = state.to_owned();
        StateCache::load(snapshot)
    }

    /// The `temperature_query` reply `text` with no call.
    fn queried(text: &str) -> Decision {
        answered("temperature_query", text)
    }

    /// The reply `text` of the pool `pool` with no call.
    fn answered(pool: &str, text: &str) -> Decision {
        let reply = Chosen {
            text: text.to_owned(),
            pool: pool.to_owned(),
            index: 0,
        };
        Decision::Reply { reply, call: None }
    }

    /// The catalog with the list query `name`: the filters of `lights_on`, `target` and `state`.
    fn listing(name: &str, target: Target, state: Option<&str>) -> Catalog {
        let mut catalog = catalog();
        let mut list = catalog.intents[0].clone();
        list.name = name.to_owned();
        list.kind = Kind::Query;
        list.service = None;
        list.target = target;
        list.state = state.map(str::to_owned);
        catalog.intents.push(list);
        catalog
    }

    /// The decision of the list query `name` of `catalog` on the satellite in `area` of the
    /// reference house.
    fn listed(catalog: &Catalog, name: &str, area: &str) -> Decision {
        decided_at(catalog, name, area, &StateCache::load(house()))
    }

    /// The `lights_on` reply `text` with a `homeassistant.turn_on` call for `target`, if any.
    fn lights(text: &str, target: Option<&[&str]>) -> Decision {
        let call = target.map(|target| ServiceCall {
            domain: "homeassistant".to_owned(),
            service: "turn_on".to_owned(),
            target: target.iter().map(|id| (*id).to_owned()).collect(),
            data: Map::new(),
            return_response: false,
        });
        let reply = Chosen {
            text: text.to_owned(),
            pool: "lights_on".to_owned(),
            index: 0,
        };
        Decision::Reply { reply, call }
    }

    /// The catalog with the `service` of `lights_on`.
    fn serviced(service: Option<&str>) -> Catalog {
        let mut catalog = catalog();
        catalog.intents[0].service = service.map(str::to_owned);
        catalog
    }

    /// The call of `decision`.
    fn called(decision: Decision) -> ServiceCall {
        match decision {
            Decision::Reply {
                call: Some(call), ..
            } => call,
            other => panic!("the decision makes a call: {other:?}"),
        }
    }

    /// The data of the call of `decision`.
    fn data(decision: Decision) -> Map<String, Value> {
        called(decision).data
    }

    /// The `show` value of the `tv_show` call of `catalog` with `slots` in the office.
    fn content_id(catalog: &Catalog, slots: &[(&str, &str)]) -> Value {
        let request = Request {
            transcript: String::new(),
            area: Some(AreaId("office".to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let cache = StateCache::load(house());
        let decision = decided_for(catalog, ("tv_show", 0.89), slots, &request, &cache);
        data(decision)["show"].clone()
    }

    /// AC-4.5-2.
    #[test]
    fn ac_4_5_2_unknown_defers_with_transcript() {
        let transcript = "what is the weather like";
        assert_eq!(decided("unknown", 0.76, transcript), deferral(transcript));
    }

    /// AC-4.5-3.
    #[test]
    fn ac_4_5_3_low_probability_defers() {
        assert_eq!(
            decided("lights_on", 0.59, "turn on the lights"),
            deferral("turn on the lights")
        );
        assert_eq!(
            decided("lights_on", THRESHOLD, "turn on the lights"),
            lights("The kitchen lights.", Some(KITCHEN.as_slice()))
        );
    }

    /// AC-4.5-12.
    #[test]
    fn ac_4_5_12_label_not_in_catalog_defers() {
        assert_eq!(
            decided("open_garage", 0.95, "open the garage"),
            deferral("open the garage")
        );
    }

    /// The `ask_area` question for the area of `lights_on` with `slots` and the area names of the
    /// reference house as the choices.
    fn asking(slots: Vec<Slot>) -> Decision {
        let names = house().areas.into_iter().map(|area| area.name);
        let question = Chosen {
            text: "The ask_area response.".to_owned(),
            pool: "ask_area".to_owned(),
            index: 0,
        };
        let pending = Pending::Slot {
            intent: "lights_on".to_owned(),
            slots,
            missing: "area".to_owned(),
            choices: names.collect(),
            transcript: String::new(),
        };
        Decision::Ask { question, pending }
    }

    /// AC-10.5c-1.
    #[test]
    fn ac_10_5c_1_ask_keeps_the_transcript() {
        let request = Request {
            transcript: "turn on the lights".to_owned(),
            area: None,
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let cache = StateCache::load(house());
        let decision = decided_for(&catalog(), ("lights_on", 0.89), &[], &request, &cache);
        let Decision::Ask {
            pending: Pending::Slot { transcript, .. },
            ..
        } = decision
        else {
            panic!("lights_on without an area asks, got {decision:?}");
        };
        assert_eq!(transcript, "turn on the lights");
    }

    /// AC-10.4-1.
    #[test]
    fn ac_10_4_1_no_area_asks_for_the_area() {
        let decision = decided_in(&catalog(), "lights_on", None, None);
        assert_eq!(decision, asking(Vec::new()));
    }

    /// AC-10.4-2.
    #[test]
    fn ac_10_4_2_unknown_slot_area_asks_for_the_area() {
        let decision = decided_in(&catalog(), "lights_on", Some("attic"), Some("kitchen"));
        let (name, value) = ("area".to_owned(), "attic".to_owned());
        assert_eq!(decision, asking(vec![Slot { name, value }]));
    }

    /// AC-10.4-7.
    #[test]
    fn ac_10_4_7_missing_template_slot_defers() {
        for slot in [None, Some("attic")] {
            let decision = decided_in(&catalog(), "tv_show", slot, None);
            assert_eq!(decision, deferral(""), "area slot {slot:?}");
        }
    }

    /// AC-10.4-9.
    #[test]
    fn ac_10_4_9_alias_answer_uses_its_area() {
        let mut snapshot = house();
        snapshot.areas[3].aliases = vec!["Study".to_owned()];
        let cache = StateCache::load(snapshot);
        let request = Request {
            transcript: String::new(),
            area: None,
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let decided = |area: &str| {
            decided_for(
                &catalog(),
                ("lights_on", 0.89),
                &[("area", area)],
                &request,
                &cache,
            )
        };
        assert_eq!(decided("study"), decided("Office"));
    }

    /// AC-10.4-10.
    #[test]
    fn ac_10_4_10_house_slot_answers_from_the_house() {
        let cache = StateCache::load(house());
        let decision = replied("climate_query", Some("house"), "living_room", &cache);
        let text = "The thermostat is set to 66 degrees in heat mode.";
        assert_eq!(decision, answered("climate_query", text));
    }

    /// AC-4.5b-5.
    #[test]
    fn ac_4_5b_5_no_service_replies_without_call() {
        let decision = decided_in(&serviced(None), "lights_on", None, Some("garage"));
        assert_eq!(decision, lights("The garage lights.", None));
    }

    /// AC-4.5c-1.
    #[test]
    fn ac_4_5c_1_kitchen_lights_call() {
        let decision = decided_in(&catalog(), "lights_on", None, Some("kitchen"));
        assert_eq!(
            decision,
            lights("The kitchen lights.", Some(KITCHEN.as_slice()))
        );
    }

    /// AC-4.5c-2.
    #[test]
    fn ac_4_5c_2_slot_area_replaces_satellite_area() {
        let office = [
            "light.office_fan_light",
            "light.desk_led",
            "light.office_lamp",
            "light.workbench_led",
        ];
        let decision = decided_in(&catalog(), "lights_on", Some("Office"), Some("kitchen"));
        assert_eq!(
            decision,
            lights("The office lights.", Some(office.as_slice()))
        );
    }

    /// AC-4.5c-3.
    #[test]
    fn ac_4_5c_3_empty_selection_defers() {
        let decision = decided_in(&catalog(), "lights_on", None, Some("bathroom"));
        assert_eq!(decision, deferral(""));
    }

    /// AC-4.5d-1.
    #[test]
    fn ac_4_5d_1_climate_down_sends_number() {
        let call = thermostat_call("climate_down");
        assert_eq!(call.data["temperature"], Value::from(70));
    }

    /// The call of `label` from the Office satellite when the thermostat target is 72.
    fn thermostat_call(label: &str) -> ServiceCall {
        let mut snapshot = house();
        let thermostat = snapshot
            .states
            .iter_mut()
            .find(|state| state.entity_id == "climate.thermostat");
        let thermostat = thermostat.expect("the house has a thermostat");
        thermostat
            .attributes
            .insert("temperature".to_owned(), Value::from(72));
        let request = Request {
            transcript: String::new(),
            area: Some(AreaId("office".to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let cache = StateCache::load(snapshot);
        let decision = decided_for(&catalog(), (label, 0.89), &[], &request, &cache);
        called(decision)
    }

    /// AC-4.5d-2.
    #[test]
    fn ac_4_5d_2_show_slot_renders_string() {
        assert_eq!(content_id(&catalog(), &[("show", "24")]), Value::from("24"));
    }

    /// AC-4.5d-3.
    #[test]
    fn ac_4_5d_3_missing_slots() {
        let mut catalog = catalog();
        let decision = decided_in(&catalog, "tv_show", None, Some("office"));
        assert_eq!(decision, deferral(""));
        catalog.intents[3].optional = vec!["show".to_owned()];
        assert_eq!(content_id(&catalog, &[]), Value::from(""));
    }

    /// A `service` without a dot, an unregistered area or an entity without a state gives `Defer`
    /// with `Job::Llm`, and a reply renders the selected entity.
    #[test]
    fn deferrals_and_entity_reply() {
        let undotted = serviced(Some("turn_on"));
        assert_eq!(
            decided_in(&undotted, "lights_on", None, Some("kitchen")),
            deferral("")
        );
        assert_eq!(
            decided_in(&serviced(None), "lights_on", None, Some("attic")),
            deferral("")
        );
        let mut catalog = catalog();
        let Decision::Reply { reply, .. } = decided_in(&catalog, "fan_on", None, Some("office"))
        else {
            panic!("fan_on in the office gives a reply");
        };
        assert_eq!(reply.text, "The Office Fan is on.");
        catalog.intents[1].entity = Some("fan.missing".to_owned());
        assert_eq!(
            decided_in(&catalog, "fan_on", None, Some("office")),
            deferral("")
        );
    }

    /// AC-4.6-1.
    #[test]
    fn ac_4_6_1_temperature_query_reads_sensor() {
        let cache = changed(THERMOSTAT, "21");
        let decision = decided_at(&catalog(), "temperature_query", "kitchen", &cache);
        assert_eq!(decision, queried("It is 21 degrees in the kitchen."));
    }

    /// AC-4.6-2.
    #[test]
    fn ac_4_6_2_missing_query_entity_defers() {
        let mut catalog = catalog();
        let cache = StateCache::load(house());
        let decision = decided_at(&catalog, "temperature_query", "bathroom", &cache);
        assert_eq!(decision, deferral(""));
        catalog.intents[4].entity = Some("sensor.missing".to_owned());
        let decision = decided_at(&catalog, "temperature_query", "kitchen", &cache);
        assert_eq!(decision, deferral(""));
    }

    /// The filler and the `get_weather` fetch with `when = today` of the pool `weather`.
    fn weather() -> Decision {
        let arguments = Map::from_iter([("when".to_owned(), Value::from("today"))]);
        fetching("get_weather", arguments, "weather")
    }

    /// The filler and the fetch of `plugin` with `arguments` of the pool `pool`.
    fn fetching(plugin: &str, arguments: Map<String, Value>, pool: &str) -> Decision {
        let call = PluginCall {
            plugin: plugin.to_owned(),
            arguments,
        };
        let pool = pool.to_owned();
        let job = Job::Fetch { call, pool };
        Decision::Defer {
            filler: filler(),
            job,
        }
    }

    /// AC-17.4-1.
    #[test]
    fn ac_17_4_1_weather_fetches_from_the_plugin() {
        let cache = StateCache::load(house());
        let decision = decided_at(&catalog(), "weather", "kitchen", &cache);
        assert_eq!(decision, weather());
    }

    /// AC-17.4-2.
    #[test]
    fn ac_17_4_2_weather_needs_no_area() {
        assert_eq!(decided_in(&catalog(), "weather", None, None), weather());
    }

    /// AC-17.4-3.
    #[test]
    fn ac_17_4_3_fetch_without_plugin_defers() {
        let mut catalog = catalog();
        for intent in &mut catalog.intents {
            intent.plugin = None;
        }
        let decision = decided_in(&catalog, "weather", None, Some("kitchen"));
        assert_eq!(decision, deferral(""));
    }

    /// AC-4.6-4.
    #[test]
    fn ac_4_6_4_query_has_no_call() {
        let mut catalog = catalog();
        catalog.intents[4].service = Some("homeassistant.turn_on".to_owned());
        let cache = changed(THERMOSTAT, "21");
        let decision = decided_at(&catalog, "temperature_query", "kitchen", &cache);
        assert_eq!(decision, queried("It is 21 degrees in the kitchen."));
    }

    /// AC-18.1-2.
    #[test]
    fn ac_18_1_2_list_query_names_the_kept_entities() {
        let catalog = listing("names", Target::Entities, Some("on"));
        let names = "Ali's Living Room Lamp, TV Lamp";
        assert_eq!(
            listed(&catalog, "names", "living_room"),
            answered("names", names)
        );
    }

    /// AC-18.1-3.
    #[test]
    fn ac_18_1_3_no_kept_entity_gives_empty_entities() {
        let catalog = listing("details", Target::Entities, Some("dimmed"));
        assert_eq!(
            listed(&catalog, "details", "living_room"),
            answered("details", "No entities.")
        );
    }

    /// AC-18.1-4.
    #[test]
    fn ac_18_1_4_empty_list_selection_defers() {
        let catalog = listing("names", Target::Entities, Some("on"));
        assert_eq!(listed(&catalog, "names", "bathroom"), deferral(""));
    }

    /// AC-18.1-5.
    #[test]
    fn ac_18_1_5_house_query_needs_no_area() {
        let mut catalog = listing("names", Target::House, Some("home"));
        let people = catalog
            .intents
            .last_mut()
            .expect("the catalog has the list query");
        people.select = vec![Filter {
            domain: "person".to_owned(),
            name: None,
            device_class: None,
        }];
        let decision = decided_in(&catalog, "names", None, None);
        assert_eq!(decision, answered("names", "Ali, Louis"));
    }

    /// AC-18.1-6.
    #[test]
    fn ac_18_1_6_list_without_state_keeps_each_entity_with_a_state() {
        let catalog = listing("details", Target::Entities, None);
        let mut snapshot = house();
        let corner = "light.living_room_corner_lamp";
        snapshot.states.retain(|state| state.entity_id != corner);
        let cache = StateCache::load(snapshot);
        let decision = decided_at(&catalog, "details", "living_room", &cache);
        let text = "[Ali's Living Room Lamp on Ali's Living Room Lamp]\
            [Louis's Living Room Lamp off Louis's Living Room Lamp]\
            [Living Room Overhead Light unavailable Living Room Overhead Light][TV Lamp on TV Lamp]";
        assert_eq!(decision, answered("details", text));
    }

    /// The decision of the intent `label` of `intents.toml` with the pools of `responses.toml`,
    /// the area slot `slot` and the satellite in `area` of `cache`.
    fn replied(label: &str, slot: Option<&str>, area: &str, cache: &StateCache) -> Decision {
        let request = Request {
            transcript: String::new(),
            area: Some(AreaId(area.to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let slots: Vec<(&str, &str)> = slot.map(|value| ("area", value)).into_iter().collect();
        decided_with(&catalog(), &filed(), (label, 0.89), &slots, &request, cache)
    }

    /// AC-18.2-1.
    #[test]
    fn ac_18_2_1_lights_query_with_no_light_on_names_the_area() {
        let cache = StateCache::load(house());
        let decision = replied("lights_query", Some("garage"), "kitchen", &cache);
        let text = "No lights are on in the garage.";
        assert_eq!(decision, answered("lights_query", text));
    }

    /// AC-18.2-2.
    #[test]
    fn ac_18_2_2_lights_query_names_the_light_that_is_on() {
        let cache = StateCache::load(house());
        let decision = replied("lights_query", None, "kitchen", &cache);
        assert_eq!(decision, answered("lights_query", "Strawberry Lamp is on."));
    }

    /// AC-18.2-3.
    #[test]
    fn ac_18_2_3_brightness_query_gives_the_percent_of_each_light() {
        let mut snapshot = house();
        for state in &mut snapshot.states {
            match state.entity_id.as_str() {
                "light.office_fan_light" | "light.workbench_led" => state.state = "off".to_owned(),
                "light.office_lamp" => {
                    let brightness = Value::from(128);
                    state.attributes.insert("brightness".to_owned(), brightness);
                }
                _ => {}
            }
        }
        let office = StateCache::load(snapshot);
        let decision = replied("brightness_query", None, "office", &office);
        let text = "Desk LED is at 100 percent. Office Lamp is at 50 percent.";
        assert_eq!(decision, answered("brightness_query", text));
        let cache = StateCache::load(house());
        let decision = replied("brightness_query", None, "bedroom", &cache);
        let text = "Bedroom Fan Light is at 100 percent. Bedroom Lamp Left has no brightness \
            value. Bedroom Lamp Right has no brightness value. Bedroom Corner Lamp has no \
            brightness value.";
        assert_eq!(decision, answered("brightness_query", text));
    }

    /// AC-18.2-4.
    #[test]
    fn ac_18_2_4_repository_catalog_and_pools_are_valid() {
        let catalog = catalog();
        assert_eq!(catalog::validate_catalog(&catalog), Ok(()));
        let pools = filed();
        assert_eq!(responses::validate_pools(&pools, &catalog), Ok(()));
        let names = ["lights_query", "brightness_query"];
        let pooled = names.iter().all(|name| pools.contains_key(*name));
        assert!(pooled, "the pools {:?} have {names:?}", pools.keys());
    }

    /// The reference house with the lock, the garage door and the windows of sub-phase 18.3.
    /// The Kitchen Window has the state `kitchen`, and the Bedroom Window is `off`.
    fn secured(kitchen: &str) -> StateCache {
        let mut snapshot = house();
        let added = [
            ("lock.front_door", "Front Door", "outside", None, "locked"),
            (
                "cover.garage_door",
                "Garage Door",
                "garage",
                Some("garage"),
                "open",
            ),
            (
                "binary_sensor.kitchen_window",
                "Kitchen Window",
                "kitchen",
                Some("window"),
                kitchen,
            ),
            (
                "binary_sensor.bedroom_window",
                "Bedroom Window",
                "bedroom",
                Some("window"),
                "off",
            ),
        ];
        for entity in added {
            add(&mut snapshot, entity);
        }
        StateCache::load(snapshot)
    }

    /// Adds the entity with the ID, name, area, device class and state of `added` to
    /// `snapshot`, with no device.
    fn add(snapshot: &mut Snapshot, added: (&str, &str, &str, Option<&str>, &str)) {
        let (id, name, area, class, value) = added;
        let mut entity = snapshot.entities[0].clone();
        (entity.entity_id, entity.name) = (EntityId(id.to_owned()), name.to_owned());
        (entity.area_id, entity.device_id) = (Some(AreaId(area.to_owned())), None);
        let mut state = snapshot.states[0].clone();
        (state.entity_id, state.state) = (id.to_owned(), value.to_owned());
        let class = class.map(|class| ("device_class".to_owned(), Value::from(class)));
        state.attributes = class.into_iter().collect();
        snapshot.entities.push(entity);
        snapshot.states.push(state);
    }

    /// AC-18.3-1.
    #[test]
    fn ac_18_3_1_lock_query_names_the_lock_state() {
        let decision = replied("lock_query", None, "kitchen", &secured("on"));
        assert_eq!(
            decision,
            answered("lock_query", "The Front Door is locked.")
        );
    }

    /// AC-18.3-2.
    #[test]
    fn ac_18_3_2_garage_door_query_names_the_door_state() {
        let decision = replied("garage_door_query", None, "kitchen", &secured("on"));
        let text = "The Garage Door is open.";
        assert_eq!(decision, answered("garage_door_query", text));
    }

    /// AC-18.3-3.
    #[test]
    fn ac_18_3_3_windows_query_names_each_window_that_is_not_closed() {
        let cases = [
            ("on", "Kitchen Window is open."),
            ("off", "All windows are closed."),
            ("unavailable", "Kitchen Window is unavailable."),
        ];
        for (kitchen, text) in cases {
            let decision = replied("windows_query", None, "kitchen", &secured(kitchen));
            assert_eq!(
                decision,
                answered("windows_query", text),
                "Kitchen Window {kitchen}"
            );
        }
    }

    /// AC-18.4-1.
    #[test]
    fn ac_18_4_1_climate_query_gives_the_target_and_the_mode() {
        let cache = StateCache::load(house());
        let decision = replied("climate_query", None, "bedroom", &cache);
        let text = "The thermostat is set to 66 degrees in heat mode.";
        assert_eq!(decision, answered("climate_query", text));
    }

    /// AC-18.4-2.
    #[test]
    fn ac_18_4_2_climate_query_with_the_thermostat_off() {
        let cache = changed("climate.thermostat", "off");
        let decision = replied("climate_query", None, "bedroom", &cache);
        let text = "The thermostat is off.";
        assert_eq!(decision, answered("climate_query", text));
    }

    /// AC-18.4-3.
    #[test]
    fn ac_18_4_3_fan_query_names_the_fan_state() {
        let cache = StateCache::load(house());
        let decision = replied("fan_query", None, "living_room", &cache);
        let text = "The Living Room Fan is off.";
        assert_eq!(decision, answered("fan_query", text));
    }

    /// The reference house with each person of `people` `not_home`.
    fn away(people: &[&str]) -> StateCache {
        let mut snapshot = house();
        for state in &mut snapshot.states {
            if people.contains(&state.entity_id.as_str()) {
                state.state = "not_home".to_owned();
            }
        }
        StateCache::load(snapshot)
    }

    /// AC-18.5-1.
    #[test]
    fn ac_18_5_1_who_is_home_names_each_person_at_home() {
        let decision = replied("who_is_home", None, "kitchen", &away(&[]));
        let text = "Ali and Louis are home.";
        assert_eq!(decision, answered("who_is_home", text));
    }

    /// AC-18.5-2.
    #[test]
    fn ac_18_5_2_who_is_home_leaves_out_each_person_away() {
        let cases = [
            (&["person.louis"][..], "Ali is home."),
            (&["person.ali", "person.louis"][..], "Nobody is home."),
        ];
        for (people, text) in cases {
            let decision = replied("who_is_home", None, "kitchen", &away(people));
            assert_eq!(decision, answered("who_is_home", text), "away {people:?}");
        }
    }

    /// AC-18.5-3.
    #[test]
    fn ac_18_5_3_alarm_query_names_the_alarm_state() {
        let cases = [
            ("armed_home", "The alarm is armed home."),
            ("disarmed", "The alarm is off."),
        ];
        for (state, text) in cases {
            let cache = changed("alarm_control_panel.spring_alarm", state);
            let decision = replied("alarm_query", None, "kitchen", &cache);
            assert_eq!(decision, answered("alarm_query", text), "alarm {state}");
        }
    }

    /// The speaker of the Living Room that is not on the satellite device.
    const SPEAKER: &str = "media_player.carson_living_room_media_player";

    /// The Apple TV of the Living Room.
    const TV: &str = "media_player.living_room";

    /// The reference house with each player of `players` `playing` with its media attributes.
    fn playing(players: &[(&str, &[(&str, Value)])]) -> StateCache {
        let mut snapshot = house();
        for state in &mut snapshot.states {
            let found = players.iter().find(|(id, _)| state.entity_id == *id);
            if let Some((_, media)) = found {
                state.state = "playing".to_owned();
                let media = media
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), value.clone()));
                state.attributes.extend(media);
            }
        }
        StateCache::load(snapshot)
    }

    /// AC-18.6-1.
    #[test]
    fn ac_18_6_1_now_playing_names_each_player_that_plays_in_the_area() {
        let title = ("media_title", Value::from("Karma Police"));
        let song = [title, ("media_artist", Value::from("Radiohead"))];
        let cache = playing(&[(SPEAKER, &song)]);
        let decision = replied("now_playing", None, "living_room", &cache);
        let text = "Karma Police by Radiohead is playing on the Carson Living Room Media Player.";
        assert_eq!(decision, answered("now_playing", text));
        let cache = playing(&[(SPEAKER, &song), (TV, &[])]);
        let decision = replied("now_playing", None, "living_room", &cache);
        let text = format!("{text} Something with no title is playing on the Apple TV.");
        assert_eq!(decision, answered("now_playing", &text));
    }

    /// AC-18.6-2.
    #[test]
    fn ac_18_6_2_now_playing_reads_the_area_of_the_slot() {
        let show = [
            ("media_title", Value::from("Bluey")),
            ("media_artist", Value::Null),
        ];
        let cache = playing(&[(TV, &show)]);
        let decision = replied("now_playing", Some("living room"), "office", &cache);
        let text = "Bluey is playing on the Apple TV.";
        assert_eq!(decision, answered("now_playing", text));
    }

    /// AC-18.6-3.
    #[test]
    fn ac_18_6_3_now_playing_with_nothing_playing_names_the_area() {
        let decision = replied("now_playing", None, "living_room", &playing(&[]));
        let text = "Nothing is playing in the living room.";
        assert_eq!(decision, answered("now_playing", text));
    }

    /// The speaker of the Kitchen satellite device, the lowest entity ID of the Kitchen speakers.
    const KITCHEN_SPEAKER: &str = "media_player.carson_kitchen";

    /// The decision for `label` with the slots `slots` on the satellite in `area`.
    fn played(label: &str, slots: &[(&str, &str)], area: &str) -> Decision {
        played_in(label, slots, area, &StateCache::load(house()))
    }

    /// The decision for `label` with the slots `slots` on the satellite in `area` of `cache`.
    fn played_in(label: &str, slots: &[(&str, &str)], area: &str, cache: &StateCache) -> Decision {
        let request = Request {
            transcript: String::new(),
            area: Some(AreaId(area.to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        decided_for(&catalog(), (label, 0.89), slots, &request, cache)
    }

    /// AC-18.7-1.
    #[test]
    fn ac_18_7_1_play_music_calls_music_assistant_on_the_speaker_of_the_area() {
        let call = called(played("play_music", &[("media", "radiohead")], "kitchen"));
        let mut data = Map::new();
        data.insert("media_id".to_owned(), Value::from("radiohead"));
        let expected = ServiceCall {
            domain: "music_assistant".to_owned(),
            service: "play_media".to_owned(),
            target: vec![KITCHEN_SPEAKER.to_owned()],
            data,
            return_response: false,
        };
        assert_eq!(call, expected);
    }

    /// AC-18.7-2.
    #[test]
    fn ac_18_7_2_play_music_plays_in_the_area_of_the_slot() {
        let slots = [("media", "jazz"), ("area", "kitchen")];
        let call = called(played("play_music", &slots, "office"));
        assert_eq!(call.target, [KITCHEN_SPEAKER]);
    }

    /// AC-18.7-3.
    #[test]
    fn ac_18_7_3_play_radio_sends_radio_mode_as_a_boolean() {
        let data = data(played("play_radio", &[("media", "radiohead")], "kitchen"));
        assert_eq!(data["radio_mode"], Value::Bool(true));
    }

    /// AC-18.7-4.
    #[test]
    fn ac_18_7_4_queue_music_adds_to_the_queue() {
        let data = data(played("queue_music", &[("media", "yesterday")], "kitchen"));
        assert_eq!(data["enqueue"], Value::from("add"));
    }

    /// AC-18.7-5.
    #[test]
    fn ac_18_7_5_play_music_on_the_only_speaker_of_the_satellite() {
        let call = called(played("play_music", &[("media", "radiohead")], "bedroom"));
        assert_eq!(call.target, ["media_player.carson_bedroom"]);
    }

    /// AC-18.8-1.
    #[test]
    fn ac_18_8_1_music_next_skips_on_the_speaker_of_the_area() {
        let call = called(played("music_next", &[], "kitchen"));
        let expected = ServiceCall {
            domain: "media_player".to_owned(),
            service: "media_next_track".to_owned(),
            target: vec![KITCHEN_SPEAKER.to_owned()],
            data: Map::new(),
            return_response: false,
        };
        assert_eq!(call, expected);
    }

    /// AC-18.8-2.
    #[test]
    fn ac_18_8_2_pause_and_volume_call_their_service_on_the_speaker() {
        for (label, service) in [
            ("music_pause", "media_pause"),
            ("volume_up", "volume_up"),
            ("volume_down", "volume_down"),
        ] {
            let call = called(played(label, &[], "kitchen"));
            assert_eq!(
                (call.domain.as_str(), call.service.as_str()),
                ("media_player", service),
                "{label} calls media_player.{service}"
            );
            assert_eq!(
                call.target,
                [KITCHEN_SPEAKER],
                "{label} targets the speaker"
            );
        }
    }

    /// AC-18.8-3.
    #[test]
    fn ac_18_8_3_volume_set_sends_the_level_as_a_number() {
        let data = data(played("volume_set", &[("volume", "50")], "kitchen"));
        assert_eq!(data["volume_level"], Value::from(0.5));
    }

    /// The Music Assistant group player "Downstairs Speakers".
    const DOWNSTAIRS: &str = "media_player.downstairs";

    /// Sets the `group_members` of the group player `id` of `snapshot` to `members`.
    fn regroup(snapshot: &mut Snapshot, id: &str, members: &[&str]) {
        let mut states = snapshot.states.iter_mut();
        let state = states.find(|state| state.entity_id == id);
        let attributes = &mut state.expect("the house has the group player").attributes;
        attributes.insert("group_members".to_owned(), Value::from(members.to_vec()));
    }

    /// The target of `play_music` with the area slot "office speakers" in `snapshot`.
    fn office_target(snapshot: Snapshot) -> Vec<String> {
        let slots = [("media", "jazz"), ("area", "office speakers")];
        let cache = StateCache::load(snapshot);
        called(played_in("play_music", &slots, "kitchen", &cache)).target
    }

    /// True when `decision` asks from `ask_area`.
    fn asks_area(decision: &Decision) -> bool {
        matches!(decision, Decision::Ask { question, .. } if question.pool == "ask_area")
    }

    /// AC-18.15-1.
    #[test]
    fn ac_18_15_1_play_music_downstairs_plays_on_the_group() {
        let request = Request {
            transcript: String::new(),
            area: Some(AreaId("kitchen".to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let cache = StateCache::load(house());
        let slots = [("media", "jazz"), ("area", "downstairs")];
        let top = ("play_music", 0.89);
        let decision = decided_with(&catalog(), &filed(), top, &slots, &request, &cache);
        let replied =
            matches!(&decision, Decision::Reply { reply, .. } if reply.text == "Playing jazz.");
        assert!(replied, "{decision:?}");
        let call = called(decision);
        let service = format!("{}.{}", call.domain, call.service);
        assert_eq!(service, "music_assistant.play_media");
        assert_eq!(call.target, [DOWNSTAIRS]);
        let data = Value::from(call.data);
        assert_eq!(data, serde_json::json!({ "media_id": "jazz" }));
    }

    /// AC-18.15-2.
    #[test]
    fn ac_18_15_2_downstairs_speakers_plays_on_the_group() {
        let slots = [("media", "jazz"), ("area", "downstairs speakers")];
        let call = called(played("play_music", &slots, "kitchen"));
        assert_eq!(call.target, [DOWNSTAIRS]);
    }

    /// AC-18.15-3.
    #[test]
    fn ac_18_15_3_radio_and_queue_play_on_the_group() {
        for label in ["play_radio", "queue_music"] {
            let slots = [("media", "jazz"), ("area", "downstairs")];
            let call = called(played(label, &slots, "kitchen"));
            assert_eq!(call.target, [DOWNSTAIRS], "{label}");
        }
    }

    /// AC-18.15-4.
    #[test]
    fn ac_18_15_4_unknown_name_asks_for_the_area() {
        let slots = [("media", "jazz"), ("area", "upstairs")];
        let decision = played("play_music", &slots, "kitchen");
        assert!(asks_area(&decision), "{decision:?}");
    }

    /// AC-18.15-5.
    #[test]
    fn ac_18_15_5_lights_downstairs_ask_for_the_area() {
        let decision = decided_in(&catalog(), "lights_on", Some("downstairs"), Some("kitchen"));
        assert!(asks_area(&decision), "{decision:?}");
    }

    /// AC-18.15-6.
    #[test]
    fn ac_18_15_6_two_groups_give_the_lower_entity_id() {
        let mut snapshot = house();
        regroup(
            &mut snapshot,
            "media_player.office_speakers_2",
            &["media_player.carson_office"],
        );
        assert_eq!(office_target(snapshot), ["media_player.office_speakers"]);
    }

    /// AC-18.15-7.
    #[test]
    fn ac_18_15_7_group_with_no_members_is_skipped() {
        let mut snapshot = house();
        regroup(
            &mut snapshot,
            "media_player.office_speakers_2",
            &["media_player.carson_office"],
        );
        regroup(&mut snapshot, "media_player.office_speakers", &[]);
        assert_eq!(office_target(snapshot), ["media_player.office_speakers_2"]);
    }

    /// AC-18.15-8.
    #[test]
    fn ac_18_15_8_player_that_is_no_group_asks() {
        let mut snapshot = house();
        snapshot
            .states
            .retain(|state| state.entity_id != DOWNSTAIRS);
        let cache = StateCache::load(snapshot);
        let slots = [("media", "jazz"), ("area", "downstairs speakers")];
        let decision = played_in("play_music", &slots, "kitchen", &cache);
        assert!(asks_area(&decision), "{decision:?}");
    }

    /// The other speaker of "Downstairs Speakers".
    const LIVING_SPEAKER: &str = "media_player.carson_living_room";

    /// The call of `label` with `slots` and the area slot "downstairs" when each of `playing` plays.
    fn downstairs(label: &str, slots: &[(&str, &str)], playing: &[&str]) -> ServiceCall {
        let mut snapshot = house();
        for state in &mut snapshot.states {
            if playing.contains(&state.entity_id.as_str()) {
                "playing".clone_into(&mut state.state);
            }
        }
        let mut slots = slots.to_vec();
        slots.push(("area", "downstairs"));
        let cache = StateCache::load(snapshot);
        called(played_in(label, &slots, "kitchen", &cache))
    }

    /// AC-18.15b-1.
    #[test]
    fn ac_18_15b_1_pause_on_the_playing_group() {
        let call = downstairs("music_pause", &[], &[DOWNSTAIRS]);
        assert_eq!(call.service, "media_pause");
        assert_eq!(call.target, [DOWNSTAIRS]);
    }

    /// AC-18.15b-2.
    #[test]
    fn ac_18_15b_2_pause_on_the_one_playing_member() {
        let call = downstairs("music_pause", &[], &[KITCHEN_SPEAKER]);
        assert_eq!(call.target, [KITCHEN_SPEAKER]);
    }

    /// AC-18.15b-3.
    #[test]
    fn ac_18_15b_3_pause_on_each_playing_member_in_order() {
        let call = downstairs("music_pause", &[], &[LIVING_SPEAKER, KITCHEN_SPEAKER]);
        assert_eq!(call.target, [KITCHEN_SPEAKER, LIVING_SPEAKER]);
    }

    /// AC-18.15b-4.
    #[test]
    fn ac_18_15b_4_pause_on_the_group_when_nothing_plays() {
        let call = downstairs("music_pause", &[], &[]);
        assert_eq!(call.target, [DOWNSTAIRS]);
    }

    /// AC-18.15b-5.
    #[test]
    fn ac_18_15b_5_volume_on_the_playing_member() {
        let call = downstairs("volume_set", &[("volume", "50")], &[KITCHEN_SPEAKER]);
        assert_eq!(call.service, "volume_set");
        assert_eq!(call.target, [KITCHEN_SPEAKER]);
        assert_eq!(call.data["volume_level"], Value::from(0.5));
    }

    /// AC-18.15b-6.
    #[test]
    fn ac_18_15b_6_play_keeps_the_whole_group() {
        let call = downstairs("play_music", &[("media", "jazz")], &[KITCHEN_SPEAKER]);
        assert_eq!(call.target, [DOWNSTAIRS]);
    }

    /// AC-18.19c-6.
    #[test]
    fn ac_18_19c_6_play_data_holds_the_parts_of_the_link() {
        let call = called(played("play_movie", &[("movie", "The Matrix")], "office"));
        let mut movie = Map::new();
        movie.insert("movie".to_owned(), Value::from("The Matrix"));
        let expected = ServiceCall {
            domain: "media_player".to_owned(),
            service: "play_media".to_owned(),
            target: vec![TV.to_owned()],
            data: movie,
            return_response: false,
        };
        assert_eq!(call, expected);
        words_become_numbers();
    }

    /// Checks the data of `continue_show`, of `play_episode` with number words and of
    /// `volume_set` with a number word.
    fn words_become_numbers() {
        let next = serde_json::json!({ "show": "the office", "mode": "next" });
        let shown = data(played("continue_show", &[("show", "the office")], "office"));
        assert_eq!(Value::Object(shown), next);
        let slots = [
            ("show", "the office"),
            ("season", "two"),
            ("episode", "five"),
        ];
        let episode = serde_json::json!({ "show": "the office", "season": 2, "episode": 5 });
        let played_episode = data(played("play_episode", &slots, "office"));
        assert_eq!(Value::Object(played_episode), episode);
        let data = data(played("volume_set", &[("volume", "fifty")], "kitchen"));
        assert_eq!(data["volume_level"], Value::from(0.5));
    }

    /// AC-18.19d-3.
    #[test]
    fn ac_18_19d_3_show_plays_the_next_episode() {
        let call = called(played("tv_show", &[("show", "the office")], "office"));
        let expected = serde_json::json!({ "show": "the office", "mode": "next" });
        assert_eq!(call.service, "play_media");
        assert_eq!(call.target, [TV]);
        assert_eq!(Value::Object(call.data), expected);
    }

    /// The call of `media_player.<service>` on the TV with no data.
    fn on_tv(service: &str) -> ServiceCall {
        ServiceCall {
            domain: "media_player".to_owned(),
            service: service.to_owned(),
            target: vec![TV.to_owned()],
            data: Map::new(),
            return_response: false,
        }
    }

    /// The `seek_position` of the `label` call with `slots` from the Office when the TV is in
    /// `state` at the media position `position`.
    fn seek(label: &str, slots: &[(&str, &str)], state: &str, position: u32) -> Value {
        let cache = tv_at(state, position);
        data(played_in(label, slots, "office", &cache))["seek_position"].clone()
    }

    /// The reference house with the TV in `state` at the media position `position`, updated 60 s
    /// before `Timestamp::UNIX_EPOCH`.
    fn tv_at(state: &str, position: u32) -> StateCache {
        let mut snapshot = house();
        let tv = snapshot
            .states
            .iter_mut()
            .find(|known| known.entity_id == TV);
        let tv = tv.expect("the house has the TV");
        tv.state = state.to_owned();
        let updated = Value::from("1969-12-31T23:59:00.000000+00:00");
        tv.attributes
            .insert("media_position".to_owned(), Value::from(position));
        tv.attributes
            .insert("media_position_updated_at".to_owned(), updated);
        StateCache::load(snapshot)
    }

    /// AC-18.10-1.
    #[test]
    fn ac_18_10_1_tv_pause_pauses_the_tv() {
        assert_eq!(
            called(played("tv_pause", &[], "office")),
            on_tv("media_pause")
        );
    }

    /// AC-18.10-2.
    #[test]
    fn ac_18_10_2_tv_skip_seeks_30_s_past_the_paused_position() {
        assert_eq!(seek("tv_skip", &[], "paused", 600), Value::from(630.0));
    }

    /// AC-18.10-3.
    #[test]
    fn ac_18_10_3_tv_skip_adds_the_time_since_the_update_while_playing() {
        assert_eq!(seek("tv_skip", &[], "playing", 600), Value::from(690.0));
    }

    /// AC-18.10-4.
    #[test]
    fn ac_18_10_4_tv_stop_stops_the_tv() {
        assert_eq!(
            called(played("tv_stop", &[], "office")),
            on_tv("media_stop")
        );
    }

    /// AC-18.10-5.
    #[test]
    fn ac_18_10_5_tv_skip_without_a_position_defers() {
        assert_eq!(played("tv_skip", &[], "office"), deferral(""));
    }

    /// AC-21.1-2.
    #[test]
    fn ac_21_1_2_tv_resume_plays_the_tv() {
        let call = called(played("tv_resume", &[], "office"));
        assert_eq!(call, on_tv("media_play"));
    }

    /// AC-21.1-3.
    #[test]
    fn ac_21_1_3_tv_rewind_goes_back_30_s_or_the_spoken_time() {
        let durations = [
            (None, 570.0),
            (Some("two minutes"), 480.0),
            (Some("ten seconds"), 590.0),
        ];
        for (duration, expected) in durations {
            let slots: Vec<(&str, &str)> = duration
                .map(|text| ("duration", text))
                .into_iter()
                .collect();
            let position = seek("tv_rewind", &slots, "paused", 600);
            assert_eq!(
                position.as_f64(),
                Some(expected),
                "{duration:?} gives {position}"
            );
        }
    }

    /// AC-21.1-4.
    #[test]
    fn ac_21_1_4_tv_rewind_adds_the_time_since_the_update_while_playing() {
        let position = seek("tv_rewind", &[], "playing", 600);
        assert_eq!(position.as_f64(), Some(630.0), "seek position {position}");
    }

    /// AC-21.1-5.
    #[test]
    fn ac_21_1_5_tv_rewind_stops_at_the_start() {
        let position = seek("tv_rewind", &[], "paused", 20);
        assert_eq!(position.as_f64(), Some(0.0), "seek position {position}");
    }

    /// AC-21.1-6.
    #[test]
    fn ac_21_1_6_tv_rewind_without_a_position_or_duration_defers() {
        assert_eq!(played("tv_rewind", &[], "office"), deferral(""));
        let slots = [("duration", "half an hour")];
        let decision = played_in("tv_rewind", &slots, "office", &tv_at("paused", 600));
        assert_eq!(decision, deferral(""));
    }

    /// AC-18.12-1.
    #[test]
    fn ac_18_12_1_new_shows_fetches_from_the_plugin() {
        let fetch = fetching("get_new_shows", Map::new(), "new_shows");
        assert_eq!(decided_in(&catalog(), "new_shows", None, None), fetch);
    }

    /// The `homeassistant.turn_off` call for `target`.
    fn turned_off(target: &[&str]) -> ServiceCall {
        ServiceCall {
            domain: "homeassistant".to_owned(),
            service: "turn_off".to_owned(),
            target: target.iter().map(|id| (*id).to_owned()).collect(),
            data: Map::new(),
            return_response: false,
        }
    }

    /// AC-18.16-1.
    #[test]
    fn ac_18_16_1_lights_off_turns_off_the_lights_of_the_area() {
        let call = called(played("lights_off", &[], "kitchen"));
        assert_eq!(call, turned_off(&KITCHEN));
    }

    /// AC-18.16-2.
    #[test]
    fn ac_18_16_2_fan_off_turns_off_the_fan_of_the_area() {
        let call = called(played("fan_off", &[], "office"));
        assert_eq!(call, turned_off(&["fan.office_fan"]));
        let call = called(played("fan_off", &[], "living_room"));
        assert_eq!(call, turned_off(&["switch.living_room_fan"]));
    }

    /// AC-18.16-3.
    #[test]
    fn ac_18_16_3_climate_up_sends_two_degrees_more() {
        let call = thermostat_call("climate_up");
        let service = (call.domain.as_str(), call.service.as_str());
        assert_eq!(service, ("climate", "set_temperature"));
        assert_eq!(call.data["temperature"], Value::from(74));
    }

    /// The call of `media_player.<service>` on the Kitchen speaker with no data.
    fn on_speaker(service: &str) -> ServiceCall {
        ServiceCall {
            domain: "media_player".to_owned(),
            service: service.to_owned(),
            target: vec![KITCHEN_SPEAKER.to_owned()],
            data: Map::new(),
            return_response: false,
        }
    }

    /// AC-18.16-4.
    #[test]
    fn ac_18_16_4_music_resume_plays_on_the_speaker_of_the_area() {
        let call = called(played("music_resume", &[], "kitchen"));
        assert_eq!(call, on_speaker("media_play"));
    }

    /// AC-18.16-5.
    #[test]
    fn ac_18_16_5_music_previous_goes_back_on_the_speaker_of_the_area() {
        let call = called(played("music_previous", &[], "kitchen"));
        assert_eq!(call, on_speaker("media_previous_track"));
    }

    /// AC-18.16-6.
    #[test]
    fn ac_18_16_6_tv_off_turns_off_the_tv() {
        let call = called(played("tv_off", &[], "office"));
        assert_eq!(call, on_tv("turn_off"));
    }

    /// The targets of `tv_pause`, `tv_stop`, `tv_off` and `play_movie` from the Office, the
    /// Bedroom and the Living Room in `cache`.
    fn tv_targets(cache: &StateCache) -> Vec<Vec<String>> {
        let movie = [("movie", "the matrix")];
        let requests = [
            ("tv_pause", &[][..]),
            ("tv_stop", &[]),
            ("tv_off", &[]),
            ("play_movie", &movie),
        ];
        let mut targets = Vec::new();
        for area in ["office", "bedroom", "living_room"] {
            for (label, slots) in requests {
                targets.push(called(played_in(label, slots, area, cache)).target);
            }
        }
        targets
    }

    /// AC-18.19b-1.
    #[test]
    fn ac_18_19b_1_tv_intents_target_the_apple_tv_from_each_area() {
        let targets = tv_targets(&StateCache::load(house()));
        assert_eq!(targets, vec![vec![TV.to_owned()]; 12]);
    }

    /// AC-18.19b-2.
    #[test]
    fn ac_18_19b_2_a_living_room_tv_player_does_not_change_the_target() {
        let mut snapshot = house();
        let sony = (
            "media_player.living_room_tv",
            "Living Room TV",
            "living_room",
        );
        add(&mut snapshot, (sony.0, sony.1, sony.2, None, "on"));
        let targets = tv_targets(&StateCache::load(snapshot));
        assert_eq!(targets, vec![vec![TV.to_owned()]; 12]);
    }

    /// AC-7.6-3.
    #[test]
    fn ac_7_6_3_area_states_give_the_unskipped_entities_of_the_area() {
        let cache = StateCache::load(house());
        let light = EntityState {
            name: "Garage Light".to_owned(),
            entity_id: "switch.garage_light".to_owned(),
            state: "off".to_owned(),
        };
        assert_eq!(area_states("garage", &cache), Some(vec![light]));
        assert_eq!(area_states("attic", &cache), None);
    }

    /// The domains of `openai.read_services` in `jarvis.toml`.
    const READ_DOMAINS: [&str; 2] = ["calendar", "todo"];

    /// The reference house with `calendar.family` and `light.porch`, both with no area and hidden
    /// by `hidden_by`.
    fn unassigned_house(hidden_by: Option<&str>) -> StateCache {
        let mut snapshot = house();
        for (id, name) in [("calendar.family", "Family"), ("light.porch", "Porch")] {
            let mut state = snapshot.states[0].clone();
            state.entity_id = id.to_owned();
            state.state = "off".to_owned();
            let mut entity = snapshot.entities[0].clone();
            entity.entity_id = EntityId(id.to_owned());
            entity.name = name.to_owned();
            (entity.area_id, entity.device_id) = (None, None);
            entity.hidden_by = hidden_by.map(str::to_owned);
            snapshot.states.push(state);
            snapshot.entities.push(entity);
        }
        StateCache::load(snapshot)
    }

    /// The unassigned entities of the question from the kitchen in `cache`.
    fn unassigned_of(cache: &StateCache) -> Vec<EntityState> {
        let kitchen = AreaId("kitchen".to_owned());
        let now = jiff::civil::date(2026, 10, 26).at(8, 0, 0, 0);
        question(
            "what is on",
            Some(&kitchen),
            "Home",
            now,
            cache,
            &READ_DOMAINS,
        )
        .unassigned
    }

    /// AC-7.7-1.
    #[test]
    fn ac_7_7_1_question_has_the_calendar_with_no_area() {
        let family = EntityState {
            name: "Family".to_owned(),
            entity_id: "calendar.family".to_owned(),
            state: "off".to_owned(),
        };
        assert_eq!(unassigned_of(&unassigned_house(None)), [family]);
    }

    /// AC-7.7-2.
    #[test]
    fn ac_7_7_2_question_leaves_out_a_light_with_no_area() {
        let unassigned = unassigned_of(&unassigned_house(None));
        let lights = unassigned
            .iter()
            .filter(|item| item.entity_id.starts_with("light."));
        assert_eq!(lights.count(), 0, "{unassigned:?}");
    }

    /// AC-7.7-4.
    #[test]
    fn ac_7_7_4_question_leaves_out_a_hidden_calendar() {
        assert_eq!(unassigned_of(&unassigned_house(Some("user"))), []);
    }

    /// AC-4.6-5.
    #[test]
    fn ac_4_6_5_query_reads_lowest_unskipped_sensor() {
        let mut catalog = catalog();
        let cache = StateCache::load(house());
        let decision = decided_at(&catalog, "temperature_query", "office", &cache);
        assert_eq!(decision, queried("It is 64.0 degrees in the office."));
        catalog.intents[4].exclude = vec!["sensor.climate_sensor_air_temperature".to_owned()];
        let decision = decided_at(&catalog, "temperature_query", "office", &cache);
        assert_eq!(decision, queried("It is 63.5 degrees in the office."));
    }

    /// The media type and the name of `best_match` of `name` in the playlists, the artists, the
    /// albums and the tracks with the names of `lists`.
    fn best(lists: [&[&str]; 4], name: &str) -> Option<String> {
        let types = ["playlist", "artist", "album", "track"].into_iter();
        let pairs = types.zip(lists).map(|(media_type, names)| {
            let item =
                |name| serde_json::json!({ "media_type": media_type, "uri": "", "name": name });
            (format!("{media_type}s"), names.iter().map(item).collect())
        });
        let results = serde_json::from_value(Value::Object(pairs.collect())).expect("the results");
        let found = best_match(&results, name)?;
        Some(format!("{} {}", found.media_type, found.name))
    }

    /// AC-18.13-1.
    #[test]
    fn ac_18_13_1_playlist_with_the_name_comes_before_one_that_contains_it() {
        let found = best([&["Hip Hop Mix", "Hip Hop"], &[], &[], &[]], "hip hop");
        assert_eq!(found.as_deref(), Some("playlist Hip Hop"));
    }

    /// AC-18.13-2.
    #[test]
    fn ac_18_13_2_playlist_that_contains_the_name_matches() {
        let found = best([&["jazzy"], &[], &[], &[]], "jazz");
        assert_eq!(found.as_deref(), Some("playlist jazzy"));
    }

    /// AC-18.13-3.
    #[test]
    fn ac_18_13_3_artist_comes_before_album_and_track() {
        let all = ["Radiohead"].as_slice();
        let found = best([&[], all, all, all], "radiohead");
        assert_eq!(found.as_deref(), Some("artist Radiohead"));
        let found = best([&[], &[], &[], &["Jazz"]], "jazz");
        assert_eq!(found.as_deref(), Some("track Jazz"));
    }

    /// AC-18.13-4.
    #[test]
    fn ac_18_13_4_no_match_gives_none() {
        let found = best(
            [&["Rock"], &["Jazz Messengers"], &[], &["Jazz Standards"]],
            "jazz",
        );
        assert_eq!(found, None);
    }

    /// AC-18.14-3.
    #[test]
    fn ac_18_14_3_track_is_chosen_by_its_artist_not_its_name() {
        let track = |name, artist| {
            serde_json::json!({ "media_type": "track", "uri": "", "name": name,
                "artists": [{ "media_type": "artist", "name": artist }] })
        };
        let tracks = [
            track("The National Anthem", "Radiohead"),
            track("Bloodbuzz Ohio", "The National"),
        ];
        let results = serde_json::from_value(serde_json::json!({ "tracks": tracks }));
        let results: SearchResults = results.expect("the results");
        let found = first_track(&results, "the national").map(|track| track.name.as_str());
        assert_eq!(found, Some("Bloodbuzz Ohio"));
        assert_eq!(first_track(&results, "muse"), None);
    }

    /// AC-15.9-1.
    #[test]
    fn ac_15_9_1_reply_uses_the_form_of_address_of_the_request() {
        let request = Request {
            transcript: String::new(),
            area: Some(AreaId("kitchen".to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: Some("Lady Lang".to_owned()),
        };
        let texts = [
            "I will turn on the lights.",
            "I will turn on the lights for you, {{ address }}.",
        ];
        let mut lights = pool(&texts.map(str::to_owned));
        lights.responses[0].uses = 1;
        let mut pools = filed();
        pools.insert("lights_on".to_owned(), lights);
        let cache = StateCache::load(house());
        let top = ("lights_on", 0.89);
        let decision = decided_with(&catalog(), &pools, top, &[], &request, &cache);
        let text = "I will turn on the lights for you, Lady Lang.";
        let replied = matches!(&decision, Decision::Reply { reply, .. } if reply.text == text);
        assert!(replied, "{decision:?}");
    }

    /// The decision of `on_playing` for a test shuffle intent on the satellite in `area` when each
    /// player of `players` is `playing`.
    fn shuffled(area: Option<&str>, players: &[(&str, &[(&str, Value)])]) -> Decision {
        let mut intents = catalog().intents.into_iter();
        let found = intents.find(|intent| intent.name == "music_pause");
        let mut shuffle = found.expect("intents.toml has music_pause");
        shuffle.name = "shuffle_on".to_owned();
        shuffle.service = Some("media_player.shuffle_set".to_owned());
        shuffle.data = BTreeMap::from([("shuffle".to_owned(), "{{ true }}".to_owned())]);
        let request = Request {
            transcript: String::new(),
            area: area.map(|area| AreaId(area.to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let mut pools = filed();
        let shuffle_pool = pool(&["Shuffle is on.".to_owned()]);
        pools.insert("shuffle_on".to_owned(), shuffle_pool);
        on_playing(
            &shuffle,
            &request,
            &playing(players),
            &pools,
            &mut StdRng::seed_from_u64(1),
        )
    }

    /// AC-22.1-6.
    #[test]
    fn ac_22_1_6_on_playing_calls_the_playing_player() {
        let decision = shuffled(Some("office"), &[("media_player.carson_kitchen", &[])]);
        let text = "Shuffle is on.";
        let replied = matches!(&decision, Decision::Reply { reply, .. } if reply.text == text);
        assert!(replied, "{decision:?}");
        let call = called(decision);
        let data = Map::from_iter([("shuffle".to_owned(), Value::Bool(true))]);
        let service = format!("{}.{}", call.domain, call.service);
        assert_eq!(service, "media_player.shuffle_set");
        let target = vec!["media_player.carson_kitchen".to_owned()];
        assert_eq!((call.target, call.data), (target, data));
    }

    /// AC-22.1-7.
    #[test]
    fn ac_22_1_7_nothing_playing_replies_with_no_call() {
        for area in [Some("office"), None] {
            let decision = shuffled(area, &[]);
            let replied = matches!(&decision, Decision::Reply { reply, call: None } if reply.pool == "nothing_playing");
            assert!(replied, "{area:?}: {decision:?}");
        }
    }

    /// The states of AC-25.1-1.
    const FIELD: [(&str, &str); 4] = [
        (LIVING_SPEAKER, "unavailable"),
        (KITCHEN_SPEAKER, "playing"),
        (SPEAKER, "playing"),
        (DOWNSTAIRS, "playing"),
    ];

    /// The states of AC-25.1-2.
    const SILENT: [(&str, &str); 2] = [(TV, "playing"), ("media_player.carson_office", "paused")];

    /// The reference house with each player of `states` in its state.
    fn in_states(states: &[(&str, &str)]) -> StateCache {
        let mut snapshot = house();
        for state in &mut snapshot.states {
            if let Some((_, wanted)) = states.iter().find(|(id, _)| state.entity_id == *id) {
                (*wanted).clone_into(&mut state.state);
            }
        }
        StateCache::load(snapshot)
    }

    /// The decision of `on_all_playing` for `music_pause` with the area slot `slot` on the
    /// satellite in `area` of `cache`.
    fn paused_all(slot: Option<&str>, area: Option<&str>, cache: &StateCache) -> Option<Decision> {
        let catalog = catalog();
        let mut intents = catalog.intents.iter();
        let intent = intents.find(|intent| intent.name == "music_pause");
        let slots = slot.map(|value| Slot {
            name: "area".to_owned(),
            value: value.to_owned(),
        });
        let prediction = Prediction {
            ranked: vec![("music_pause".to_owned(), 1.0)],
            slots: slots.into_iter().collect(),
        };
        let request = Request {
            transcript: String::new(),
            area: area.map(|area| AreaId(area.to_owned())),
            now: Timestamp::UNIX_EPOCH,
            address: None,
        };
        let intent = intent.expect("intents.toml has music_pause");
        on_all_playing(
            intent,
            &prediction,
            &request,
            cache,
            &filed(),
            &mut StdRng::seed_from_u64(1),
        )
    }

    /// The target of the pause of `decision`, which replies "Pausing the music.".
    fn paused_target(decision: Option<Decision>) -> Vec<String> {
        let decision = decision.expect("a decision");
        let text = "Pausing the music.";
        let replied = matches!(&decision, Decision::Reply { reply, .. } if reply.text == text);
        assert!(replied, "{decision:?}");
        let call = called(decision);
        let service = format!("{}.{}", call.domain, call.service);
        assert_eq!(service, "media_player.media_pause");
        call.target
    }

    /// True when `decision` replies from `nothing_playing` with no call.
    fn nothing(decision: Option<&Decision>) -> bool {
        matches!(decision, Some(Decision::Reply { reply, call: None }) if reply.pool == "nothing_playing")
    }

    /// AC-25.1-3.
    #[test]
    fn ac_25_1_3_no_slot_pauses_each_playing_speaker_of_the_house() {
        let cache = in_states(&FIELD);
        for area in [Some("living_room"), None] {
            let target = paused_target(paused_all(None, area, &cache));
            assert_eq!(target, [KITCHEN_SPEAKER, SPEAKER, DOWNSTAIRS], "{area:?}");
        }
    }

    /// AC-25.1-4.
    #[test]
    fn ac_25_1_4_an_area_slot_pauses_the_playing_speakers_of_the_area() {
        let cache = in_states(&FIELD);
        let living_room = |slot| paused_all(Some(slot), Some("living_room"), &cache);
        assert_eq!(paused_target(living_room("kitchen")), [KITCHEN_SPEAKER]);
        let office = living_room("office");
        assert!(nothing(office.as_ref()), "{office:?}");
        let house = paused_target(living_room("the whole house"));
        assert_eq!(house, [KITCHEN_SPEAKER, SPEAKER, DOWNSTAIRS]);
    }

    /// AC-25.1-5.
    #[test]
    fn ac_25_1_5_a_group_or_unknown_name_gives_none() {
        let cache = in_states(&FIELD);
        for slot in ["downstairs", "upstairs"] {
            let decision = paused_all(Some(slot), Some("living_room"), &cache);
            assert_eq!(decision, None, "{slot}");
        }
    }

    /// AC-25.1-6.
    #[test]
    fn ac_25_1_6_nothing_playing_replies_with_no_call() {
        let cache = in_states(&SILENT);
        for area in [Some("living_room"), None] {
            let decision = paused_all(None, area, &cache);
            assert!(nothing(decision.as_ref()), "{area:?}: {decision:?}");
        }
    }
}
