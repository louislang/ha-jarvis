# Phase 26: Simplification

This phase deletes or merges code and configuration. It adds no capability. Each remaining acceptance criterion still holds, except a criterion that a sub-phase replaces. Each sub-phase removes more lines than it adds. The work order follows the phase index (`00-overview.md` section 2), so this phase comes after phase 25.

You approved the cuts of this phase after a survey of `main` at 3b091e0. These parts stay, because the survey found no simpler form: `sherpa-cuda.config`, the gates of `xtask`, the benchmarks, the Quint models of the stateful parts and the ports with one use.

You later approved the removal of the RunPod fallback (sub-phases 26.7 to 26.11) and the Supertonic test voices (sub-phase 26.12). The tuple types of `src/lib.rs` stay: named structs need a doc comment for each field, so they add lines.

Only sub-phase 26.8 changes a stateful rule. It changes `training.qnt`, `composed.qnt` and their drivers in the same PR (`02-rules.md` section 4, rule 7). `intents.toml` and `responses.toml` do not change, so `catalog_hash` does not change, and no training run is necessary. `Config` uses `deny_unknown_fields` (sub-phase 1.1). Thus a `jarvis.toml` with a field that sub-phase 26.4, 26.6 or 26.10 removes does not start. The `jarvis.toml` of the repository loses the field in the same PR.

Estimates of the changed lines: 26.1 about 30, 26.2 about 110, 26.3 about 150, 26.4 about 280, 26.5 about 290, 26.6 about 110, 26.7 about 140, 26.8 about 270, 26.9 about 250, 26.10 about 290, 26.11 about 140, 26.12 about 90.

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
- **Files:** modify `src/domain/speaker.rs`, `src/app/conversation.rs`, `src/testing/fakes.rs`, `src/lib.rs`, `jarvis.toml`, `README.md`.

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

- `Secrets::resolve` reads fixed variables: `HA_TOKEN`, `OPENAI_API_KEY` and `JARVIS_WEB_TOKEN`, `PLEX_TOKEN` when `[plugins.plex]` is set, and `MQTT_USERNAME` and `MQTT_PASSWORD` when `[mqtt]` is set. These are the names of the `jarvis.toml` of the repository, so the environment file of the GPU host does not change. `Config` loses `ha.token_env`, `openai.api_key_env`, `web.token_env`, `plugins.plex.token_env`, `mqtt.username_env` and `mqtt.password_env`. The three `*_env` fields of `[train.runpod]` go in sub-phase 26.10. This replaces the `*_env` fields of sub-phases 1.1, 1.2, 7.1, 12.8b, 12.9h and 18.11. AC-1.2-1 to AC-1.2-3 do not change.
- `PING_INTERVAL` (30 s) in `src/adapters/ha.rs` replaces `ha.ping_interval_s` (sub-phase 2.4c). `PAGE_SIZE` (50) in `src/adapters/web.rs` replaces `web.page_size` (sub-phase 12.8b). `HABITS_SAVE_INTERVAL` (300 s) in `src/lib.rs` replaces `habits.save_interval_s` (sub-phase 11.4b). `durations` loses the two intervals.
- `asr.hotwords` is true in each configuration, so it goes (sub-phase 18.17). The second pass always loads with `modified_beam_search` and `hotwords_score`. `run` starts the hotword refresh when `asr.second_pass_dir` is set. The tests of AC-18.17-5 to AC-18.17-7 no longer set `hotwords`, and their criteria do not change.
- The tests of AC-1.1-3 and AC-1.1-4 use `ha.url` in place of `ha.token_env`. The tests of AC-12.9d-3 and AC-12.9e-3 do not change: `edit` refuses `ha.token_env`, because it is not in `FIELDS`.

**Acceptance criteria.**

- AC-26.6-1: When `jarvis.toml` has one of the removed fields, for example `token_env` in `[ha]`, `page_size` in `[web]` or `hotwords` in `[asr]`, `Config::parse` returns an error that names the field, for each removed field.
- AC-26.6-2: When the hotword list is empty, the normalized second-pass text of `speech("play radiohead")` is "play radio head". This replaces AC-18.17-4. If the text is different, a spec PR changes the phrase before the code.

