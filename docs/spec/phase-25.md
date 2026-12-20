# Phase 25: Stop All Music

This phase makes "stop the music" pause all music that plays in the house. Today `music_pause` acts as the other music controls do: in an area, it calls `media_player.media_pause` on the speaker with the lowest entity ID, and it does not read the state of that speaker (sub-phase 18.8). The work order follows the phase index (`00-overview.md` section 2), so this phase comes after phase 24.

**Field defect.** On 2026-12-19, with the live release v0.1.56, you said "stop the music" in the Living Room. The model gave `music_pause` with 0.97. `select` gave `media_player.living_room_2`, the Living Room speaker with the lowest entity ID. That player is `unavailable` since 2026-12-11. HA skips an `unavailable` entity in a service call and gives no error, so Jarvis said "I've put the music on pause." The music played on `media_player.downstairs`, a Music Assistant group player with the source Spotify Connect. Its `group_members` are the players of the Bedroom, Living Room and Kitchen satellites, and all were `playing`. Nothing paused it. The other Living Room speakers were `media_player.living_room_tv_2` (an `idle` Music Assistant player on the Apple TV), `media_player.satellite1_d8ce24` (a Music Assistant player, `playing`) and `media_player.satellite1_d8ce24_media_player` (the ESPHome player of the device, `playing`).

You chose these rules (2026-12-19): "when I say stop the music, I mean stop all the music that's currently playing on all speakers", and "if a speaker or location is specified, only stop the speaker in that location."

- With no area and no named speaker in the request, `music_pause` pauses each candidate of its speaker filter whose state is `playing`, in the whole house. The area of the satellite does not limit it.
- An area slot that names an area ("stop the music in the kitchen") pauses only the playing candidates in that area (`area_of_entity`). It never targets a speaker that does not play.
- An area slot that names a group player ("stop the music on the downstairs speakers") pauses only that group. This is the existing path of sub-phase 18.15b: `decide` targets `select::played` of the player that `select::group` gives. The group player is the only speaker that a request can name today.
- When no candidate plays, Jarvis says so from the pool `nothing_playing` and makes no call, as `on_playing` does (sub-phase 22.1). Jarvis never says that it paused the music when it made no call.
- The other music commands do not change: `music_next`, `volume_up`, `volume_down`, `volume_set`, `music_resume`, `shuffle_on` and `shuffle_off`.

**Decisions.**

- **One call.** Jarvis makes one `media_player.media_pause` call, and its target is the list of all playing candidates, in the order of the entities of the hot cache. A call already takes a list of targets (sub-phase 18.15b). A group player and its members can both be in the list. HA can call the entities of one call in any order, so an order of the list does not give an order of the pauses, and a second call adds a second wait. A pause of a player that already paused, for example a member after its group, changes nothing. The field log checks the group and its members.
- **Other area slots.** An area slot with a house name (sub-phase 10.4) names no location, so it pauses the whole house. An area slot that names no area, no house and no group keeps its behavior: `decide` asks "Which room?" (sub-phase 10.4). Thus `music_pause` leaves each area slot that names no area and no house to `decide`, which has the group rule and the question.
- **Bare "stop".** The bare "stop" gives the prediction `music_pause` with the probability 1 and no slots (sub-phase 20.3). Thus it also pauses all music that plays in the house. When nothing plays, the decision is the `nothing_playing` reply, which is a `Reply`, so the `Stop` turn speaks and records it. Before this phase, the bare "stop" said "Pausing the music." and paused the lowest speaker of the room, or said "Okay." in a room with no speaker. Sub-phase 25.2 replaces AC-20.3-1 and AC-20.3-4.
- **TV and Plex.** A candidate of the speaker filter of sub-phase 18.7 is a `media_player` with the device class `speaker` that is not excluded and not skipped (sub-phase 4.4b). The Apple TV `media_player.living_room` has no device class `speaker`, so a playing TV is never a target. `tv_pause` also calls `media_player.media_pause`, on the TV (sub-phase 18.10), and it does not change. Thus sub-phase 25.2 finds `music_pause` by its name, not by its service.

"Plays" is the `state` `playing` in the hot cache, as in `playing_player` (sub-phase 22.1). A player that is `paused`, `idle`, `buffering` or `unavailable` is not a target. Jarvis stores no new state, so no table, no Quint model and no conformance sub-phase is necessary. The choice reads the hot cache once at the request. `intents.toml` and `responses.toml` do not change, so `catalog_hash` does not change, and no training run is necessary.

