# Phase 26: Simplification

This phase deletes or merges code and configuration. It adds no capability. Each remaining acceptance criterion still holds, except a criterion that a sub-phase replaces. Each sub-phase removes more lines than it adds. The work order follows the phase index (`00-overview.md` section 2), so this phase comes after phase 25.

You approved the cuts of this phase after a survey of `main` at 3b091e0. These parts stay, because the survey found no simpler form: `sherpa-cuda.config`, the gates of `xtask`, the benchmarks, the Quint models of the stateful parts and the ports with one use.

No sub-phase changes a stateful rule, so no Quint model changes. `intents.toml` and `responses.toml` do not change, so `catalog_hash` does not change, and no training run is necessary. `Config` uses `deny_unknown_fields` (sub-phase 1.1). Thus a `jarvis.toml` with a field that sub-phase 26.4 or 26.6 removes does not start. The `jarvis.toml` of the repository loses the field in the same PR.

Estimates of the changed lines: 26.1 about 30, 26.2 about 110, 26.3 about 150, 26.4 about 280, 26.5 about 290, 26.6 about 110. A later spec PR adds the removal of the RunPod fallback, the named types of the composition root and the test voices.

---

### 26.1 No Person Variable

**Goal:** Remove `needs_speaker` and the `person` template variable. No intent sets them since sub-phase 15.7 is removed, so they have no use.

- **Implements:** G10. **Depends on:** 25.2.
- **Files:** modify `src/domain/catalog.rs`, `src/domain/responses.rs`, `src/domain/learn.rs`.

**Model.**

- `Intent` loses `needs_speaker`. `Intent` has `deny_unknown_fields`, so an intent with `needs_speaker` does not load. No intent of `intents.toml` has it, and `learn::intent` no longer sets it.
- `variables` (sub-phase 4.2) no longer gives `person`. `check_slots` (sub-phase 3.2b) no longer counts `person` as a built-in. Thus the built-ins of an intent template are `area`, `entity` and `response`.
- This replaces the statements about `needs_speaker` and `person` in sub-phases 3.2b, 4.2 and 15.7.

**Acceptance criteria.**

- AC-26.1-1: When a template of an intent uses a variable that is not a built-in or a tagged slot, also `person`, `validate_catalog` returns an error that contains the variable. This replaces AC-11.2-2.
- AC-26.1-2: When a template of an intent pool uses a variable that is not a built-in or a slot of the intent, also `person` in the pool of `fan_on`, `validate_pools` returns an error with the pool and the variable. This replaces AC-11.2-3.

**Proofs.**

- P-26.1-1, P-26.1-2. Evidence: test. Argument: `check_slots` and `variables` insert only the tagged slots and the built-ins (P-11.2-2, P-11.2-3), and `person` is no longer a built-in.

---

### 26.2 One Catalog Lookup

**Goal:** Add `Catalog::intent`, which finds the intent of a name, and use it at each lookup of an intent by its name. The same search then has one function instead of about 15 copies.

- **Implements:** G10. **Depends on:** 26.1.
- **Files:** modify `src/domain/catalog.rs`, `src/domain/decide.rs`, `src/domain/responses.rs`, `src/app/conversation.rs`, `src/domain/select.rs` (tests only), `src/app/training.rs` (tests only), `src/app/background.rs` (tests only).

**Model.**

- `Catalog::intent(&self, name: &str) -> Option<&Intent>`: the first intent of `self.intents` whose `name` is `name`, else `None`.
- `decide` calls it. The private `intent_index` of `src/domain/decide.rs` goes, and the spec function `cataloged` moves to `src/domain/catalog.rs`.
- Each search of `src/` for an intent by its name calls `Catalog::intent`: in `src/app/conversation.rs` (`playing`, `prefetched`, `prefetched_fetch`, the pool of a reply, the title of a pool and the dialog lookup), `variables` in `src/domain/responses.rs`, and the tests. A search by another field, for example `title` or `kind`, does not change.
- The behavior does not change, so the tests of the callers do not change.