**Proofs.**

- P-26.6-1. Evidence: test. The error comes from `deny_unknown_fields` (P-1.1-3 to P-1.1-5).
- P-26.6-2. Evidence: test. The text comes from the model file (`02-rules.md` section 5, rule 5).

---

### 26.7 No RunPod Wiring

**Goal:** Stop the build of the RunPod trainer in `run` and the read of its keys. Training then runs only on the local device, and Jarvis needs no RunPod account.

- **Implements:** G10, G16. **Depends on:** 26.6.
- **Files:** modify `src/lib.rs`, `src/testing/e2e.rs` (the `start_app` call), `README.md` (training runs only on the local device and needs no RunPod variable, `CLAUDE.md` workflow item 15).

**Model.**

- `run` no longer builds `RunPodTrainer`. `trigger` gives the training run no RunPod `Trainer`: the field `runpod` of `Training` is `None` until sub-phase 26.8 deletes it. The tuple types of the composition root lose the RunPod trainer, and `Remotes` goes.
- `Secrets` loses `runpod`, and `RunPodKeys::resolve` goes. Thus `Secrets::resolve` reads no RunPod variable, also when `[train.runpod]` is set.
- `RunPodTrainer`, `RunPodConfig` and `RunPodKeys` stay public until sub-phase 26.10, so they are not dead code.

**Acceptance criteria.**

- AC-26.7-1: When `[train.runpod]` of `jarvis.toml` is set without `# ` and no RunPod variable is set, `Secrets::resolve` succeeds. This replaces AC-13.8c-1 and AC-13.8c-2.

**Proofs.**

- P-26.7-1. Evidence: test.

---

### 26.8 No Training Fallback

**Goal:** Remove the RunPod attempt from the training run, from its Quint models and from their conformance drivers. A failed local attempt then ends the run.

- **Implements:** G16, G19. **Depends on:** 26.7.
- **Files:** modify `src/app/training.rs`, `src/lib.rs`, `src/testing/fakes.rs`, `src/testing/e2e.rs`, `quint/training.qnt`, `quint/composed.qnt`.
- **Quint:** `training.qnt` and `composed.qnt` (conformance).

**Model.**

- `Training` loses `runpod`. Step 3 of the run (sub-phase 13.10e) loses its step 6: the run continues with the result of the local `Trainer`. `FakeRunPodTrainer` goes.
- `training.qnt`: `Run` is `Idle | Local`. `RUNPOD`, `attempts`, `initWith`, `initLocal`, `initRunPod`, `runpodDone`, `runpodFail` and the events `RunpodDone` and `RunpodFail` go. `init` starts with no run and no changes. `localFail` always ends the run with a failure. `FallbackOnce` goes, because a run has one attempt. The other five invariants do not change.
- `composed.qnt`: `training` starts with `init`, `swap(v, a)` applies `localDone(a)`, and `runpodFail` goes. A local run starts only when no request is in `Listening` or `Handling`, and `handle` is not enabled during the pause (sub-phase 16.3). Thus no swap occurs while a request is in `Handling`.
- The driver of `training.qnt` and the system driver lose the RunPod trainer, its gate and the run state `RunPod`. The driver of `training.qnt` replays the traces from `init`.
- The tests of AC-13.10-1, AC-13.10-2 and AC-13.10b-2 go. AC-13.10e-1 and AC-13.10g-1 lose their `FakeRunPodTrainer` part, and their other parts do not change. The test of AC-16.2b-2 keeps the local swap between `commit` and `handle`, and loses the RunPod swap between `handle` and the reply.
- This replaces the RunPod parts of sub-phases 3.5, 13.4, 13.9c, 13.10, 13.10e, 13.10g, 13.10b, 16.3, 16.4 and 16.4b.

**Acceptance criteria.**

- AC-26.8-1: When the process trainer returns an error, the old classifier stays and the log names the local error. This replaces AC-13.10-3.
- AC-26.8-2 [Quint]: `OneRun`, `SwapWithinMargin`, `CountResetsAfterRun`, `FailureKeepsModel` and `PauseOnlyLocal` hold in simulation and to 10 steps in `quint verify`. This replaces AC-13.4-2.
- AC-26.8-3: When `quint-connect` replays 100 traces of `training.qnt` from `init`, the run state, the change count, the accuracy of the active model and `paused` match the model after each step. This replaces AC-13.9c-5, AC-13.10-4 and AC-13.10e-4.