As one sub-phase, the work with its tests and its Verus proofs changes about 400 lines, which is at the limit of 400 (`02-rules.md` section 7.1, rule 8). Thus 25.1 has the domain part (about 260 lines), and 25.2 has the use case (about 140 lines).

---

### 25.1 Playing Speakers

**Goal:** Add the list of the candidates of an intent that play, and the decision of a command on all of them. Sub-phase 25.2 then pauses all music that plays, and says "Nothing is playing." when no music plays.

- **Implements:** G3, G9. **Depends on:** 22.1.
- **Files:** modify `src/domain/select.rs`, `src/domain/decide.rs`.

**Model.**

- `playing_players(intent, area, cache) -> Vec<EntityId>` in `src/domain/select.rs`, with `area: Option<&AreaId>`. It gives the entity ID of each candidate of `intent` (sub-phase 4.4b) whose state is `playing`, in the order of the entities of `cache`. With an `area`, it gives only the candidates that `area_of_entity` puts in `area`.
- It uses `standing` of sub-phase 22.1: `standing` gives a value for each `live` entity, with its place in `area`. A group player (sub-phase 18.15) has no area, so it is in the list only with no `area`.
- `on_players(intent, request, players, pools, rng) -> Decision` in `src/domain/decide.rs` is a private function with `players: &[EntityId]`. It holds the steps of `on_playing` (sub-phase 22.1) after the choice of the player:
  1. With no players, the result is `Reply` from the pool `nothing_playing`, with no call.
  2. Else the context has `address` when `request` has one. The result is the `serve` of `intent` on `players` (sub-phase 18.15).
  3. When a data value or the reply does not render, the result is `defer`.
- `on_playing` gives `on_players` the one player of `playing_player`, or no players. Its clauses and the tests of AC-22.1-6 and AC-22.1-7 do not change.
- `on_all_playing(intent, prediction, request, cache, pools, rng) -> Option<Decision>` in `src/domain/decide.rs`: the decision of the command `intent` on all of its candidates that play.
  1. The area: with no area slot in `prediction`, none. When `area_by_name` of the first area slot (sub-phase 4.5b) gives an area, that area. When the slot value is a house name (`is_house_name`, sub-phase 10.4), none.
  2. When the first area slot gives no area and is not a house name, the result is `None`. The caller then uses `decide`, which keeps the group rule of sub-phase 18.15b and the question for the area.
  3. Else the result is `on_players` with `playing_players(intent, area, cache)`.
- `on_all_playing` does not read `request.area`. Thus the area of the satellite does not limit the pause.
- The pool of `music_pause` uses only `address`. The context has no `area` and no `entity`, as for `on_playing`.
- No intent uses `on_all_playing` before sub-phase 25.2. The domain is public in the library, so the function is not dead code (`01-architecture.md` section 8).

The tests use the intent `music_pause` of `intents.toml` and set the state of each player in their copy of the reference house. In the reference house, the Living Room speakers are `media_player.carson_living_room` (the Living Room satellite device) and `media_player.carson_living_room_media_player`. Of these, `media_player.carson_living_room` has the lowest entity ID, as `media_player.living_room_2` in the field defect.

**Acceptance criteria.**

- AC-25.1-1: When `media_player.carson_living_room` is `unavailable`, `media_player.carson_kitchen`, `media_player.carson_living_room_media_player` and `media_player.downstairs` are `playing`, and each other speaker is `idle`, `playing_players` gives `media_player.carson_kitchen`, `media_player.carson_living_room_media_player` and `media_player.downstairs`, in this order, for no area. For the Living Room, it gives only `media_player.carson_living_room_media_player`.
- AC-25.1-2: When `media_player.living_room` is `playing`, `media_player.carson_office` is `paused` and each other speaker is `idle`, `playing_players` gives an empty list for no area and for the Living Room.
- AC-25.1-3: With the states of AC-25.1-1, when the prediction is `music_pause` with no slots and the request is from the Living Room, `on_all_playing` gives `Reply` with the text "Pausing the music." and one call `media_player.media_pause` with the target of AC-25.1-1 for no area, in its order. For a request with no area, the result is the same.
- AC-25.1-4: With the states of AC-25.1-1 and a request from the Living Room, the area slot "kitchen" gives the call with the target `media_player.carson_kitchen` only. The area slot "office" gives `Reply` from the pool `nothing_playing` with no call. The area slot "the whole house" gives the target of AC-25.1-3.
- AC-25.1-5: With the states of AC-25.1-1, the area slot "downstairs" and the area slot "upstairs" each give `None`.
- AC-25.1-6: With the states of AC-25.1-2, the prediction `music_pause` with no slots gives `Reply` from the pool `nothing_playing` with no call, for a request from the Living Room and for a request with no area.

