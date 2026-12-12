# Phase 22: Music Shuffle

This phase adds "turn on shuffle" and "turn off shuffle", and starts each playlist with shuffle on. Today nothing in Jarvis shuffles music. No intent calls `media_player.shuffle_set`, and `play_music` makes no shuffle call (sub-phases 18.13b and 18.14). Music Assistant keeps shuffle as a setting of the queue of each player, and the setting stays for the next play. Thus a playlist plays shuffled today only when the queue already has shuffle on, for example from the Music Assistant UI. The work order follows the phase index (`00-overview.md` section 2), so this phase comes after phase 21.

You chose these rules (2026-11-17 and 2026-11-20):

- "Turn on shuffle" turns on shuffle. "Turn off shuffle" turns it off. These act only on music players.
- The shuffle command changes the player that plays music now, in any room. When music plays in two or more rooms, it changes the speaker of the room of the satellite when that speaker plays. Else it changes the player that started to play most recently.
- Only a playlist starts to play with shuffle on. An album plays in order. An artist and a genre keep their current behavior.
- Jarvis never shuffles TV shows, movies or Plex titles. Only music plays shuffled (sub-phase 18.19d).
- When no music plays, the shuffle command gives a short reply and makes no call.

The commands call the HA service `media_player.shuffle_set` with `shuffle = true` or `shuffle = false`. A music player is a candidate of the speaker filter of sub-phase 18.7: a `media_player` with the device class `speaker` that is not excluded and not skipped (sub-phase 4.4b). The Apple TV `media_player.living_room` has no device class `speaker`, and the Plezy play (sub-phase 18.19c) has no shuffle call. Thus no shuffle call reaches the TV.

"Plays now" and "started to play most recently" come from the hot cache: the `state` `playing` of each candidate and its `last_updated`. The hot cache has no `last_changed`. HA also changes `last_updated` at an attribute change, for example a new track or a volume change. That player then counts as started later. Jarvis accepts this, as the bare resume does (sub-phase 21.2). The command sets the value, so Jarvis does not read the `shuffle` attribute. Jarvis stores no new state, so no table, no Quint model and no conformance sub-phase is necessary. The choice reads the hot cache once at the request.

Search playback knows the media type of the match: `playlist`, `album`, `artist` or `track` (sub-phase 18.13b). Jarvis cannot tell a genre name from another name. A genre request plays the best match of its name, so "play jazz" plays the playlist "jazzy" and starts shuffled. A genre request that matches an artist, an album or a track keeps its behavior of that type. The rule of the type of the match applies to all requests.

As one sub-phase, the work with its tests and its Verus proofs changes about 560 lines, which is more than the limit of 400 (`02-rules.md` section 7.1, rule 8). Thus 22.1 has the domain part (about 290 lines), 22.2 has the intents and the use case (about 170 lines), and 22.3 has the playlist default (about 110 lines).

Sub-phase 22.2 adds intents at the end of `intents.toml`, so the contexts of the existing examples do not change (the preface of phase 18). `just fixture-model` trains the fixture model again. When the fixture model does not learn a new example, the PR changes the examples, not the tests. New seeds can lower the probability of other intents (sub-phase 18.19f). Thus the PR measures the light commands of AC-9.2-5. The new intents change `catalog_hash`, so the first training check after the release starts a training run (sub-phase 13.15). The live model knows the new intents only after that run.

---

### 22.1 Shuffle Target

**Goal:** Add the choice of the music player that plays now, and the decision of a command on that player. Sub-phase 22.2 then turns shuffle on or off on the right player, and says "Nothing is playing." when no music plays.

- **Implements:** G3, G9. **Depends on:** 21.2.
- **Files:** modify `src/domain/select.rs`, `src/domain/decide.rs`, `src/domain/responses.rs`, `responses.toml`.

**Model.**

