//! Entity selection for an intent and an area.

use serde_json::Value;
use vstd::prelude::*;

use crate::domain::catalog::Catalog;
use crate::domain::catalog::Filter;
use crate::domain::catalog::Intent;
use crate::domain::catalog::Target;
use crate::domain::intent;
use crate::domain::state::AreaId;
use crate::domain::state::Entity;
use crate::domain::state::EntityId;
use crate::domain::state_cache::StateCache;

/// The intents that a bare resume can resume. On equal times, the earlier name wins.
#[verus_verify]
#[expect(
    clippy::redundant_static_lifetimes,
    reason = "Verus makes a function of the constant, which needs the lifetime"
)]
pub const RESUMES: [&'static str; 2] = ["music_resume", "tv_resume"];

/// The entities that `intent` acts on in `area`: the `entity` template of the intent, the
/// matches of the house for `target = "house"`, the matches in `area`, the match in `area` with
/// the lowest entity ID, or the only match of the house.
#[verus_spec(selected =>
    ensures
        !fixed(*intent) ==> forall|position: int| 0 <= position < selected@.len()
            ==> #[trigger] picked(*intent, *cache, selected@[position]),
        intent.target is House ==> housed(*intent, *cache, selected@),
        intent.target is Entities && any_local(*intent, *cache, *area) ==> (forall|position: int|
            0 <= position < selected@.len()
                ==> #[trigger] picked_local(*intent, *cache, *area, selected@[position]))
            && forall|index: int| 0 <= index < cache.entities@.len()
                && local_match(*intent, *cache, *area, #[trigger] cache.entities@[index])
                ==> selected@.contains(cache.entities@[index].entity_id),
        !fixed(*intent) && !(intent.target is House) && !any_local(*intent, *cache, *area)
            ==> selected@.len() <= 1
            && (selected@.len() == 1 <==> count(*intent, *cache, cache.entities@.len() as int) == 1),
        intent.target is Entity && intent.entity is None && any_local(*intent, *cache, *area)
            ==> selected@.len() == 1 && lowest_local(*intent, *cache, *area, selected@[0]),
)]
#[must_use]
pub fn select(intent: &Intent, area: &AreaId, cache: &StateCache) -> Vec<EntityId> {
    let mut selected = Vec::new();
    if let (Target::Entity, Some(entity)) = (intent.target, &intent.entity) {
        selected.push(EntityId(entity.clone()));
        return selected;
    }
    if let Target::House = intent.target {
        return house_matches(intent, cache);
    }
    let local = local_matches(intent, area, cache);
    if local.is_empty() {
        let house = house_matches(intent, cache);
        return if house.len() == 1 { house } else { selected };
    }
    if let Target::Entities = intent.target {
        return local;
    }
    selected.push(lowest(&local));
    selected
}

/// The target of `intent` when the hot cache puts it in `area`: the `entity` of `intent`, else the
/// first ID of `select`.
#[verus_spec(target =>
    ensures
        target matches Some(id) ==> located(*cache, id, *area),
        forall|id: EntityId| aimed(*intent, *cache, *area, id) && #[trigger] placed_in(*cache, id, *area)
            ==> (target matches Some(found) && found.0@ == id.0@),
)]
#[must_use]
pub fn resume_target(intent: &Intent, area: &AreaId, cache: &StateCache) -> Option<EntityId> {
    let target = if let Some(entity) = &intent.entity {
        EntityId(entity.clone())
    } else {
        let selected = select(intent, area, cache);
        proof! {
            lemma_aimed(*intent, *cache, *area, selected@);
        }
        if selected.is_empty() {
            return None;
        }
        EntityId(selected[0].0.clone())
    };
    match cache.area_of_entity(target.0.as_str()) {
        Some(place) if place.0.as_str() == area.0.as_str() => Some(target),
        _ => None,
    }
}

/// The position of `intent` in `RESUMES`, its `resume_target` in `area` and the `last_updated` of
/// the target in nanoseconds, when the target is `paused`.
#[verus_spec(found =>
    ensures
        found matches Some((position, id, time)) ==> ranked(intent.name@, position as int)
            && located(*cache, id, *area) && paused(*cache, id) && updated(*cache, id) == time,
        forall|position: int, id: EntityId| #[trigger] ranked(intent.name@, position) && aimed(*intent, *cache, *area, id)
            && #[trigger] placed_in(*cache, id, *area) && paused(*cache, id)
            ==> (found matches Some((found, _, time)) && found == position && time == updated(*cache, id)),
)]
fn pause_of(intent: &Intent, area: &AreaId, cache: &StateCache) -> Option<(usize, EntityId, i128)> {
    let position = rank(intent.name.as_str())?;
    let target = resume_target(intent, area, cache)?;
    match cache.states.get(target.0.as_str()) {
        Some(state) if state.state.as_str() == "paused" => {
            Some((position, target, state.last_updated.as_nanosecond()))
        }
        _ => None,
    }
}

/// The first position of `name` in `RESUMES`.
#[verus_spec(found =>
    ensures
        found matches Some(position) ==> ranked(name@, position as int),
        found is None ==> forall|position: int| !#[trigger] ranked(name@, position),
)]
fn rank(name: &str) -> Option<usize> {
    let mut position = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            position <= RESUMES@.len(),
            forall|earlier: int| 0 <= earlier < position ==> #[trigger] RESUMES@[earlier]@ != name@,
        decreases RESUMES@.len() - position,
    ))]
    while position < RESUMES.len() {
        if RESUMES[position] == name {
            return Some(position);
        }
        position += 1;
    }
    None
}

/// The name of the intent of `catalog` in `RESUMES` whose `resume_target` in `area` is `paused` with
/// the latest `last_updated`, the earlier name of `RESUMES` on equal times.
#[verus_spec(found =>
    ensures
        found matches Some(name) ==> exists|best: Option<(usize, usize, EntityId, i128)>|
            #[trigger] leads(*catalog, *cache, *area, catalog.intents@.len() as int, best)
            && (best matches Some((chosen, _, _, _)) && catalog.intents@[chosen as int].name@ == name@),
        found is None ==> forall|index: int, position: int, id: EntityId|
            !#[trigger] rival(*catalog, *cache, *area, index, position, id),
)]
#[must_use]
pub fn resumed(catalog: &Catalog, area: &AreaId, cache: &StateCache) -> Option<String> {
    let mut best: Option<(usize, usize, EntityId, i128)> = None;
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            leads(*catalog, *cache, *area, index as int, best),
        decreases catalog.intents@.len() - index,
    ))]
    while index < catalog.intents.len() {
        if let Some((position, target, time)) = pause_of(&catalog.intents[index], area, cache) {
            let kept = matches!(&best, Some((_, kept, _, latest)) if *latest > time || (*latest == time && *kept <= position));
            if !kept {
                best = Some((index, position, target, time));
            }
        }
        index += 1;
    }
    let (chosen, _, _, _) = best?;
    Some(catalog.intents[chosen].name.clone())
}

/// The candidate of `intent` that plays: one in `area` first, then the latest `last_updated`,
/// then the lowest entity ID.
#[verus_spec(found =>
    ensures
        found matches Some(id) ==> foremost(*intent, *cache, crate::domain::state_cache::owned(area), id),
        found is None ==> forall|index: int| !#[trigger] live(*intent, *cache, index),
)]
#[must_use]
pub fn playing_player(
    intent: &Intent,
    area: Option<&AreaId>,
    cache: &StateCache,
) -> Option<EntityId> {
    let mut best = None;
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.entities@.len(),
            heads(*intent, *cache, crate::domain::state_cache::owned(area), index as int, best),
        decreases cache.entities@.len() - index,
    ))]
    while index < cache.entities.len() {
        if let Some(rival) = standing(intent, area, cache, index) {
            let wins = !matches!(best, Some(kept) if !is_ahead(cache, rival, kept));
            if wins {
                proof! {
                    lemma_overtakes(*intent, *cache, crate::domain::state_cache::owned(area), index as int, best);
                }
                best = Some(rival);
            }
        }
        index += 1;
    }
    let (chosen, _, _) = best?;
    Some(EntityId(cache.entities[chosen].entity_id.0.clone()))
}