**Proofs.**

- P-25.1-1, P-25.1-2 (AC-25.1-1, AC-25.1-2). Ensures: the texts of `playing_players(intent, area, cache)` are the entity IDs of the entities of `cache` that are `live` for `intent` (P-22.1-1) and, with an `area`, `homed` in `area`, in the order of `cache.entities`. A recursive spec function over a prefix of the entities states this sequence, as `playing_members` does (P-18.15b-1). Argument: one pass over the entities of `cache`, with the loop invariant that the result is the sequence of the entities before the index. `standing` gives `Some` only for a `live` entity, with its place in `area` (P-22.1-1). The TV is not a candidate of the speaker filter (P-4.4b-2).
- P-25.1-3 to P-25.1-6 (AC-25.1-3 to AC-25.1-6). Requires: `pools` has the pool of `intent`, `nothing_playing` and `filler`, and each pool has one or more responses (P-22.1-8). Ensures: `on_all_playing` gives `None` only when `prediction` has a first area slot whose value is not the name of an area and not a house name. Else, with `area` from step 1, when `playing_players(intent, area, cache)` is empty, it gives `Reply` from `nothing_playing` with no call. When it is not empty, it gives `Reply` whose call has the domain and the service of `intent` and the target `playing_players(intent, area, cache)`, or `Defer` with `Job::Llm`. Argument: `area_slot` gives the first area slot (P-4.5b-3), `area_by_name` gives the area of its name (P-2.8b-2), and `is_house_name` gives the house names (P-10.4-10). `on_players` makes one check for an empty list. The other branch calls `serve`, whose call has the service of `intent` and the target `players` (P-4.5c-1, P-18.15-1). When `serve` gives `None`, `defer` gives `Defer` with `Job::Llm`. `on_playing` gives `on_players` a list of no players or of the one player of `playing_player`, so P-22.1-6 and P-22.1-7 still hold.

---

### 25.2 Pause All Music

**Goal:** Decide `music_pause` with `on_all_playing`. "Stop the music" and a bare "stop" then pause all music that plays in the house, and say "Nothing is playing." when no music plays.

- **Implements:** G3, G9, G26. **Depends on:** 25.1.
- **Files:** modify `src/app/conversation.rs`, `README.md` ("stop the music" and a bare "stop" pause all music, `CLAUDE.md` workflow item 15).

**Model.**

- `Conversation::decided` gets one step after the shuffle step (sub-phase 22.2) and before `decide`. When the prediction is clear (sub-phase 18.9) and its top label is `music_pause`, and `on_all_playing` (sub-phase 25.1) with that intent, the prediction, the request, the hot cache and the pools gives a decision, that is the decision. `decide` then does not run. Else nothing changes.
- The step finds the intent by the name `music_pause`, because `tv_pause` has the same service.
- A prediction that is not clear goes to `decide`, which gives no `Reply` for it (P-4.5-2).
- The bare "stop" (sub-phase 20.3) and the answer to "Which room?" for `music_pause` (sub-phase 10.5) are clear predictions with the probability 1, so they go through the step too.
- The record of the request keeps the prediction of the model and gets the call of the decision, as for the shuffle commands (sub-phase 22.2).
- These do not change: `decide`, `intents.toml`, `responses.toml`, the hotwords, the other music controls and the TV intents. AC-18.8-1, AC-18.8-2 and AC-18.15b-1 to AC-18.15b-5 test `decide` and keep passing.
- AC-25.2-3 replaces AC-20.3-1, and AC-25.2-4 replaces AC-20.3-4. AC-20.3-2 and AC-20.3-3 do not change.

**Acceptance criteria.**