- `playing_player(intent, area, cache) -> Option<EntityId>` in `src/domain/select.rs`, with `area: Option<&AreaId>`. Of the candidates of `intent` (sub-phase 4.4b) whose state is `playing`, it gives the first in this order:
  1. A player that `area_of_entity` puts in `area` comes before a player that it does not put there.
  2. Then the later `last_updated` comes first.
  3. Then the lower entity ID comes first.
- It gives `None` when no candidate of `intent` is `playing`. With no `area`, step 1 does not apply.
- Thus one playing player is the target in each room. With two or more, a playing speaker of the room of the satellite wins. Else the player with the latest `last_updated` wins.
- A group player (sub-phase 18.15) has no area. It is a candidate when it plays, so it can win in step 2.
- `on_playing(intent, request, cache, pools, rng) -> Decision` in `src/domain/decide.rs`: the decision of the command `intent` on the player that `playing_player(intent, request.area, cache)` gives.
  1. With no player, the result is `Reply` from the pool `nothing_playing`, with no call.
  2. With a player, the context has `address` when `request` has one, as in `decide` (sub-phase 15.9). The result is the `serve` of `intent` on this one player (sub-phase 18.15): `Reply` from the pool of `intent` with the call of its `service` and its rendered `data`.
  3. When a data value or the reply does not render, the result is `defer`, as in `act` (sub-phase 4.5).
- `on_playing` does not use the area slot and does not ask for an area. The pool of an intent that `on_playing` decides can use only `address`. The context has no `area` and no `entity`.
- `validate_pools` (sub-phase 4.2) also checks that the pool `nothing_playing` exists, and `valid_pools` states it. `responses.toml` gets the pool: "Nothing is playing." and "No music is playing.". A pool that is not an intent pool uses no template variable (`01-architecture.md` section 9), so this pool has no `address`.
- No intent uses `on_playing` before sub-phase 22.2. The domain is public in the library, so the function is not dead code (`01-architecture.md` section 8).

The tests of AC-22.1-1 to AC-22.1-5 use the intent `music_pause` for its speaker filter, and set the state and `last_updated` of each player in their copy of the reference house. The tests of AC-22.1-6 and AC-22.1-7 use a test intent with the speaker filter, `service = "media_player.shuffle_set"`, `data = { shuffle = "{{ true }}" }` and the pool `Shuffle is on.`.

**Acceptance criteria.**

- AC-22.1-1: When only `media_player.carson_kitchen` is `playing`, `playing_player` gives `media_player.carson_kitchen` for the Kitchen, for the Office and for no area.
- AC-22.1-2: When `media_player.carson_kitchen` is `playing` with `last_updated` 12:00 and `media_player.carson_office` is `playing` with 12:05, `playing_player` gives `media_player.carson_kitchen` for the Kitchen, and `media_player.carson_office` for the Office, for the Bedroom and for no area.
- AC-22.1-3: When both are `playing` with 12:05, `playing_player` gives `media_player.carson_kitchen` for the Bedroom. When `media_player.carson_office` is `playing` with 12:00 and `media_player.office` with 12:05, it gives `media_player.office` for the Office.
- AC-22.1-4: When only `media_player.downstairs` is `playing`, `playing_player` gives `media_player.downstairs` for the Office.
- AC-22.1-5: When `media_player.living_room` is `playing`, `media_player.carson_office` is `paused` and each other speaker is `idle`, `playing_player` gives `None` for the Living Room and for the Office.
- AC-22.1-6: When only `media_player.carson_kitchen` is `playing` and the request is from the Office, `on_playing` gives `Reply` with the text "Shuffle is on." and the call `media_player.shuffle_set` with the target `media_player.carson_kitchen` and the data `{ shuffle: true }`, with `true` as a boolean.
- AC-22.1-7: When no speaker is `playing`, `on_playing` gives `Reply` from the pool `nothing_playing` with no call, for a request from the Office and for a request with no area.
- AC-22.1-8: When `responses.toml` and `intents.toml` are read, `validate_pools` returns `Ok`. When the pool `nothing_playing` is missing, it returns `PoolError::Missing("nothing_playing")`.