/// The candidates of `intent` that play, in the order of the entities of `cache`. With an `area`,
/// only the candidates that `area_of_entity` puts in it.
#[verus_spec(found =>
    ensures
        texts_of(found@) == playing_ids(*intent, *cache, crate::domain::state_cache::owned(area), cache.entities@.len() as int),
)]
#[must_use]
pub fn playing_players(
    intent: &Intent,
    area: Option<&AreaId>,
    cache: &StateCache,
) -> Vec<EntityId> {
    let mut found = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.entities@.len(),
            texts_of(found@) == playing_ids(*intent, *cache, crate::domain::state_cache::owned(area), index as int),
        decreases cache.entities@.len() - index,
    ))]
    while index < cache.entities.len() {
        match standing(intent, area, cache, index) {
            Some((_, here, _)) if here || area.is_none() => {
                found.push(EntityId(cache.entities[index].entity_id.0.clone()));
            }
            Some(_) | None => {}
        }
        proof! {
            assert(texts_of(found@) =~= playing_ids(*intent, *cache, crate::domain::state_cache::owned(area), index + 1));
        }
        index += 1;
    }
    found
}

/// The index, the place in `area` and the `last_updated` of the entity at `index` when `live`.
#[verus_spec(found =>
    requires
        index < cache.entities@.len(),
    ensures
        match found {
            Some((at, here, time)) => at == index && live(*intent, *cache, index as int)
                && here == homed(*cache, crate::domain::state_cache::owned(area), cache.entities@[index as int].entity_id)
                && time == updated(*cache, cache.entities@[index as int].entity_id),
            None => !live(*intent, *cache, index as int),
        },
)]
fn standing(
    intent: &Intent,
    area: Option<&AreaId>,
    cache: &StateCache,
    index: usize,
) -> Option<(usize, bool, i128)> {
    let entity = &cache.entities[index];
    let id = entity.entity_id.0.as_str();
    if !is_candidate(intent, cache, entity) {
        return None;
    }
    let time = match cache.states.get(id) {
        Some(state) if state.state.as_str() == "playing" => state.last_updated.as_nanosecond(),
        _ => return None,
    };
    proof! {
        lemma_first(cache.entities@, id@, index as int);
    }
    let here = match (area, cache.area_of_entity(id)) {
        (Some(area), Some(found)) => found.0.as_str() == area.0.as_str(),
        _ => false,
    };
    Some((index, here, time))
}

/// True when the entity of the standing `rival` is `ahead` of the entity of the standing `kept`.
#[verus_spec(found =>
    requires
        rival.0 < cache.entities@.len(),
        kept.0 < cache.entities@.len(),
    ensures
        found == ((rival.1 && !kept.1) || (rival.1 == kept.1 && rival.2 > kept.2)
            || (rival.1 == kept.1 && rival.2 == kept.2
                && lower(cache.entities@[rival.0 as int].entity_id.0, cache.entities@[kept.0 as int].entity_id.0))),
)]
fn is_ahead(cache: &StateCache, rival: (usize, bool, i128), kept: (usize, bool, i128)) -> bool {
    let ((at, here, time), (held, there, latest)) = (rival, kept);
    if here != there {
        return here;
    }
    proof! {
        lemma_string_order();
    }
    time > latest
        || (time == latest && cache.entities[at].entity_id.0 < cache.entities[held].entity_id.0)
}

/// The candidate of `intent` that is a group player of `text`, with the lowest entity ID.
#[verus_spec(found =>
    ensures
        match found {
            Some(id) => leading(*intent, *cache, text@, id),
            None => forall|index: int| 0 <= index < cache.entities@.len()
                ==> !#[trigger] grouping(*intent, *cache, text@, cache.entities@[index]),
        },
)]
#[must_use]
pub fn group(intent: &Intent, text: &str, cache: &StateCache) -> Option<EntityId> {
    let wanted = intent::normalize(text);
    let mut groups = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.entities@.len(),
            wanted@ == intent::normalized(text@),
            forall|position: int| 0 <= position < groups@.len()
                ==> #[trigger] grouped_id(*intent, *cache, text@, groups@[position]),
            forall|earlier: int| 0 <= earlier < index
                && grouping(*intent, *cache, text@, #[trigger] cache.entities@[earlier])
                ==> groups@.contains(cache.entities@[earlier].entity_id),
        decreases cache.entities@.len() - index,
    ))]
    while index < cache.entities.len() {
        let entity = &cache.entities[index];
        if is_candidate(intent, cache, entity) && is_group(cache, entity, wanted.as_str()) {
            groups.push(EntityId(entity.entity_id.0.clone()));
        }
        index += 1;
    }
    if groups.is_empty() {
        return None;
    }
    Some(lowest(&groups))
}

/// The target of a control on the group player `group`: `group` when it plays, else its members
/// that play, in the order of `group_members`, else `group`.
#[verus_spec(target =>
    ensures
        texts_of(target@) == control_target(*cache, group.0@),
)]
#[must_use]
pub fn played(group: &EntityId, cache: &StateCache) -> Vec<EntityId> {
    let members = match cache.states.get(group.0.as_str()) {
        Some(state) if !is_playing(cache, group.0.as_str()) => {
            match state.attributes.get("group_members") {
                Some(members) => members.as_array(),
                None => None,
            }
        }
        _ => None,
    };
    let mut target = match members {
        Some(members) => playing(members, cache),
        None => Vec::new(),
    };
    if target.is_empty() {
        target.push(EntityId(group.0.clone()));
    }
    target
}

/// The members of `members` whose state is `playing`, in order.
#[verus_spec(found =>
    ensures
        texts_of(found@) == playing_members(*cache, members@),
)]
fn playing(members: &[Value], cache: &StateCache) -> Vec<EntityId> {
    let mut found = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= members@.len(),
            texts_of(found@) == playing_members(*cache, members@.take(index as int)),
        decreases members@.len() - index,
    ))]
    while index < members.len() {
        proof! {
            assert(members@.take(index + 1).drop_last() =~= members@.take(index as int));
            assert(members@.take(index + 1).last() == members@[index as int]);
        }
        match members[index].as_str() {
            Some(id) if is_playing(cache, id) => found.push(EntityId(id.to_owned())),
            Some(_) | None => {}
        }
        proof! {
            assert(texts_of(found@) =~= playing_members(*cache, members@.take(index + 1)));
        }
        index += 1;
    }
    proof! {
        assert(members@.take(index as int) =~= members@);
    }
    found
}

/// True when the state of the entity `id` is `playing`.
#[verus_spec(found =>
    ensures
        found == plays(*cache, id@),
)]
fn is_playing(cache: &StateCache, id: &str) -> bool {
    matches!(cache.states.get(id), Some(state) if state.state.as_str() == "playing")
}

/// True when `entity` is a group player with members and the name `wanted`, as `group_of` states.
#[verus_spec(found =>
    ensures
        found == group_of(*cache, *entity, wanted@),
)]
fn is_group(cache: &StateCache, entity: &Entity, wanted: &str) -> bool {
    let Some(state) = cache.states.get(entity.entity_id.0.as_str()) else {
        return false;
    };
    let kind = match state.attributes.get("mass_player_type") {
        Some(kind) => kind.as_str(),
        None => None,
    };
    let members = match state.attributes.get("group_members") {
        Some(members) => members.as_array(),
        None => None,
    };
    let name = intent::normalize(entity.name.as_str());
    let mut longer = wanted.to_owned();
    longer.push_str(" speakers");
    matches!(kind, Some(kind) if kind == "group")
        && matches!(members, Some(members) if !members.is_empty())
        && (name.as_str() == wanted || name == longer)
}