**Proofs.**

- P-26.8-1. Requires: `FailureKeepsModel`. Argument: the run returns the error of the local `Trainer` before the load and the swap, so the classifier does not change. The trigger logs the error (sub-phase 13.9c).
- P-26.8-2. Argument: the arguments of P-13.4-2 for the five invariants do not use the RunPod actions. For `FailureKeepsModel`, `localFail` is the only failure action, and it writes neither `modelAcc` nor `swaps`. Evidence: model check.
- P-26.8-3. Evidence: test.

---

### 26.9 No RunPod Adapter Tests

**Goal:** Delete the tests of `RunPodTrainer` and its mock RunPod server. No code uses the adapter after sub-phase 26.8, and sub-phase 26.10 can then delete it in a PR of 400 lines or fewer.

- **Implements:** G10. **Depends on:** 26.8.
- **Files:** modify `src/adapters/runpod.rs` (tests only).

**Model.**

- The test block of `src/adapters/runpod.rs` goes: the tests of AC-13.8b-1 to AC-13.8b-6 and AC-13.8c-3, the mock RunPod server and the `InMemory` volume. These criteria no longer apply.
- `RunPodTrainer` stays public, so it is not dead code.

**Acceptance criteria.** This sub-phase changes no behavior, so it adds no criterion. The required checks are the evidence.

---

### 26.10 No RunPod Adapter

**Goal:** Delete `RunPodTrainer`, `[train.runpod]` and the `object_store` crate. `Trainer` then has one production adapter, as the other ports have.

- **Implements:** G10, G16. **Depends on:** 26.9.
- **Files:** delete `src/adapters/runpod.rs`. Modify `src/lib.rs`, `Cargo.toml`, `jarvis.toml`, `docs/spec/01-architecture.md` (the row of `src/adapters/runpod.rs` in section 8).

**Model.**

- The module `runpod` goes from `src/lib.rs`. `TrainConfig` loses `runpod`, and `RunPodConfig` and `RunPodKeys` go. Thus the three `*_env` fields of `[train.runpod]` (sub-phase 26.6) go.
- `jarvis.toml` loses the commented `[train.runpod]` section.
- `Cargo.toml` loses `object_store`, because no other code uses it.
- This replaces sub-phases 13.8b and 13.8c, and the `[train.runpod]` parts of sub-phases 12.9d and 18.11.

**Acceptance criteria.**

- AC-26.10-1: When `jarvis.toml` has a `[train.runpod]` section, `Config::parse` returns an error that names `runpod`. This replaces AC-26.7-1.

**Proofs.**

- P-26.10-1. Evidence: test. The error comes from `deny_unknown_fields` (P-1.1-3 to P-1.1-5).

---

### 26.11 No Training Image

**Goal:** Delete the RunPod handler of `train/train.py`, `train/Dockerfile` and the release job `train-image`. A release then publishes only the binaries, and the training script needs no `runpod` package.

- **Implements:** G10, G16, G17. **Depends on:** 26.10.
- **Files:** delete `train/Dockerfile`. Modify `train/train.py`, `train/test_train.py`, `train/pyproject.toml`, `.github/workflows/release.yml`, `xtask/src/gates.rs`, `docs/spec/01-architecture.md` (the row of `train/Dockerfile` in section 8).

**Model.**

- `train.py` loses `handle`, `VOLUME`, the `runpod` import and the `--serve` branch of `main`. `main` only trains on the set file of its arguments.
- `train/pyproject.toml` loses the `runpod` package and its `mypy` override.
- `release.yml` loses the job `train-image`.
- The tests of AC-13.8-1, AC-3.10-1 and AC-3.10-2 go, with the fake `docker` of AC-3.10-2.
- This replaces sub-phases 3.10 and 13.8, and the training image of sub-phase 0.14.

**Acceptance criteria.**

- AC-26.11-1: When `release.yml` is parsed, its jobs are exactly `ci`, `build` and `release`. This replaces AC-3.10-1 and AC-3.10-2.