**Proofs.**

- P-22.1-1 to P-22.1-5 (AC-22.1-1 to AC-22.1-5). Ensures: `playing_player(intent, area, cache)` is `Some(id)` only when `id` is the entity ID of a candidate of `intent` whose state is `playing`, and no other such candidate is ahead of it. It is `None` only when no candidate of `intent` is `playing`. A player `a` is ahead of a player `b` when `a` is in `area` and `b` is not, or both or neither are in `area` and `a` has a later `last_updated`, or an equal one and a lower entity ID. Argument: one pass over the entities of `cache`, with the loop invariant that the best player so far is a playing candidate before the index that no earlier playing candidate is ahead of, and that there is no best player only when no earlier entity is a playing candidate. The pass replaces the best player only when the new one is ahead of it. A lemma states that "ahead" is transitive, so the invariant holds after a replace. `is_candidate` gives `candidate` (P-4.4b-2), and the area check is that of `resume_target` (P-21.2-1).
- P-22.1-6, P-22.1-7 (AC-22.1-6, AC-22.1-7). Requires: `pools` has the pool of `intent`, `nothing_playing` and `filler`, and each pool has one or more responses (P-22.1-8). Ensures: when `playing_player` gives `None`, `on_playing` gives `Reply` from `nothing_playing` with no call. When it gives `Some(id)`, `on_playing` gives `Reply` whose call has the domain and the service of `intent` and the target `[id]`, or `Defer` with `Job::Llm`. Argument: one match on `playing_player`. The `Some` arm calls `serve` with the one-item selection (P-4.5c-1, P-18.15-1). When `serve` gives `None`, the arm calls `defer`, which gives `Defer` with `Job::Llm`. The boolean of the data comes from one `{{ expression }}` (P-4.5d-1).
- P-22.1-8 (AC-22.1-8). Ensures: when `validate_pools` returns `Ok`, the pool `nothing_playing` exists. Argument: `validate_pools` requires it before `check_pools`, and returns the first failure (P-4.2-3).

---

### 22.2 Shuffle Commands

**Goal:** Add the intents `shuffle_on` and `shuffle_off`. "Turn on shuffle" then turns on shuffle on the music player that plays now, and says "Nothing is playing." when no music plays.

- **Implements:** G3, G9. **Depends on:** 22.1.
- **Files:** modify `src/app/conversation.rs`, `intents.toml`, `responses.toml`, `src/domain/catalog.rs` (tests only), `src/adapters/onnx.rs` (tests only), `README.md` (the shuffle commands, `CLAUDE.md` workflow item 15).

**Model.**

- `shuffle_on`: `kind = "command"`, `service = "media_player.shuffle_set"`, `target = "entity"`, the speaker filter of sub-phase 18.7, `data = { shuffle = "{{ true }}" }`. Examples: "turn on shuffle", "shuffle on", "turn shuffle on", "shuffle the music", "put the music on shuffle". Pool: `Shuffle is on.`, `Right away, {{ address }}.`, `I will shuffle the music for you, {{ address }}.`
- `shuffle_off`: the same fields with `data = { shuffle = "{{ false }}" }`. Examples: "turn off shuffle", "shuffle off", "turn shuffle off", "stop shuffling", "stop shuffling the music". Pool: `Shuffle is off.`, `Right away, {{ address }}.`, `I will play the music in order for you, {{ address }}.`
- The examples have no slots. The commands act on the player that plays now, so an area slot has no use.
- The pools use only `address` (sub-phase 22.1). Thus pre-render (sub-phase 15.9c) synthesizes each response, and AC-15.9e-1 checks the address responses of the two pools.
- `Conversation::decide` gets one step after the bare resume (sub-phase 21.2) and before `decide`. When the prediction is clear (sub-phase 18.9) and the service of its top intent is `media_player.shuffle_set`, the decision is `on_playing` (sub-phase 22.1) with that intent, the request, the hot cache and the pools. `decide` then does not run. Else nothing changes.
- A prediction that is not clear goes to `decide`, which gives no `Reply` for it (P-4.5-2).
- A request with no area, for example typed text, also changes the player that plays now (sub-phase 22.1).
- The record of the request keeps the prediction of the model and gets the call of the decision, as for the bare resume (sub-phase 21.2).
- The intents have no verbs (sub-phase 18.18), so the hotwords do not change.
- These do not change: `decide`, `validate_catalog`, the music controls and the TV intents. AC-3.12-1 checks that their trained examples keep their intents. The tests of AC-3.2-1 and AC-3.2c-2 get the two names.