- AC-25.2-1: When `FakeClassifier` gives `music_pause` on the Living Room satellite with the states of AC-25.1-1, also when `media_player.living_room` is `playing`, `handle` returns "Pausing the music.". After the reply, `FakeHome` records one call: `media_player.media_pause` with the target `media_player.carson_kitchen`, `media_player.carson_living_room_media_player` and `media_player.downstairs`, in this order.
- AC-25.2-2: When `FakeClassifier` gives `music_pause` on the Living Room satellite with the states of AC-25.1-2, `handle` returns "Nothing is playing." or "No music is playing.", and `FakeHome` records no call.
- AC-25.2-3: When the Kitchen satellite has no work, no dialog, no ring and no speech in the last 10 s, and `media_player.carson_kitchen` and `media_player.carson_office` are `playing`, "stop" there returns "Pausing the music.". `FakeHome` records one call `media_player.media_pause` with the target `media_player.carson_kitchen` and `media_player.carson_office`, in this order, after the reply.
- AC-25.2-4: When the Kitchen satellite has no work and the hot cache has no `media_player` state, "stop" there returns "Nothing is playing." or "No music is playing.". `FakeHome` and `FakeReasoner` record no call.
- AC-25.2-5: When `FakeClassifier` gives `music_pause` with the area slot "downstairs speakers" on the Office satellite, and `media_player.downstairs` and `media_player.carson_office` are `playing`, `FakeHome` records `media_player.media_pause` with the target `media_player.downstairs` only. When `media_player.downstairs` is `idle` and `media_player.carson_kitchen` and `media_player.carson_office` are `playing`, the target is `media_player.carson_kitchen` only (AC-18.15b-2).
- AC-25.2-6: When `FakeClassifier` gives `music_next` on the Living Room satellite with the states of AC-25.1-1, `FakeHome` records `media_player.media_next_track` with the target `media_player.carson_living_room`. The other music controls keep the rule of sub-phase 18.8.

**Proofs.**

- P-25.2-1, P-25.2-2. Argument: the use case gives a clear `music_pause` prediction with no area slot to `on_all_playing`, which targets all playing candidates of the house or gives the `nothing_playing` reply with no call (P-25.1-3, P-25.1-6). The TV is not a candidate (P-4.4b-2). The reply comes before the call (P-4.8-1).
- P-25.2-3, P-25.2-4. Argument: the bare "stop" gives `music_pause` with the probability 1 and no slots (P-20.3-1), so the step decides it with `on_all_playing`. Its decision is a `Reply`, so the `Stop` turn dispatches it (P-20.3-1).
- P-25.2-5. Argument: "downstairs speakers" names no area and is not a house name, so `on_all_playing` gives `None` (P-25.1-5). `decide` then targets `played` of the group player that `group` gives (P-18.15-1, P-18.15b-1): the group when it plays, else its playing members. `media_player.carson_office` is not a member, so it is not a target.
- P-25.2-6. Argument: the step runs only for the top label `music_pause`, so `decide` selects the speaker with the lowest entity ID (P-4.4c-4).

## Field Log

These steps are not tests and gate nothing. Use the Living Room and the Office satellites. Install the release with sub-phase 25.2 first.

1. Play music on "Downstairs Speakers" through Spotify Connect, as in the field defect. In the Living Room, say "Hey Jarvis, stop the music". Make sure that the music stops on all speakers. Record the target of the call in the log, and the state of the group player and of each member 5 s later.
2. Start the music again from Spotify or from the Music Assistant UI. Make sure that the group and all of its members play again. When a member stays paused, record it.
3. Play music in the Kitchen and in the Office. In the Office, say "Hey Jarvis, stop the music in the kitchen". Make sure that only the Kitchen stops.
4. Play music on "Downstairs Speakers" and in the Office. In the Office, say "Hey Jarvis, stop the music on the downstairs speakers". Make sure that only the downstairs speakers stop.
5. Pause all music. Say "Hey Jarvis, stop the music". Make sure that Jarvis says "Nothing is playing." or "No music is playing." and that the log has no call.
6. Play a show on the Apple TV and music in the Kitchen. In the Living Room, say "Hey Jarvis, stop the music". Make sure that the Kitchen stops and the TV continues.
7. With no music and no Jarvis speech for 10 s, say "Hey Jarvis, stop". Make sure that Jarvis says "Nothing is playing." or "No music is playing.".
8. If HA refuses a pause call and the satellite announces the `failure` reply (sub-phase 4.9c), record the error of the HA log and the targets. A target with no pause feature can make HA refuse the call.