**Acceptance criteria.**

- AC-26.2-1: When the catalog of `intents.toml` gets `lights_on`, `Catalog::intent` gives the intent `lights_on`. When it gets `no_such_intent`, it gives `None`.

**Proofs.**

- P-26.2-1. Ensures: `Some(intent)` is the intent of `self.intents` at the first index whose name is `name`. `None` means `!cataloged(*self, name@)`. Argument: one pass over `self.intents`, with the loop invariant of `intent_index`, which the catalog check of `decide` uses (P-4.5-12): no intent before the index has the name.

---

### 26.3 One Saved Row Port

**Goal:** Merge the ports `TimerStore` and `MuteStore` into one generic port. Both load and save one JSON row of `jarvis.db`, so one port, one adapter part and one fake are enough.

- **Implements:** G10, G25, G26. **Depends on:** 26.2.
- **Files:** modify `src/ports.rs`, `src/adapters/sqlite.rs`, `src/testing/fakes.rs`, `src/app/timers.rs`, `src/app/mute.rs`, `src/app/conversation.rs`, `src/app/speech.rs`.

**Model.**

- `RowStore<T>`: `load() -> Result<T>` gives the saved value, or `T::default()` when no row is saved. `save(&T) -> Result<()>` replaces the saved value. It replaces `TimerStore` (sub-phase 19.8) and `MuteStore` (sub-phase 20.9).
- `TimerDesk` holds a `RowStore<Timers>`, and `MuteDesk` holds a `RowStore<Vec<Mute>>`.
- The SQLite adapter implements `RowStore<Timers>` on the table `timers` and `RowStore<Vec<Mute>>` on the table `mutes`, with one generic load and one generic save. The tables, the row `id = 0` and the JSON record do not change, so an existing `jarvis.db` keeps its timers and mutes.
- `FakeRowStore<T>` replaces `FakeTimerStore` and `FakeMuteStore`. It keeps the last saved value and can fail `save`. The criteria of phases 19 and 20 that name `FakeTimerStore` or `FakeMuteStore` now mean `FakeRowStore`, and their tests do not change otherwise.

**Acceptance criteria.**

- AC-26.3-1: When the adapter saves a timer table with two entries and two mutes, and a new adapter on the same database file loads them, both are equal. With no rows, `load` gives an empty table and no mutes. The saves and loads do not change the interactions. This replaces AC-19.8-1, AC-19.8-2 and AC-20.9-1.

**Proofs.**

- P-26.3-1. Evidence: test.

---

### 26.4 Discovered Speakers Only

**Goal:** Remove the `[[people]]` and `[[satellites]]` overrides of discovery. The people, the trackers and the presence sensors then come only from the HA registries.

- **Implements:** G12. **Depends on:** 26.3.
- **Files:** modify `src/domain/speaker.rs`, `src/app/conversation.rs`, `src/testing/fakes.rs`, `src/lib.rs`, `jarvis.toml`.

**Model.**

- `PersonTrackers` and `Satellite` go from `src/domain/speaker.rs`, and their contracts go from `src/domain/contracts.rs`. `Config` and `Speakers` lose `people` and `satellites`.
- `trackers(cache, person)`, `presence_sensors(cache, device)` and `occupied(cache, device)` lose the parameter `configured` and its clauses.
- `signals(cache, device, area, voice)` loses `overrides` and `presence`. The proximity of a person is `proximity(cache, trackers(cache, person), area)`. `entry_of` and the spec function `unlisted` go. `trackers_of`, `near` and `reads` lose `overrides`. `Conversation::signals` no longer needs the satellite entity.
- `discovery_report(cache)` loses `overrides` and `satellites`.
- The tests of AC-15.1-3, AC-15.1b-3 and AC-15.1-4 go, and so does the `configured` case of the test of AC-15.2-2. The test of AC-15.2b-1 uses no override, so the Bedroom line has no presence sensor and `person.louis` has no tracker.
- `jarvis.toml` loses the commented `[[people]]` and `[[satellites]]` entries.