/// The IDs of the entities in `area` that fit a filter of `intent`, are not excluded and are not
/// skipped.
#[verus_spec(local =>
    ensures
        forall|position: int| 0 <= position < local@.len()
            ==> picked(*intent, *cache, #[trigger] local@[position])
                && picked_local(*intent, *cache, *area, local@[position]),
        forall|index: int| 0 <= index < cache.entities@.len()
            && local_match(*intent, *cache, *area, #[trigger] cache.entities@[index])
            ==> local@.contains(cache.entities@[index].entity_id),
        local@.len() > 0 ==> any_local(*intent, *cache, *area),
)]
fn local_matches(intent: &Intent, area: &AreaId, cache: &StateCache) -> Vec<EntityId> {
    let mut local = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.entities@.len(),
            forall|position: int| 0 <= position < local@.len()
                ==> picked(*intent, *cache, #[trigger] local@[position])
                    && picked_local(*intent, *cache, *area, local@[position]),
            forall|earlier: int| 0 <= earlier < index
                && local_match(*intent, *cache, *area, #[trigger] cache.entities@[earlier])
                ==> local@.contains(cache.entities@[earlier].entity_id),
            local@.len() > 0 ==> any_local(*intent, *cache, *area),
        decreases cache.entities@.len() - index,
    ))]
    while index < cache.entities.len() {
        let entity = &cache.entities[index];
        if is_local(intent, area, cache, entity) {
            local.push(EntityId(entity.entity_id.0.clone()));
        }
        index += 1;
    }
    local
}

/// The IDs of the entities of the house that fit a filter of `intent`, are not excluded and are
/// not skipped.
#[verus_spec(house =>
    ensures
        house@.len() == count(*intent, *cache, cache.entities@.len() as int),
        housed(*intent, *cache, house@),
)]
fn house_matches(intent: &Intent, cache: &StateCache) -> Vec<EntityId> {
    let mut house = Vec::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.entities@.len(),
            house@.len() == count(*intent, *cache, index as int),
            forall|position: int| 0 <= position < house@.len()
                ==> #[trigger] picked(*intent, *cache, house@[position]),
            forall|earlier: int| 0 <= earlier < index
                && candidate(*intent, *cache, #[trigger] cache.entities@[earlier])
                ==> house@.contains(cache.entities@[earlier].entity_id),
        decreases cache.entities@.len() - index,
    ))]
    while index < cache.entities.len() {
        let entity = &cache.entities[index];
        if is_candidate(intent, cache, entity) {
            house.push(EntityId(entity.entity_id.0.clone()));
        }
        index += 1;
    }
    house
}

/// True when `entity` is in `area`, fits a filter of `intent`, is not excluded and is not skipped.
#[verus_spec(found =>
    ensures
        found == local_match(*intent, *cache, *area, *entity),
)]
fn is_local(intent: &Intent, area: &AreaId, cache: &StateCache, entity: &Entity) -> bool {
    is_candidate(intent, cache, entity)
        && matches!(cache.entity_area(entity), Some(found) if found.0.as_str() == area.0.as_str())
}

/// True when `entity` fits a filter of `intent`, is not excluded and is not skipped.
#[verus_spec(found =>
    ensures
        found == candidate(*intent, *cache, *entity),
)]
fn is_candidate(intent: &Intent, cache: &StateCache, entity: &Entity) -> bool {
    is_filtered(cache, &intent.select, entity)
        && !is_listed(&intent.exclude, entity.entity_id.0.as_str())
        && !is_skipped(cache, entity)
}

/// The lowest entity ID of `ids`.
#[verus_spec(lowest =>
    requires
        ids@.len() > 0,
    ensures
        ids@.contains(lowest),
        forall|id: EntityId| #[trigger] ids@.contains(id) ==> !lower(id.0, lowest.0),
)]
fn lowest(ids: &[EntityId]) -> EntityId {
    let mut best = 0;
    let mut position = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            best < ids@.len(),
            position <= ids@.len(),
            forall|earlier: int| 0 <= earlier < position
                ==> !lower(#[trigger] ids@[earlier].0, ids@[best as int].0),
        decreases ids@.len() - position,
    ))]
    while position < ids.len() {
        proof! {
            lemma_string_order();
        }
        if ids[position].0 < ids[best].0 {
            proof! {
                assert(lower(ids@[position as int].0, ids@[best as int].0));
            }
            best = position;
        }
        position += 1;
    }
    EntityId(ids[best].0.clone())
}

/// True when `entity` has an entity category, is hidden or disabled, or is on a satellite device
/// and is not a media player.
#[verus_spec(found =>
    ensures
        found == skipped(*cache, *entity),
)]
#[must_use]
pub fn is_skipped(cache: &StateCache, entity: &Entity) -> bool {
    entity.entity_category.is_some()
        || entity.hidden_by.is_some()
        || entity.disabled_by.is_some()
        || (!StateCache::in_domain(entity.entity_id.0.as_str(), "media_player")
            && matches!(&entity.device_id, Some(device) if is_satellite(cache, device.as_str())))
}

/// True when the device `device` has an `assist_satellite` entity.
#[verus_spec(found =>
    ensures
        found == satellite(*cache, device@),
)]
#[must_use]
pub fn is_satellite(cache: &StateCache, device: &str) -> bool {
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= cache.entities@.len(),
            forall|earlier: int| 0 <= earlier < index
                ==> !satellite_of(#[trigger] cache.entities@[earlier], device@),
        decreases cache.entities@.len() - index,
    ))]
    while index < cache.entities.len() {
        let entity = &cache.entities[index];
        if StateCache::in_domain(entity.entity_id.0.as_str(), "assist_satellite")
            && matches!(&entity.device_id, Some(id) if id.as_str() == device)
        {
            return true;
        }
        index += 1;
    }
    false
}

/// True when `text` is in `items`.
#[verus_spec(found =>
    ensures
        found == listed(items@, text@),
)]
#[must_use]
pub fn is_listed(items: &[String], text: &str) -> bool {
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= items@.len(),
            forall|earlier: int| 0 <= earlier < index ==> #[trigger] items@[earlier]@ != text@,
        decreases items@.len() - index,
    ))]
    while index < items.len() {
        if items[index].as_str() == text {
            return true;
        }
        index += 1;
    }
    false
}

/// True when `entity` fits a filter of `filters`.
#[verus_spec(found =>
    ensures
        found == filtered(*cache, filters@, *entity),
)]
fn is_filtered(cache: &StateCache, filters: &[Filter], entity: &Entity) -> bool {
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= filters@.len(),
            forall|earlier: int| 0 <= earlier < index
                ==> !fits(*cache, #[trigger] filters@[earlier], *entity),
        decreases filters@.len() - index,
    ))]
    while index < filters.len() {
        if fits_filter(cache, &filters[index], entity) {
            return true;
        }
        index += 1;
    }
    false
}

/// True when `entity` has the domain, the device class and the name words of `filter`.
#[verus_spec(found =>
    ensures
        found == fits(*cache, *filter, *entity),
)]
fn fits_filter(cache: &StateCache, filter: &Filter, entity: &Entity) -> bool {
    let id = entity.entity_id.0.as_str();
    StateCache::in_domain(id, filter.domain.as_str())
        && match &filter.device_class {
            Some(class) => cache.device_class(id) == Some(class.as_str()),
            None => true,
        }
        && match &filter.name {
            Some(name) => is_named(entity, name.as_str()),
            None => true,
        }
}