**Acceptance criteria.**

- AC-22.2-1: When `FakeClassifier` gives `shuffle_on` on the Office satellite and only `media_player.carson_kitchen` is `playing`, `handle` returns "Shuffle is on.", and `FakeHome` records `media_player.shuffle_set` on `media_player.carson_kitchen` with `{ shuffle: true }` after the reply.
- AC-22.2-2: When `FakeClassifier` gives `shuffle_off` on the Kitchen satellite, `media_player.carson_kitchen` is `playing` with `last_updated` 12:00 and `media_player.carson_office` with 12:05, `handle` returns "Shuffle is off.", and `FakeHome` records `media_player.shuffle_set` on `media_player.carson_kitchen` with `{ shuffle: false }`. For a request with no satellite, the target is `media_player.carson_office`.
- AC-22.2-3: When `FakeClassifier` gives `shuffle_on` on the Office satellite and no speaker is `playing`, also when `media_player.living_room` is `playing`, `handle` returns "Nothing is playing." or "No music is playing.", and `FakeHome` records no call.
- AC-22.2-4: When `intents.toml` and `responses.toml` are read, `validate_catalog` and `validate_pools` return `Ok`.
- AC-22.2-5: When the fixture model gets each trained example of `shuffle_on` and `shuffle_off` with the context `area: none`, the top label is the intent of the example. The light commands of AC-21.1-9 keep a probability of `model.commit_threshold` or more.

**Proofs.**

- P-22.2-1, P-22.2-2. Argument: the use case gives a clear prediction of an intent with the service `media_player.shuffle_set` to `on_playing`, which targets the player of `playing_player` (P-22.1-6). The reply comes before the call (P-4.8-1).
- P-22.2-3. Argument: with no playing candidate, `on_playing` gives the `nothing_playing` reply with no call (P-22.1-7). The TV is not a candidate of the speaker filter (P-4.4b-2).
- P-22.2-4, P-22.2-5. Evidence: test. The probabilities come from the model file (`02-rules.md` section 5, rule 5).

---

### 22.3 Playlist Shuffle

**Goal:** Start each playlist with shuffle on, and each album with shuffle off. "Play my workout playlist" then plays the playlist shuffled, and "play the album Abbey Road" plays it in order.

- **Implements:** G3, G9. **Depends on:** 22.2.
- **Files:** modify `src/app/conversation.rs`, `README.md` (playlists start shuffled, `CLAUDE.md` workflow item 15).

**Model.**

- Music Assistant applies the shuffle setting of the queue when a play replaces the queue. Thus a shuffle call before the play shuffles the whole playlist, also its first track. A shuffle call after the play shuffles only the tracks after the first.
- `plays(call, items)` (sub-phase 18.14) gets the shuffle call. When `items` is one match with `media_type = "playlist"`, the list starts with `media_player.shuffle_set` on the target of `call` with `{ shuffle: true }`. When it is one match with `media_type = "album"`, the list starts with the same call with `{ shuffle: false }`. The play calls follow, as before.
- An album needs the call with `false`, because the setting of an earlier playlist or of "turn on shuffle" stays in the queue.
- An artist match, a track match and no match get no shuffle call. Thus they keep the shuffle setting of the queue, as today.
- `play_radio` and `queue_music` have no search (sub-phase 18.13b), so they get no shuffle call. The TV intents play through `watch` (sub-phase 18.19c), not `plays`, so they get no shuffle call.
- The background work makes the calls in order. When the shuffle call fails, it makes no more calls and announces `failure` (sub-phase 18.14).
- A group player (sub-phase 18.15) gets the shuffle call on the group player, as the play.