**Acceptance criteria.**

- AC-26.4-1: When `jarvis.toml` has a `[[people]]` entry or a `[[satellites]]` entry, `Config::parse` returns an error that names `people` or `satellites`. This replaces AC-15.1-3, AC-15.1b-3 and AC-15.1-4.

**Proofs.**

- P-26.4-1. Evidence: test. The error comes from `deny_unknown_fields` (P-1.1-3 to P-1.1-5).

---

### 26.5 Commands on the Playing Speakers

**Goal:** Make the shuffle commands act on all playing speakers, as "stop the music" does, and delete the choice of one playing player. One rule and one function then choose the targets of both commands.

You approved this rule for phase 26: "turn on shuffle" and "turn off shuffle" change each speaker that plays in the area of the area slot, else in the house. This is the rule of `music_pause` (phase 25). It replaces the rule of phase 22: the speaker of the room of the satellite, else the player that started most recently.

- **Implements:** G3, G9. **Depends on:** 26.4.
- **Files:** modify `src/domain/select.rs`, `src/domain/decide.rs`, `src/app/conversation.rs`, `README.md` (the shuffle commands change all playing speakers, `CLAUDE.md` workflow item 15).

**Model.**

- `Conversation::playing` gives `on_all_playing` (sub-phase 25.1) each clear prediction whose top intent is `music_pause` or has the service `media_player.shuffle_set`. `on_all_playing` then targets `playing_players` (sub-phase 25.1), or gives `None` for an area slot that names no area and not the house, and `decide` keeps the group rule (sub-phase 18.15b).
- `Conversation::decided` checks `is_clear` once. The bare resume (sub-phase 21.2) and `playing` run only for a clear prediction, as before.
- `on_playing` goes from `src/domain/decide.rs`. `playing_player` and `is_ahead` go from `src/domain/select.rs`, with the spec functions `ahead`, `foremost` and `heads`, the lemma `lemma_overtakes`, and each spec function and lemma that only they use. `standing` gives only the place in `area`, because no code reads the `last_updated` of a playing player.
- The tests of AC-22.1-1 to AC-22.1-7 go. AC-22.1-8 does not change.
- The pools of `shuffle_on` and `shuffle_off` use only `address`, as the pool of `music_pause` does, so `responses.toml` does not change.

**Acceptance criteria.**

- AC-26.5-1: With the test intent of AC-22.1-6 and a prediction with no slots, when only `media_player.carson_kitchen` is `playing` and the request is from the Office, `on_all_playing` gives `Reply` with the text "Shuffle is on." and the call `media_player.shuffle_set` with the target `media_player.carson_kitchen` and the data `{ shuffle: true }`, with `true` as a boolean. When no speaker is `playing`, it gives `Reply` from the pool `nothing_playing` with no call. This replaces AC-22.1-6 and AC-22.1-7.
- AC-26.5-2: When `FakeClassifier` gives `shuffle_off` on the Kitchen satellite, and `media_player.carson_kitchen` is `playing` with `last_updated` 12:00 and `media_player.carson_office` with 12:05, `handle` returns "Shuffle is off.". `FakeHome` records one call `media_player.shuffle_set` with the target `media_player.carson_kitchen` and `media_player.carson_office`, in this order, and `{ shuffle: false }`. For a request with no satellite, the call is the same. This replaces AC-22.2-2.

**Proofs.**

- P-26.5-1. Argument: the prediction has no area slot, so `on_all_playing` targets `playing_players` of the house, or gives the `nothing_playing` reply with no call (P-25.1-3, P-25.1-6). The boolean of the data comes from one `{{ expression }}` (P-4.5d-1).
- P-26.5-2. Argument: the use case gives a clear prediction of an intent with the service `media_player.shuffle_set` to `on_all_playing`, which does not read `request.area` (P-25.1-3). The targets are in the order of the entities of the hot cache (P-25.1-1). The reply comes before the call (P-4.8-1).

---

### 26.6 Fixed Configuration Names