/// True when each word of `name` is a word of the normalized name or of a normalized alias of
/// `entity`.
#[verus_spec(found =>
    ensures
        found == named(*entity, name@),
)]
fn is_named(entity: &Entity, name: &str) -> bool {
    let wanted = words(&intent::normalize(name));
    if has_words(&words(&intent::normalize(entity.name.as_str())), &wanted) {
        return true;
    }
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= entity.aliases@.len(),
            views(wanted@) == split(intent::normalized(name@)),
            !names(entity.name@, name@),
            forall|earlier: int| 0 <= earlier < index
                ==> !names(#[trigger] entity.aliases@[earlier]@, name@),
        decreases entity.aliases@.len() - index,
    ))]
    while index < entity.aliases.len() {
        let alias = intent::normalize(entity.aliases[index].as_str());
        if has_words(&words(&alias), &wanted) {
            return true;
        }
        index += 1;
    }
    false
}

/// True when each of `wanted` is in `words`.
#[verus_spec(found =>
    ensures
        found == has_all(views(words@), views(wanted@)),
)]
#[must_use]
pub fn has_words(words: &[String], wanted: &[String]) -> bool {
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= wanted@.len(),
            forall|earlier: int| 0 <= earlier < index
                ==> views(words@).contains(#[trigger] views(wanted@)[earlier]),
        decreases wanted@.len() - index,
    ))]
    while index < wanted.len() {
        proof! {
            lemma_listed(words@, wanted@[index as int]@);
            assert(views(wanted@)[index as int] == wanted@[index as int]@);
        }
        if !is_listed(words, wanted[index].as_str()) {
            return false;
        }
        index += 1;
    }
    true
}

/// The parts of `text` between spaces.
#[verus_spec(words =>
    ensures
        views(words@) == split(text@),
)]
#[must_use]
pub fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut index = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            index <= chars@.len(),
            chars@ == text@,
            views(words@).push(word@) == split(text@.take(index as int)),
        decreases chars@.len() - index,
    ))]
    while index < chars.len() {
        proof! {
            lemma_words(text@, index as int, words@, word);
        }
        if chars[index] == ' ' {
            words.push(word);
            word = String::new();
        } else {
            word.push(chars[index]);
        }
        index += 1;
    }
    proof! {
        lemma_words(text@, index as int, words@, word);
    }
    words.push(word);
    words
}