**Proofs.**

- P-26.11-1. Evidence: test (a structure test of `release.yml` in `xtask/src/gates.rs`).

---

### 26.12 Supertonic Test Voices

**Goal:** Speak the voice profile tests with two voices of the Supertonic TTS model, and delete the VITS test voice. `just models` then downloads one model less, and the speaker tests use the TTS model of Jarvis.

- **Implements:** G10, G12. **Depends on:** 26.11.
- **Files:** modify `src/adapters/sherpa.rs` (tests only), `justfile`, `xtask/src/gates.rs`.

**Model.**

- Measure first. On the CPU, enroll voice 6 (the `[tts].voice` of `jarvis.toml`) with "turn on the kitchen lights" in a profile. Then measure the similarity to the profile of each of the ten voices of `voice.bin` with "what is the weather like today". The margin holds when voice 6 gives more than `speaker.voice_threshold` + 0.1, and the least similar other voice gives less than `speaker.voice_threshold` - 0.1.
- When the margin does not hold, the PR keeps the VITS voice and changes no code. It adds the measured similarities to the field log of this phase. AC-26.12-1 to AC-26.12-3 then do not apply, and AC-15.3-1, AC-15.3b-1 and AC-15.3b-2 do not change.
- When the margin holds, the tests of AC-15.3b-1 and AC-15.3b-2 speak with `SupertonicTts` (sub-phase 9.3) of the `[tts]` of `jarvis.toml` on the CPU, with the voice of each speaker. The test names the least similar voice of the measurement. The phoneme texts and the VITS configuration go. `SupertonicTts` gives the same samples in each run (AC-9.3-4), so the similarities do not change between runs.
- `test_voice_sums` and its fetch go from the `justfile`. The test of AC-15.3-1 checks only `speaker_sums`. This replaces the test voice of sub-phase 15.3.

**Acceptance criteria.**

- AC-26.12-1: When a profile has voice 6 with "turn on the kitchen lights", voice 6 with "what is the weather like today" has a similarity of more than `speaker.voice_threshold` + 0.1. This replaces AC-15.3b-1.
- AC-26.12-2: With the same profile, the least similar other voice with "what is the weather like today" has a similarity of less than `speaker.voice_threshold` - 0.1. This replaces AC-15.3b-2.
- AC-26.12-3: When `just models` has run, the speaker model exists in `models/` with the SHA-256 that the recipe lists. This replaces AC-15.3-1.

**Proofs.**

- P-26.12-1 to P-26.12-3. Evidence: test. The similarities come from the model files (`02-rules.md` section 5, rule 5).

## Field Log

These steps are not tests and gate nothing. Use the Office satellite. Install each release that has one of these sub-phases.

1. After sub-phase 26.4, read the discovery report in the log of the `jarvis` unit. Make sure that each satellite line names its presence sensors and each person line names the trackers. When a satellite line has no presence sensor, set the device class of its presence sensor to `occupancy` in HA.
2. After sub-phase 26.5, play music in the Kitchen and in the Office. In the Office, say "Hey Jarvis, turn off shuffle". Make sure that the queues of both speakers show shuffle off.
3. After sub-phases 26.6 and 26.10, make sure that the `jarvis.toml` of the GPU host has no removed field and that the environment file of the unit sets the fixed variables. Make sure that Jarvis starts and that the status is `online`.
4. After sub-phase 26.11, delete the RunPod endpoint, the network volume, the S3 API key and the `jarvis-train` image in GitHub Container Registry, if they exist.

On 2026-12-25, sub-phase 26.12 measured the margin on the MacBook CPU, at d138b72. The profile has voice 6 with "turn on the kitchen lights". Each voice speaks "what is the weather like today". `speaker.voice_threshold` is 0.6.

| Voice | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 |
|---|---|---|---|---|---|---|---|---|---|---|
| Similarity | 0.245 | 0.382 | 0.258 | 0.534 | 0.331 | 0.280 | 0.309 | 0.886 | 0.408 | 0.262 |

Voice 6 gives 0.309, which is not more than 0.7, so the margin does not hold. The VITS test voice stays, and AC-15.3-1, AC-15.3b-1 and AC-15.3b-2 do not change.