**Acceptance criteria.**

- AC-22.3-1: When the intent is `play_music` with `media = hip hop` from the Kitchen satellite, and the first search gives the playlist "Hip Hop" (`library://playlist/82`), the reply and the searches are those of AC-18.13-5. Then `FakeHome` records `media_player.shuffle_set` on `media_player.carson_kitchen` with `{ shuffle: true }`, and then `music_assistant.play_media` with `{ media_id: "library://playlist/82", media_type: "playlist" }`. This replaces AC-18.13-5.
- AC-22.3-2: When the intent is `play_music` with `media = abbey road` from the Kitchen satellite, the first search gives no match, and the second gives only the album "Abbey Road" (`library://album/3`), `FakeHome` records `media_player.shuffle_set` on `media_player.carson_kitchen` with `{ shuffle: false }` after the searches, and then `play_media` with `{ media_id: "library://album/3", media_type: "album" }`.
- AC-22.3-3: When the match is an artist (AC-18.14-1) or a track, or no search gives a match (AC-18.13-7), or the intent is `play_radio` or `queue_music`, `FakeHome` records no `media_player.shuffle_set`.
- AC-22.3-4: When `FakeHome` fails the `shuffle_set` call of AC-22.3-1, it records no `play_media`, and the satellite gets the `failure` announce.

**Proofs.**

- P-22.3-1, P-22.3-2. Argument: `plays` puts the shuffle call first only for one playlist or album match, with `true` for a playlist and `false` for an album. `dispatch` returns the reply before the background work runs (P-4.8-1), and the work makes the calls in order.
- P-22.3-3. Argument: an artist match gives two items (P-18.14-1), and a track match gives one item of another type. No match gives `call` unchanged (P-18.13-7). `resolve` runs only for an intent with `search` (P-18.13-8).
- P-22.3-4. Argument: the work stops at the first failed call and announces `failure` (P-18.14-1).

## Field Log

These steps are not tests and gate nothing. Use the Office satellite. Before the steps, install the release and wait for the training run of sub-phase 13.15 to end.

1. In the Office, say "Hey Jarvis, play my workout playlist". Make sure that the queue of the Office speaker in Music Assistant shows shuffle on. Say it again. Make sure that the first track is different. If both first tracks are the first track of the playlist, record it: Music Assistant then does not shuffle at the replace of the queue.
2. Say "Hey Jarvis, play the album Abbey Road". Make sure that the queue shows shuffle off and that the album plays in order.
3. Play a playlist in the Office. Say "Hey Jarvis, turn off shuffle". Make sure that Jarvis says "Shuffle is off." and that the queue shows shuffle off. Say "Hey Jarvis, turn on shuffle". Make sure that the queue shows shuffle on.
4. Pause all music. Say "Hey Jarvis, turn on shuffle". Make sure that Jarvis says "Nothing is playing." and that the log has no call.
5. Play music only in the Kitchen from the Music Assistant UI. In the Office, say "Hey Jarvis, turn off shuffle". Make sure that the queue of the Kitchen speaker shows shuffle off.
6. Play music in the Kitchen and then in the Office. In the Office, say "Hey Jarvis, turn on shuffle". Make sure that only the queue of the Office speaker changes.
7. Say "Hey Jarvis, play jazz downstairs". In the Office, say "Hey Jarvis, turn off shuffle". Record the target of the call in the log and whether the queue of "Downstairs Speakers" changes. When a member speaker gets the call and the group queue does not change, record it.
8. Play a show in Plezy on the Apple TV, with no music. Say "Hey Jarvis, turn on shuffle". Make sure that Jarvis says "Nothing is playing." and that the TV does not change.
9. If a step picks a wrong player, record the `state` and `last_updated` of each playing speaker.