verus! {

broadcast use {
    vstd::seq_lib::lemma_seq_contains_after_push,
    crate::domain::contracts::axiom_arc_str_obeys_cmp,
    crate::domain::contracts::axiom_arc_str_borrow,
    crate::domain::contracts::axiom_arc_str_contains_borrowed_key,
    crate::domain::contracts::axiom_arc_str_maps_borrowed_key,
};

/// True when `entity` has the domain, the device class and the name words of `filter`.
pub open spec fn fits(cache: StateCache, filter: Filter, entity: Entity) -> bool {
    &&& crate::domain::state_cache::in_domain(entity.entity_id.0@, filter.domain@)
    &&& filter.device_class matches Some(class)
        ==> crate::domain::state_cache::device_class(cache, entity.entity_id.0@) == Some(class@)
    &&& filter.name matches Some(name) ==> named(entity, name@)
}

/// The texts of `items`.
pub open spec fn views(items: Seq<String>) -> Seq<Seq<char>> {
    items.map_values(|item: String| item@)
}

/// The parts of `text` between spaces.
pub open spec fn split(text: Seq<char>) -> Seq<Seq<char>>
    decreases text.len(),
{
    if text.len() == 0 {
        seq![Seq::empty()]
    } else {
        let before = split(text.drop_last());
        if text.last() == ' ' {
            before.push(Seq::empty())
        } else {
            before.update(before.len() - 1, before.last().push(text.last()))
        }
    }
}

/// True when each of `wanted` is in `words`.
pub open spec fn has_all(words: Seq<Seq<char>>, wanted: Seq<Seq<char>>) -> bool {
    forall|index: int| 0 <= index < wanted.len() ==> words.contains(#[trigger] wanted[index])
}

/// True when each word of the normalized `name` is a word of the normalized `text`.
pub open spec fn names(text: Seq<char>, name: Seq<char>) -> bool {
    has_all(split(intent::normalized(text)), split(intent::normalized(name)))
}

/// True when each word of the normalized `name` is a word of one normalized alias of `entity`.
pub open spec fn aliased(entity: Entity, name: Seq<char>) -> bool {
    exists|index: int| 0 <= index < entity.aliases@.len() && names(#[trigger] entity.aliases@[index]@, name)
}

/// True when each word of the normalized `name` is a word of the normalized name or of one
/// normalized alias of `entity`.
pub open spec fn named(entity: Entity, name: Seq<char>) -> bool {
    names(entity.name@, name) || aliased(entity, name)
}

/// The facts about `text` and `words` that the loop of `words` needs at `index`.
proof fn lemma_words(text: Seq<char>, index: int, words: Seq<String>, word: String)
    requires
        0 <= index <= text.len(),
    ensures
        views(words.push(word)) == views(words).push(word@),
        index < text.len() ==> text.take(index + 1).drop_last() == text.take(index),
        index == text.len() ==> text.take(index) == text,
{
    assert(views(words.push(word)) =~= views(words).push(word@));
    assert(text.take(text.len() as int) =~= text);
    if index < text.len() {
        assert(text.take(index + 1).drop_last() =~= text.take(index));
    }
}

/// `listed` is `contains` on the texts of `items`.
proof fn lemma_listed(items: Seq<String>, text: Seq<char>)
    ensures
        listed(items, text) == views(items).contains(text),
{
    if listed(items, text) {
        let index = choose|index: int| 0 <= index < items.len() && #[trigger] items[index]@ == text;
        assert(views(items)[index] == text);
    }
}

/// True when `entity` fits a filter of `filters`.
pub open spec fn filtered(cache: StateCache, filters: Seq<Filter>, entity: Entity) -> bool {
    exists|index: int| 0 <= index < filters.len() && fits(cache, #[trigger] filters[index], entity)
}

/// True when `text` is in `items`.
pub open spec fn listed(items: Seq<String>, text: Seq<char>) -> bool {
    exists|index: int| 0 <= index < items.len() && #[trigger] items[index]@ == text
}

/// True when `entity` is an `assist_satellite` entity of the device `device`.
pub open spec fn satellite_of(entity: Entity, device: Seq<char>) -> bool {
    &&& crate::domain::state_cache::in_domain(entity.entity_id.0@, "assist_satellite"@)
    &&& entity.device_id matches Some(id) && id@ == device
}

/// True when the device `device` has an `assist_satellite` entity in `cache`.
pub open spec fn satellite(cache: StateCache, device: Seq<char>) -> bool {
    exists|index: int| 0 <= index < cache.entities@.len()
        && satellite_of(#[trigger] cache.entities@[index], device)
}

/// True when `entity` has an entity category, is hidden or disabled, or is on a satellite device
/// and is not a media player.
pub open spec fn skipped(cache: StateCache, entity: Entity) -> bool {
    ||| entity.entity_category is Some
    ||| entity.hidden_by is Some
    ||| entity.disabled_by is Some
    ||| !crate::domain::state_cache::in_domain(entity.entity_id.0@, "media_player"@)
        && (entity.device_id matches Some(device) && satellite(cache, device@))
}

/// True when `entity` is not excluded by `intent`, is not skipped and is in `area`.
pub open spec fn kept(intent: Intent, cache: StateCache, area: AreaId, entity: Entity) -> bool {
    &&& !listed(intent.exclude@, entity.entity_id.0@)
    &&& !skipped(cache, entity)
    &&& crate::domain::state_cache::entity_area(cache, entity) matches Some(found) && found.0@ == area.0@
}

/// True when `entity` fits a filter of `intent`, is not excluded and is not skipped.
pub open spec fn candidate(intent: Intent, cache: StateCache, entity: Entity) -> bool {
    &&& filtered(cache, intent.select@, entity)
    &&& !listed(intent.exclude@, entity.entity_id.0@)
    &&& !skipped(cache, entity)
}

/// True when `entity` is a candidate of `intent` in `area`.
pub open spec fn local_match(intent: Intent, cache: StateCache, area: AreaId, entity: Entity) -> bool {
    filtered(cache, intent.select@, entity) && kept(intent, cache, area, entity)
}

/// True when `intent` names its one entity with a template instead of filters.
pub open spec fn fixed(intent: Intent) -> bool {
    intent.target is Entity && intent.entity is Some
}

/// The number of candidates of `intent` among the first `prefix` entities of `cache`.
pub open spec fn count(intent: Intent, cache: StateCache, prefix: int) -> int
    decreases prefix,
{
    if prefix <= 0 {
        0
    } else {
        count(intent, cache, prefix - 1)
            + if candidate(intent, cache, cache.entities@[prefix - 1]) { 1int } else { 0int }
    }
}

/// True when `left` is before `right` in the order of `String`.
pub open spec fn lower(left: String, right: String) -> bool {
    vstd::std_specs::cmp::PartialOrdSpec::partial_cmp_spec(&left, &right)
        == Some(std::cmp::Ordering::Less)
}

/// The only ID that `select` gives for an intent with no `entity` is each ID that it `aimed` at.
proof fn lemma_aimed(intent: Intent, cache: StateCache, area: AreaId, selected: Seq<EntityId>)
    requires
        intent.entity is None,
        intent.target is Entity && any_local(intent, cache, area)
            ==> selected.len() == 1 && lowest_local(intent, cache, area, selected[0]),
    ensures
        forall|id: EntityId| #[trigger] aimed(intent, cache, area, id)
            ==> selected.len() == 1 && selected[0].0@ == id.0@,
{
    assert forall|id: EntityId| #[trigger] aimed(intent, cache, area, id)
        implies selected.len() == 1 && selected[0].0@ == id.0@ by {
        let index = choose|index: int| 0 <= index < cache.entities@.len()
            && #[trigger] cache.entities@[index].entity_id == id
            && local_match(intent, cache, area, cache.entities@[index]);
        assert(any_local(intent, cache, area));
        let other = choose|other: int| 0 <= other < cache.entities@.len()
            && #[trigger] cache.entities@[other].entity_id == selected[0]
            && local_match(intent, cache, area, cache.entities@[other]);
        assert(!lower(cache.entities@[index].entity_id.0, selected[0].0));
        assert(!lower(cache.entities@[other].entity_id.0, id.0));
        lemma_string_order();
    }
}

/// `String` comparisons give its order, which is irreflexive, transitive and total.
proof fn lemma_string_order()
    ensures
        <String as vstd::std_specs::cmp::PartialOrdSpec>::obeys_partial_cmp_spec(),
        forall|text: String| !#[trigger] lower(text, text),
        forall|first: String, second: String, third: String|
            #[trigger] lower(first, second) && #[trigger] lower(second, third) ==> lower(first, third),
        forall|first: String, second: String| !#[trigger] lower(first, second) && !#[trigger] lower(second, first)
            ==> first@ == second@,
{
    broadcast use crate::domain::contracts::axiom_string_obeys_cmp;
    broadcast use crate::domain::contracts::axiom_string_eq;
    reveal(vstd::laws_cmp::obeys_cmp_ord);
    assert(vstd::laws_cmp::obeys_cmp::<String>());
    reveal(vstd::laws_cmp::obeys_cmp_partial_ord);
    reveal(vstd::laws_cmp::obeys_partial_cmp_spec_properties);
}

/// True when the state of `entity` names a Music Assistant group with one or more members, and
/// the normalized name of `entity` is `wanted` or `wanted` followed by " speakers".
pub open spec fn group_of(cache: StateCache, entity: Entity, wanted: Seq<char>) -> bool {
    let key = crate::domain::contracts::str_key(entity.entity_id.0@);
    let attributes = cache.states@[key].attributes;
    let name = intent::normalized(entity.name@);
    &&& cache.states@.contains_key(key)
    &&& crate::domain::contracts::attribute(attributes, "mass_player_type") matches Some(kind)
        && crate::domain::contracts::text(kind) == Some("group"@)
    &&& crate::domain::contracts::attribute(attributes, "group_members") matches Some(members)
        && crate::domain::contracts::array(members) matches Some(items) && items.len() > 0
    &&& name == wanted || name == wanted + " speakers"@
}

/// True when `entity` is a candidate of `intent` and a Music Assistant group player of `text`.
pub open spec fn grouping(intent: Intent, cache: StateCache, text: Seq<char>, entity: Entity) -> bool {
    candidate(intent, cache, entity) && group_of(cache, entity, intent::normalized(text))
}

/// True when `id` is the ID of an entity of `cache` that is `grouping`.
pub open spec fn grouped_id(intent: Intent, cache: StateCache, text: Seq<char>, id: EntityId) -> bool {
    exists|index: int| 0 <= index < cache.entities@.len()
        && #[trigger] cache.entities@[index].entity_id == id
        && grouping(intent, cache, text, cache.entities@[index])
}

/// True when `id` is the lowest ID of the entities of `cache` that are `grouping`.
pub open spec fn leading(intent: Intent, cache: StateCache, text: Seq<char>, id: EntityId) -> bool {
    &&& grouped_id(intent, cache, text, id)
    &&& forall|index: int| 0 <= index < cache.entities@.len()
        && grouping(intent, cache, text, #[trigger] cache.entities@[index])
        ==> !lower(cache.entities@[index].entity_id.0, id.0)
}

/// The texts of `ids`.
pub open spec fn texts_of(ids: Seq<EntityId>) -> Seq<Seq<char>> {
    ids.map_values(|id: EntityId| id.0@)
}

/// True when the state of the entity `id` is `playing` in `cache`.
pub open spec fn plays(cache: StateCache, id: Seq<char>) -> bool {
    let key = crate::domain::contracts::str_key(id);
    cache.states@.contains_key(key) && cache.states@[key].state@ == "playing"@
}

/// The items of the `group_members` list of the state of `group` in `cache`.
pub open spec fn members_of(cache: StateCache, group: Seq<char>) -> Seq<Value> {
    let key = crate::domain::contracts::str_key(group);
    let members = crate::domain::contracts::attribute(cache.states@[key].attributes, "group_members");
    match members {
        Some(members) if cache.states@.contains_key(key) => match crate::domain::contracts::array(members) {
            Some(items) => items,
            None => Seq::empty(),
        },
        _ => Seq::empty(),
    }
}

/// The JSON strings of `members` that name an entity that plays in `cache`, in order.
pub open spec fn playing_members(cache: StateCache, members: Seq<Value>) -> Seq<Seq<char>>
    decreases members.len(),
{
    if members.len() == 0 {
        Seq::empty()
    } else {
        let before = playing_members(cache, members.drop_last());
        match crate::domain::contracts::text(members.last()) {
            Some(id) => if plays(cache, id) { before.push(id) } else { before },
            None => before,
        }
    }
}

/// The texts of the target of a control on the group player `group`.
pub open spec fn control_target(cache: StateCache, group: Seq<char>) -> Seq<Seq<char>> {
    let playing = playing_members(cache, members_of(cache, group));
    if plays(cache, group) || playing.len() == 0 { seq![group] } else { playing }
}

/// True when an entity of `cache` is a candidate of `intent` in `area`.
pub open spec fn any_local(intent: Intent, cache: StateCache, area: AreaId) -> bool {
    exists|index: int| 0 <= index < cache.entities@.len()
        && local_match(intent, cache, area, #[trigger] cache.entities@[index])
}

/// True when `id` is the ID of a candidate of `intent`.
pub open spec fn picked(intent: Intent, cache: StateCache, id: EntityId) -> bool {
    exists|index: int| 0 <= index < cache.entities@.len()
        && #[trigger] cache.entities@[index].entity_id == id
        && candidate(intent, cache, cache.entities@[index])
}

/// True when `selected` has only candidates of `intent` and has each candidate of `cache`.
pub open spec fn housed(intent: Intent, cache: StateCache, selected: Seq<EntityId>) -> bool {
    &&& forall|position: int| 0 <= position < selected.len()
        ==> #[trigger] picked(intent, cache, selected[position])
    &&& forall|index: int| 0 <= index < cache.entities@.len()
        && candidate(intent, cache, #[trigger] cache.entities@[index])
        ==> selected.contains(cache.entities@[index].entity_id)
}

/// True when `id` is the ID of a candidate of `intent` in `area`.
pub open spec fn picked_local(intent: Intent, cache: StateCache, area: AreaId, id: EntityId) -> bool {
    exists|index: int| 0 <= index < cache.entities@.len()
        && #[trigger] cache.entities@[index].entity_id == id
        && local_match(intent, cache, area, cache.entities@[index])
}

/// True when the state of the entity `id` is `paused` in `cache`.
pub open spec fn paused(cache: StateCache, id: EntityId) -> bool {
    let key = crate::domain::contracts::str_key(id.0@);
    cache.states@.contains_key(key) && cache.states@[key].state@ == "paused"@
}

/// The `last_updated` of the state of the entity `id` in `cache`, in nanoseconds.
pub open spec fn updated(cache: StateCache, id: EntityId) -> i128 {
    crate::domain::contracts::nanosecond(cache.states@[crate::domain::contracts::str_key(id.0@)].last_updated)
}

/// True when `area_of_entity` gives `area` for `id`: the area of each first entity with the ID.
pub open spec fn located(cache: StateCache, id: EntityId, area: AreaId) -> bool {
    forall|index: int| #[trigger] crate::domain::state_cache::first(cache.entities@, id.0@, index)
        ==> (crate::domain::state_cache::entity_area(cache, cache.entities@[index]) matches Some(found) && found.0@ == area.0@)
}

/// True when `cache` has a first entity with the ID `id` and its area is `area`.
pub open spec fn placed_in(cache: StateCache, id: EntityId, area: AreaId) -> bool {
    exists|index: int| #[trigger] crate::domain::state_cache::first(cache.entities@, id.0@, index)
        && (crate::domain::state_cache::entity_area(cache, cache.entities@[index]) matches Some(found) && found.0@ == area.0@)
}

/// True when `id` is a candidate of `intent` in `area` and no candidate in `area` has a lower ID.
pub open spec fn lowest_local(intent: Intent, cache: StateCache, area: AreaId, id: EntityId) -> bool {
    &&& picked_local(intent, cache, area, id)
    &&& forall|index: int| 0 <= index < cache.entities@.len()
        && local_match(intent, cache, area, #[trigger] cache.entities@[index])
        ==> !lower(cache.entities@[index].entity_id.0, id.0)
}

/// True when `id` is the target of `intent` in `area`: the `entity` of `intent`, else the
/// `lowest_local` candidate of a `target = "entity"` intent.
pub open spec fn aimed(intent: Intent, cache: StateCache, area: AreaId, id: EntityId) -> bool {
    match intent.entity {
        Some(entity) => id.0@ == entity@,
        None => intent.target is Entity && lowest_local(intent, cache, area, id),
    }
}

/// True when `position` is the first position of `name` in `RESUMES`.
pub open spec fn ranked(name: Seq<char>, position: int) -> bool {
    &&& 0 <= position < RESUMES@.len() && RESUMES@[position]@ == name
    &&& forall|earlier: int| 0 <= earlier < position ==> #[trigger] RESUMES@[earlier]@ != name
}

/// True when the intent at `index` of `catalog` is at `position` in `RESUMES` and its target `id` is `paused`.
pub open spec fn rival(catalog: Catalog, cache: StateCache, area: AreaId, index: int, position: int, id: EntityId) -> bool {
    &&& 0 <= index < catalog.intents@.len() && ranked(catalog.intents@[index].name@, position)
    &&& aimed(catalog.intents@[index], cache, area, id) && placed_in(cache, id, area) && paused(cache, id)
}

/// True when `best` is a `paused` target in `area` of one of the first `count` intents of `catalog`,
/// at its position in `RESUMES`, and no `rival` among them is paused later, or at the same time
/// and earlier in `RESUMES`.
pub open spec fn leads(catalog: Catalog, cache: StateCache, area: AreaId, count: int, best: Option<(usize, usize, EntityId, i128)>) -> bool {
    &&& 0 <= count <= catalog.intents@.len()
    &&& best matches Some((chosen, position, id, time)) ==> chosen < count
        && ranked(catalog.intents@[chosen as int].name@, position as int)
        && located(cache, id, area) && paused(cache, id) && updated(cache, id) == time
    &&& forall|other: int, position: int, id: EntityId| other < count && #[trigger] rival(catalog, cache, area, other, position, id)
        ==> (best matches Some((_, kept, _, time))
            && (updated(cache, id) < time || (updated(cache, id) == time && position >= kept)))
}

/// True when the entity at `index` of `cache` is a candidate of `intent` whose state is `playing`.
pub open spec fn live(intent: Intent, cache: StateCache, index: int) -> bool {
    &&& 0 <= index < cache.entities@.len()
    &&& candidate(intent, cache, cache.entities@[index])
    &&& plays(cache, cache.entities@[index].entity_id.0@)
}

/// True when `area` is `Some` and `area_of_entity` puts `id` in it.
pub open spec fn homed(cache: StateCache, area: Option<AreaId>, id: EntityId) -> bool {
    area matches Some(area) && placed_in(cache, id, area)
}

/// The IDs of the first `count` entities of `cache` that are `live` for `intent` and, with an
/// `area`, `homed` in it, in order.
pub open spec fn playing_ids(intent: Intent, cache: StateCache, area: Option<AreaId>, count: int) -> Seq<Seq<char>>
    decreases count,
{
    if count <= 0 {
        Seq::empty()
    } else {
        let before = playing_ids(intent, cache, area, count - 1);
        let id = cache.entities@[count - 1].entity_id;
        if live(intent, cache, count - 1) && (area is None || homed(cache, area, id)) { before.push(id.0@) } else { before }
    }
}

/// True when the player `first` is ahead of the player `second`: in `area` when `second` is not,
/// else with a later `last_updated`, else with an equal one and a lower entity ID.
pub open spec fn ahead(cache: StateCache, area: Option<AreaId>, first: EntityId, second: EntityId) -> bool {
    let (here, there) = (homed(cache, area, first), homed(cache, area, second));
    ||| here && !there
    ||| here == there && updated(cache, first) > updated(cache, second)
    ||| here == there && updated(cache, first) == updated(cache, second) && lower(first.0, second.0)
}

/// True when `id` is the ID of a `live` entity that no `live` entity is ahead of.
pub open spec fn foremost(intent: Intent, cache: StateCache, area: Option<AreaId>, id: EntityId) -> bool {
    &&& exists|index: int| #[trigger] live(intent, cache, index) && cache.entities@[index].entity_id == id
    &&& forall|other: int| #[trigger] live(intent, cache, other)
        ==> !ahead(cache, area, cache.entities@[other].entity_id, id)
}

/// True when `best` is the index, the place and the `last_updated` of a `live` entity before
/// `count` that none before `count` is ahead of, or `None` when none before `count` is `live`.
pub open spec fn heads(intent: Intent, cache: StateCache, area: Option<AreaId>, count: int, best: Option<(usize, bool, i128)>) -> bool {
    match best {
        Some((chosen, here, time)) => {
            let id = cache.entities@[chosen as int].entity_id;
            &&& chosen < count && live(intent, cache, chosen as int)
            &&& here == homed(cache, area, id) && time == updated(cache, id)
            &&& forall|other: int| other < count && #[trigger] live(intent, cache, other)
                ==> !ahead(cache, area, cache.entities@[other].entity_id, id)
        },
        None => forall|other: int| other < count ==> !#[trigger] live(intent, cache, other),
    }
}

/// A `live` entity at `index` that is ahead of `best` is ahead of each `live` entity before it.
proof fn lemma_overtakes(intent: Intent, cache: StateCache, area: Option<AreaId>, index: int, best: Option<(usize, bool, i128)>)
    requires
        heads(intent, cache, area, index, best),
        live(intent, cache, index),
        best matches Some((chosen, _, _))
            ==> ahead(cache, area, cache.entities@[index].entity_id, cache.entities@[chosen as int].entity_id),
    ensures
        forall|other: int| other < index + 1 && #[trigger] live(intent, cache, other)
            ==> !ahead(cache, area, cache.entities@[other].entity_id, cache.entities@[index].entity_id),
{
    lemma_string_order();
    let id = cache.entities@[index].entity_id;
    assert forall|other: int| other < index + 1 && #[trigger] live(intent, cache, other)
        implies !ahead(cache, area, cache.entities@[other].entity_id, id) by {
        if other == index {
            assert(!ahead(cache, area, id, id));
        } else if let Some((chosen, _, _)) = best {
            let kept = cache.entities@[chosen as int].entity_id;
            assert(!ahead(cache, area, cache.entities@[other].entity_id, kept));
            assert(ahead(cache, area, id, kept));
        }
    }
}

/// The entities of `entities` with the ID `id` have a first one when the entity at `index` has it.
proof fn lemma_first(entities: Seq<Entity>, id: Seq<char>, index: int)
    requires
        0 <= index < entities.len(),
        entities[index].entity_id.0@ == id,
    ensures
        exists|found: int| #[trigger] crate::domain::state_cache::first(entities, id, found),
    decreases index,
{
    if exists|earlier: int| 0 <= earlier < index && #[trigger] entities[earlier].entity_id.0@ == id {
        let earlier = choose|earlier: int| 0 <= earlier < index && #[trigger] entities[earlier].entity_id.0@ == id;
        lemma_first(entities, id, earlier);
    } else {
        assert(crate::domain::state_cache::first(entities, id, index));
    }
}

} // verus!

/// Tests of entity selection.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::catalog::Catalog;
    use crate::domain::state::Snapshot;
    use crate::testing::fakes::house;

    /// The intent `name` of `intents.toml`.
    fn intent(name: &str) -> Intent {
        let catalog: Catalog =
            toml::from_str(include_str!("../../intents.toml")).expect("intents.toml is a catalog");
        catalog
            .intents
            .into_iter()
            .find(|intent| intent.name == name)
            .unwrap_or_else(|| panic!("intents.toml has no intent {name}"))
    }

    /// The entity IDs that `intent` selects in `area` of `snapshot`.
    fn selected(intent: &Intent, area: &str, snapshot: Snapshot) -> Vec<String> {
        let cache = StateCache::load(snapshot);
        let ids: Vec<EntityId> = select(intent, &AreaId(area.to_owned()), &cache);
        ids.into_iter().map(|id| id.0).collect()
    }

    /// `snapshot` with a copy of the entity `template` that has the ID `entity_id` and `change`.
    fn with(
        mut snapshot: Snapshot,
        template: &str,
        entity_id: &str,
        change: impl FnOnce(&mut Entity),
    ) -> Snapshot {
        let mut entity = snapshot
            .entities
            .iter()
            .find(|entity| entity.entity_id.0 == template)
            .cloned()
            .unwrap_or_else(|| panic!("the house has no {template}"));
        entity.entity_id = EntityId(entity_id.to_owned());
        change(&mut entity);
        snapshot.entities.push(entity);
        snapshot
    }

    /// AC-4.4-1.
    #[test]
    fn ac_4_4_1_kitchen_lights() {
        assert_eq!(
            selected(&intent("lights_on"), "kitchen", house()),
            ["light.kitchen", "light.strawberry_lamp"]
        );
    }

    /// AC-4.4-7.
    #[test]
    fn ac_4_4_7_excluded() {
        let mut lights_on = intent("lights_on");
        lights_on.exclude.push("light.strawberry_lamp".to_owned());
        assert_eq!(selected(&lights_on, "kitchen", house()), ["light.kitchen"]);
    }

    /// AC-4.4b-1.
    #[test]
    fn ac_4_4b_1_garage_light_switch() {
        let ids = selected(&intent("lights_on"), "garage", house());
        assert!(ids.contains(&"switch.garage_light".to_owned()), "{ids:?}");
    }

    /// AC-4.4b-2.
    #[test]
    fn ac_4_4b_2_no_fan_switch_for_lights() {
        let ids = selected(&intent("lights_on"), "living_room", house());
        assert!(!ids.is_empty(), "no living room lights");
        assert!(
            !ids.contains(&"switch.living_room_fan".to_owned()),
            "{ids:?}"
        );
    }

    /// AC-4.4b-3.
    #[test]
    fn ac_4_4b_3_alias_word() {
        let mut tv_show = intent("tv_show");
        tv_show.target = Target::Entities;
        tv_show.select = vec![Filter {
            domain: "media_player".to_owned(),
            name: Some("tv".to_owned()),
            device_class: None,
        }];
        let house = with(
            house(),
            "media_player.living_room",
            "media_player.box",
            |entity| {
                entity.name = "Box".to_owned();
            },
        );
        assert_eq!(
            selected(&tv_show, "living_room", house),
            ["media_player.living_room", "media_player.box"]
        );
    }

    /// AC-4.4b-4.
    #[test]
    fn ac_4_4b_4_part_of_word() {
        let house = with(
            house(),
            "switch.living_room_fan",
            "switch.monitor",
            |entity| {
                entity.name = "Infant Monitor".to_owned();
            },
        );
        assert_eq!(
            selected(&intent("fan_on"), "living_room", house),
            ["switch.living_room_fan"]
        );
    }

    /// AC-4.4b-5.
    #[test]
    fn ac_4_4b_5_skipped() {
        let satellite = house()
            .entities
            .into_iter()
            .find(|entity| entity.entity_id.0 == "assist_satellite.carson_kitchen")
            .and_then(|entity| entity.device_id);
        let house = with(house(), "light.kitchen", "light.category", |entity| {
            entity.entity_category = Some("config".to_owned());
        });
        let house = with(house, "light.kitchen", "light.hidden", |entity| {
            entity.hidden_by = Some("user".to_owned());
        });
        let house = with(house, "light.kitchen", "light.disabled", |entity| {
            entity.disabled_by = Some("user".to_owned());
        });
        let house = with(house, "light.kitchen", "light.led", |entity| {
            entity.area_id = None;
            entity.device_id = satellite;
        });
        assert_eq!(
            selected(&intent("lights_on"), "kitchen", house),
            ["light.kitchen", "light.strawberry_lamp"]
        );
    }

    /// AC-4.4b-6.
    #[test]
    fn ac_4_4b_6_satellite_media_player() {
        assert_eq!(
            selected(&intent("now_playing"), "kitchen", house()),
            [
                "media_player.carson_kitchen",
                "media_player.carson_kitchen_media_player"
            ]
        );
    }

    /// AC-4.4c-1.
    #[test]
    fn ac_4_4c_1_fan_switch() {
        assert_eq!(
            selected(&intent("fan_on"), "living_room", house()),
            ["switch.living_room_fan"]
        );
    }

    /// AC-4.4c-2.
    #[test]
    fn ac_4_4c_2_only_climate_of_house() {
        assert_eq!(
            selected(&intent("climate_down"), "bedroom", house()),
            ["climate.thermostat"]
        );
    }

    /// AC-4.4c-3.
    #[test]
    fn ac_4_4c_3_two_matches_in_house() {
        let ids = selected(&intent("fan_on"), "bedroom", house());
        assert!(ids.is_empty(), "{ids:?}");
    }

    /// AC-18.1-1.
    #[test]
    fn ac_18_1_1_house_target_ignores_the_area() {
        let mut people = intent("temperature_query");
        people.target = Target::House;
        people.select = vec![Filter {
            domain: "person".to_owned(),
            name: None,
            device_class: None,
        }];
        for area in ["kitchen", "garage"] {
            assert_eq!(
                selected(&people, area, house()),
                ["person.ali", "person.louis"]
            );
        }
    }

    /// AC-4.4c-4.
    #[test]
    fn ac_4_4c_4_lowest_entity_id() {
        let house = with(house(), "fan.office_fan", "fan.desk", |_| {});
        assert_eq!(selected(&intent("fan_on"), "office", house), ["fan.desk"]);
    }

    /// The intent that `resumed` gives in `area` of `snapshot` with each of `paused` `paused` at its
    /// second, or an empty text.
    fn resumed_in(area: &str, snapshot: Snapshot, paused: &[(&str, i64)]) -> String {
        let snapshot = changed(snapshot, "paused", paused);
        let catalog = toml::from_str(include_str!("../../intents.toml")).expect("a catalog");
        let (area, cache) = (AreaId(area.to_owned()), StateCache::load(snapshot));
        resumed(&catalog, &area, &cache).unwrap_or_default()
    }

    /// `snapshot` with each of `changed` in the state `state`, changed at its second.
    fn changed(mut snapshot: Snapshot, state: &str, changed: &[(&str, i64)]) -> Snapshot {
        for &(id, second) in changed {
            let found = snapshot
                .states
                .iter_mut()
                .find(|found| found.entity_id == id);
            let found = found.expect("the house has it");
            found.state = state.to_owned();
            found.last_updated = jiff::Timestamp::from_second(second).expect("a time");
        }
        snapshot
    }

    /// AC-21.2-1.
    #[test]
    fn ac_21_2_1_resumed_gives_the_last_paused_target() {
        let kitchen = [("media_player.carson_kitchen", 0)];
        assert_eq!(resumed_in("kitchen", house(), &kitchen), "music_resume");
        let speaker = "media_player.carson_living_room";
        let tv = "media_player.living_room";
        let living_room = |paused: &[(&str, i64)]| resumed_in("living_room", house(), paused);
        assert_eq!(living_room(&[(speaker, 0), (tv, 300)]), "tv_resume");
        assert_eq!(living_room(&[(speaker, 300), (tv, 0)]), "music_resume");
        assert_eq!(living_room(&[(speaker, 0), (tv, 0)]), "music_resume");
    }

    /// AC-21.2-2.
    #[test]
    fn ac_21_2_2_resumed_gives_none_without_a_paused_target_in_the_area() {
        let (speaker, tv) = ("media_player.carson_kitchen", "media_player.living_room");
        assert_eq!(resumed_in("kitchen", house(), &[(tv, 0)]), "");
        assert_eq!(resumed_in("living_room", house(), &[]), "");
        let mut house = house();
        house.entities.retain(|entity| {
            let id = entity.entity_id.0.as_str();
            !id.starts_with("media_player.") || id == speaker
        });
        assert_eq!(resumed_in("office", house, &[(speaker, 0)]), "");
    }

    /// The speaker of the Kitchen satellite.
    const KITCHEN_SPEAKER: &str = "media_player.carson_kitchen";

    /// The speaker of the Office satellite.
    const OFFICE_SPEAKER: &str = "media_player.carson_office";

    /// The reference house with each of `playing` `playing`, changed at its second after 12:00.
    fn playing_house(playing: &[(&str, i64)]) -> Snapshot {
        changed(house(), "playing", playing)
    }

    /// The entity ID that `playing_player` gives for `music_pause` in `area` of `snapshot`.
    fn playing_in(area: Option<&str>, snapshot: Snapshot) -> Option<String> {
        let area = area.map(|area| AreaId(area.to_owned()));
        let cache = StateCache::load(snapshot);
        playing_player(&intent("music_pause"), area.as_ref(), &cache).map(|id| id.0)
    }

    /// AC-22.1-1.
    #[test]
    fn ac_22_1_1_the_only_playing_player_is_the_target_in_each_room() {
        for area in [Some("kitchen"), Some("office"), None] {
            let found = playing_in(area, playing_house(&[(KITCHEN_SPEAKER, 0)]));
            assert_eq!(found.as_deref(), Some(KITCHEN_SPEAKER), "{area:?}");
        }
    }

    /// AC-22.1-2.
    #[test]
    fn ac_22_1_2_the_room_player_wins_else_the_latest() {
        let house = || playing_house(&[(KITCHEN_SPEAKER, 0), (OFFICE_SPEAKER, 300)]);
        let found = playing_in(Some("kitchen"), house());
        assert_eq!(found.as_deref(), Some(KITCHEN_SPEAKER));
        for area in [Some("office"), Some("bedroom"), None] {
            let found = playing_in(area, house());
            assert_eq!(found.as_deref(), Some(OFFICE_SPEAKER), "{area:?}");
        }
    }

    /// AC-22.1-3.
    #[test]
    fn ac_22_1_3_equal_times_give_the_lower_id_and_the_latest_in_the_room_wins() {
        let both = playing_house(&[(KITCHEN_SPEAKER, 300), (OFFICE_SPEAKER, 300)]);
        let found = playing_in(Some("bedroom"), both);
        assert_eq!(found.as_deref(), Some(KITCHEN_SPEAKER));
        let office = playing_house(&[(OFFICE_SPEAKER, 0), ("media_player.office", 300)]);
        let found = playing_in(Some("office"), office);
        assert_eq!(found.as_deref(), Some("media_player.office"));
    }

    /// AC-22.1-4.
    #[test]
    fn ac_22_1_4_a_playing_group_player_is_the_target() {
        let house = playing_house(&[("media_player.downstairs", 0)]);
        let found = playing_in(Some("office"), house);
        assert_eq!(found.as_deref(), Some("media_player.downstairs"));
    }

    /// AC-22.1-5.
    #[test]
    fn ac_22_1_5_no_playing_speaker_gives_none() {
        for area in ["living_room", "office"] {
            let house = playing_house(&[("media_player.living_room", 0)]);
            let house = changed(house, "paused", &[(OFFICE_SPEAKER, 0)]);
            assert_eq!(playing_in(Some(area), house), None, "{area}");
        }
    }

    /// The entity IDs that `playing_players` gives for `music_pause` in `area` of `snapshot`.
    fn players_in(area: Option<&str>, snapshot: &Snapshot) -> Vec<String> {
        let area = area.map(|area| AreaId(area.to_owned()));
        let cache = StateCache::load(snapshot.clone());
        let ids = playing_players(&intent("music_pause"), area.as_ref(), &cache);
        ids.into_iter().map(|id| id.0).collect()
    }

    /// AC-25.1-1.
    #[test]
    fn ac_25_1_1_playing_players_gives_each_playing_candidate_in_order() {
        let speaker = "media_player.carson_living_room_media_player";
        let playing = [
            (KITCHEN_SPEAKER, 0),
            (speaker, 0),
            ("media_player.downstairs", 0),
        ];
        let unavailable = [("media_player.carson_living_room", 0)];
        let house = changed(playing_house(&playing), "unavailable", &unavailable);
        let all = [KITCHEN_SPEAKER, speaker, "media_player.downstairs"];
        assert_eq!(players_in(None, &house), all);
        assert_eq!(players_in(Some("living_room"), &house), [speaker]);
    }

    /// AC-25.1-2.
    #[test]
    fn ac_25_1_2_no_playing_speaker_gives_an_empty_list() {
        let house = playing_house(&[("media_player.living_room", 0)]);
        let house = changed(house, "paused", &[(OFFICE_SPEAKER, 0)]);
        for area in [None, Some("living_room")] {
            assert_eq!(players_in(area, &house), Vec::<String>::new(), "{area:?}");
        }
    }
}