**Goal:** Replace the configuration fields that never change with constants: the names of the secret variables, `ha.ping_interval_s`, `web.page_size`, `habits.save_interval_s` and `asr.hotwords`. `jarvis.toml`, `Config` and its checks then get shorter.

- **Implements:** G10. **Depends on:** 26.5.
- **Files:** modify `src/lib.rs`, `src/adapters/ha.rs`, `src/adapters/web.rs`, `src/adapters/sherpa.rs`, `src/adapters/plex.rs` (tests only), `jarvis.toml`, `README.md` (the fixed variable names, `CLAUDE.md` workflow item 15).

**Model.**

- `Secrets::resolve` reads fixed variables: `HA_TOKEN`, `OPENAI_API_KEY` and `JARVIS_WEB_TOKEN`, `PLEX_TOKEN` when `[plugins.plex]` is set, and `MQTT_USERNAME` and `MQTT_PASSWORD` when `[mqtt]` is set. These are the names of the `jarvis.toml` of the repository, so the environment file of the GPU host does not change. `Config` loses `ha.token_env`, `openai.api_key_env`, `web.token_env`, `plugins.plex.token_env`, `mqtt.username_env` and `mqtt.password_env`. The three `*_env` fields of `[train.runpod]` go with the RunPod fallback. This replaces the `*_env` fields of sub-phases 1.1, 1.2, 7.1, 12.8b, 12.9h and 18.11. AC-1.2-1 to AC-1.2-3 do not change.
- `PING_INTERVAL` (30 s) in `src/adapters/ha.rs` replaces `ha.ping_interval_s` (sub-phase 2.4c). `PAGE_SIZE` (50) in `src/adapters/web.rs` replaces `web.page_size` (sub-phase 12.8b). `HABITS_SAVE_INTERVAL` (300 s) in `src/lib.rs` replaces `habits.save_interval_s` (sub-phase 11.4b). `durations` loses the two intervals.
- `asr.hotwords` is true in each configuration, so it goes (sub-phase 18.17). The second pass always loads with `modified_beam_search` and `hotwords_score`. `run` starts the hotword refresh when `asr.second_pass_dir` is set. The tests of AC-18.17-5 to AC-18.17-7 no longer set `hotwords`, and their criteria do not change.
- The tests of AC-1.1-3 and AC-1.1-4 use `ha.url` in place of `ha.token_env`. The tests of AC-12.9d-3 and AC-12.9e-3 do not change: `edit` refuses `ha.token_env`, because it is not in `FIELDS`.

**Acceptance criteria.**

- AC-26.6-1: When `jarvis.toml` has one of the removed fields, for example `token_env` in `[ha]`, `page_size` in `[web]` or `hotwords` in `[asr]`, `Config::parse` returns an error that names the field, for each removed field.
- AC-26.6-2: When the hotword list is empty, the normalized second-pass text of `speech("play radiohead")` is "play radio head". This replaces AC-18.17-4. If the text is different, a spec PR changes the phrase before the code.

**Proofs.**

- P-26.6-1. Evidence: test. The error comes from `deny_unknown_fields` (P-1.1-3 to P-1.1-5).
- P-26.6-2. Evidence: test. The text comes from the model file (`02-rules.md` section 5, rule 5).

## Field Log

These steps are not tests and gate nothing. Use the Office satellite. Install each release that has one of these sub-phases.

1. After sub-phase 26.4, read the discovery report in the log of the `jarvis` unit. Make sure that each satellite line names its presence sensors and each person line names the trackers. When a satellite line has no presence sensor, set the device class of its presence sensor to `occupancy` in HA.
2. After sub-phase 26.5, play music in the Kitchen and in the Office. In the Office, say "Hey Jarvis, turn off shuffle". Make sure that the queues of both speakers show shuffle off.
3. After sub-phase 26.6, make sure that the `jarvis.toml` of the GPU host has no removed field and that the environment file of the unit sets the fixed variables. Make sure that Jarvis starts and that the status is `online`.
