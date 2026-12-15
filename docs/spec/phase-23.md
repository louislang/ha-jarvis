# Phase 23: Wake Word Carson

This phase changes the wake word of the satellites from "Hey Jarvis" to "Carson". The satellites detect the wake word on the device with microWakeWord, so detection stays outside Jarvis (`00-overview.md` section 1.7). Jarvis adds only a record mode: it records the clips of the wake word through the satellites and exports them for the trainer. The trainer, the firmware change and the measurement are steps of the field log. The work order follows the phase index (`00-overview.md` section 2), so this phase comes after phase 22.

You chose these rules (2026-11-23 and 2026-12-12):

- The wake word is the bare word "Carson", not "Hey Carson". You accept more false wakes, because "Carson" is a common name, and "Downton Abbey" on the TV says it.
- The model is a microWakeWord model on the four Satellite1 devices. It is trained on the voices of the two people of the house, about 100 clips each, and on negatives.
- The clips are recorded through the satellites, not on a phone or in a browser, so that the audio matches what the device hears. In the Jarvis tab, you pick a satellite and a person and start a session. Jarvis opens the microphone of the satellite with the Ask (`01-architecture.md` decision 17) and a short prompt. It keeps the audio of each answer as one clip, and it does not act on the answer as a request. The clips are in SQLite in `jarvis.db`, not in a new data file. A command exports the clips as WAV files for the trainer.
- The training uses the current 2-mic firmware of the satellites. The 4-mic beamforming firmware does not exist, so this phase does not wait for it. Jarvis keeps the clips, so a later retrain is possible.
- The training runs on the GPU host with the NVIDIA Docker microWakeWord trainer of TaterTotterson, while Jarvis is stopped. A training run and live Jarvis never share the GPU. Jarvis does not run Docker and has no wake word code.
- You flash the satellites from the ESPHome dashboard: first one satellite, then the other three.
- After the rollout, you measure the misses and the false wakes for each day.

**Clip sessions.** A clip session belongs to one satellite and one person. It starts in the Jarvis tab. Jarvis then asks "Say the wake word." on the satellite through its announce queue (sub-phase 10.4). The satellite plays the prompt and listens without the wake word. HA sends the audio to the STT of Jarvis and the transcript to `handle`. `handle` finds the live session of the satellite and keeps the correlated utterance (sub-phase 12.1b) as a clip with the person. It returns empty text, which the satellite does not speak, and Jarvis asks again. The prompt does not contain "Carson", so that after the rollout the satellite cannot wake on its own prompt. A session ends at a cancel phrase of `dialog.cancel` ("stop"), at the Stop button, at a failed ask, or when no answer comes within `dialog.timeout_s` after the end of an ask. A session answer never goes to System One or System Two. It does not open or close a dialog, it does not count in the habits, it gets no voice identification, and the interaction log gets no record of it.

**Audio of an answer.** The speech use case keeps each pushed sample from `audio-start` to the commit, and the utterance has all of them (sub-phase 12.1b). It trims nothing. Thus a clip has all of the audio that HA sends for the answer: the silence before the word, the word, and about `endpoint_ms` of silence after it. The trainer trims the clips with its own voice activity detection. The code of Jarvis cannot tell what HA and the satellite send before the first chunk. For `start_conversation`, the satellite plays the prompt and then starts a pipeline run at the STT stage. The ESPHome voice assistant buffers its microphone from the start of the run until HA starts the run, and HA sends the audio to the STT provider from the first chunk. The satellite plays no sound when it starts to listen: the Satellite1 configuration plays its wake sound only in `on_wake_word_detected`. Thus speech that starts before the prompt ends is lost. The simplest reading is that a clip holds the whole word when the person speaks after the prompt ends. Step 1 of the field log checks this on the GPU host before the code of sub-phase 23.1. The check needs no new code, because an answer to the question "Which room?" is already logged with its audio (sub-phase 12.6d).

**Channel mismatch.** The XMOS chip of the Satellite1 sends two channels to the ESP32. Channel 0 has AEC, interference cancellation (IC), noise suppression (NS) and AGC, and the voice assistant sends it to HA (`va_microphone_source`, `channels: 0`). Channel 1 has AEC, IC and NS without AGC, and the wake word model hears it (`wake_word_microphone_source`, `channels: 1`, `gain_factor: 6`). Thus the clips have AGC, and the model on the device hears audio without AGC. The AGC changes the level of the audio and compresses its loud parts. The microWakeWord features normalize the energy of each frequency band, and the trainer changes the gain of the samples. Jarvis accepts the mismatch for the first model. If the misses of step 6 of the field log are too many, the smallest fix is a firmware configuration change for the recording only: `va_microphone_source` reads channel 1 with `gain_factor: 6`. Then you record new clips and train again. That change is not part of this phase.

**State.** A clip session lives across several requests, but it has no Quint model. All sessions are in one map of `ClipDesk` under one lock. Each event (start, ask result, answer, stop) is one step under that lock. The safety rule is one guard at the start of `handle`: an answer in a live session returns before the dialog, the prediction and the dispatch. A session has no timer task: `answer` and `view` check the timeout when they run. An ask of an ended or replaced session does not run, because each ask carries the number of its session and its turn. The worst failure is one extra prompt, or one normal request that becomes a clip while you record on that satellite. Neither changes the house. The sessions are in memory only, so a restart of Jarvis ends them. `01-architecture.md` section 13 does not list the clip sessions (G19).

As one sub-phase, the work with its tests changes about 1100 lines, which is more than the limit of 400 (`02-rules.md` section 7.1, rule 8). Thus 23.1 has the clip store (about 150 lines), 23.1b has the session desk (about 390 lines), 23.2 has the prompts and the `handle` branch (about 250 lines), 23.3 has the Jarvis tab (about 320 lines), and 23.4 has the export command (about 170 lines). The phase adds no domain function, except one more required pool in `validate_pools`.

---

### 23.1 Clip Store

**Goal:** Add the `ClipStore` port and its SQLite table. Sub-phase 23.1b then keeps each answer of a clip session as a clip in `jarvis.db`.

- **Implements:** G27. **Depends on:** 22.3.
- **Files:** modify `src/ports.rs`, `src/adapters/sqlite.rs`, `src/testing/fakes.rs`.

**Model.**

- `Clip { time, satellite: EntityId, person: EntityId, transcript }` in `src/ports.rs`. `ClipStore::add(clip, audio) -> Result<()>`. The audio is 16-bit mono PCM at 16 kHz, as in the interaction log.
- The only production adapter is the SQLite adapter of the interaction log, as for `TimerStore` (sub-phase 19.8). Migration step 6 adds the table `clips (id INTEGER PRIMARY KEY, time INTEGER NOT NULL, satellite TEXT NOT NULL, person TEXT NOT NULL, transcript TEXT NOT NULL, audio BLOB NOT NULL)`. `add` inserts one row in `spawn_blocking` (decision 29), and SQLite gives the next `id`. `prune` (sub-phase 12.5b) does not change the table, so the clips stay for a later retrain.
- `FakeClipStore` in `src/testing/fakes.rs` keeps the added clips and their audio, and can fail `add`.
- Nothing calls `ClipStore` before sub-phase 23.1b. The port and its adapter are public in the library, so they are not dead code.

**Acceptance criteria.**

- AC-23.1-1: When the SQLite adapter adds two clips and a new adapter on the same database file opens, the table `clips` has both rows with every field and the same samples. A database of schema version 5 migrates to version 6 and keeps the interactions, the timers and the mutes. After `prune` at a time 400 days later, both clips stay.

**Proofs.**

- P-23.1-1. Evidence: test.

---

### 23.1b Clip Sessions

**Goal:** Add `ClipDesk`, which keeps the clip sessions of the satellites and adds their answers to the `ClipStore` of sub-phase 23.1. Sub-phase 23.2 then gives the answers of a session to the desk.

- **Implements:** G27. **Depends on:** 23.1.
- **Files:** create `src/app/clips.rs`. Modify `src/lib.rs` (the module declaration).

**Model.**

- `ClipDesk::new(store, clock, timeout, cancel, prompts)`: `timeout` is `dialog.timeout_s`, and `cancel` is `dialog.cancel`. `prompts` is the sender of an unbounded channel of `Prompt { satellite, number, turn }`.
- A session: `person`, `number`, `turn`, `clips` (the number of stored clips) and `waiting: Option<Timestamp>`. `waiting` is `None` while its ask waits in the queue or runs, and else the time at which the ask ended. A session is live when `waiting` is `None`, or when the time of the clock minus `waiting` is `timeout` or less.
- `start(satellite, person)`: a new session of the satellite with the next number of the desk, `turn = 0`, `clips = 0` and `waiting = None`, in place of an earlier session of the satellite. It sends its prompt.
- `current(prompt) -> bool`: the session of the satellite has the number and the turn of `prompt`, and `waiting` is `None`.
- `asked(prompt, result)`: only when `current(prompt)`. A success sets `waiting` to the time of the clock. An error removes the session and logs a `warn` event.
- `answer(satellite, text, utterance: Option<Utterance>) -> Option<ClipAnswer>`:
  1. With no session of the satellite, the result is `None`. A session that is not live leaves, and the result is `None`.
  2. When `is_cancel(text, cancel)` (sub-phase 10.3) is true, the session leaves, and the result is `ClipAnswer::Cancelled`.
  3. Else, with an utterance, the desk adds the clip with the time of the clock, the satellite, the person, `text` and the audio of the utterance. A success adds 1 to `clips`. A failed `add` logs a `warn` event. Without an utterance, the desk logs an `info` event and stores nothing. Then `turn` adds 1, `waiting` becomes `None`, the desk sends the prompt of the new turn, and the result is `ClipAnswer::Next`.
- `stop(satellite)` removes the session of the satellite.
- Nothing calls `ClipDesk` before sub-phase 23.2. The application is public in the library, so the desk is not dead code.

**Acceptance criteria.**

- AC-23.1b-1: When `start` runs for the Kitchen satellite and `person.sam`, the channel gets one prompt for the Kitchen satellite. When `answer` then gets "Carson" with an utterance, `FakeClipStore` has one clip with the Kitchen satellite, `person.sam`, "Carson", the time of `FakeClock` and the samples of the utterance. The result is `Next`, and the channel gets a second prompt with the next turn.
- AC-23.1b-2: When `asked` gives a success at 12:00:00 and `timeout` is 15 s, `answer` at 12:00:15 stores a clip. Without that answer, `answer` at 12:00:16 gives `None`, and a later `answer` also gives `None`. While the prompt has no `asked`, `answer` stores a clip after any time.
- AC-23.1b-3: When the text is "stop", `answer` gives `Cancelled`, `FakeClipStore` has no clip, the channel gets no prompt, and the next `answer` gives `None`.
- AC-23.1b-4: When `stop` runs, or `asked` gives an error, the next `answer` for the satellite gives `None`. A satellite without a session gives `None`.
- AC-23.1b-5: When `start` runs again for the Kitchen satellite, the first prompt is not `current`, and its `asked` does not change `waiting` of the new session. After an `answer`, the prompt of the turn before it is not `current`.
- AC-23.1b-6: When the answer has no utterance, or `FakeClipStore` fails `add`, `answer` gives `Next`, `clips` does not change, and the channel gets the next prompt.

**Proofs.**

- P-23.1b-1, P-23.1b-3, P-23.1b-6. Argument: `answer` runs its steps in order under the lock of the desk. Step 2 checks `is_cancel` (P-10.3-1) before step 3 adds a clip or sends a prompt. Only step 3 sends a prompt, also after a failed `add` or without an utterance, and only a successful `add` changes `clips`.
- P-23.1b-2, P-23.1b-4. Argument: step 1 reads the live rule before the other steps. Only a successful `asked` sets `waiting`, and step 1 removes a session that is not live. `stop` and a failed `asked` remove the session.
- P-23.1b-5. Argument: each `start` takes a new number from the counter of the desk, and each `answer` of step 3 adds 1 to `turn`. `current` and `asked` compare both values.

---

### 23.2 Clip Prompts

**Goal:** Ask the prompts of the clip sessions on their satellites, and give each answer of a live session to `ClipDesk` before any other step of `handle`. A session then records one clip after the other, and Jarvis never acts on its answers.

- **Implements:** G27. **Depends on:** 23.1b.
- **Files:** modify `src/app/conversation.rs`, `src/domain/responses.rs`, `responses.toml`, `src/lib.rs`, `src/testing/fakes.rs`.

**Model.**

- The pool `clip_prompt` in `responses.toml`: "Say the wake word.". It does not contain "Carson", so that after the rollout the satellite cannot wake on the prompt. A pool that is not an intent pool uses no template variable (`01-architecture.md` section 9). `validate_pools` (sub-phase 4.2) also checks that the pool `clip_prompt` exists, and `valid_pools` states it.
- `Desks` gets `clips: Arc<ClipDesk>`. `run` makes the `ClipDesk` with the SQLite adapter, `dialog.timeout_s`, `dialog.cancel` and the sender of the prompt channel, and runs `Conversation::run_clips` with the receiver.
- `run_clips(prompts)` starts one task for each prompt. The task takes the current generation of the satellite and selects a text of `clip_prompt`. It does not record the use, so no backfill changes the pool. Then it runs `Home::ask` with the text through the announce queue of the satellite (sub-phase 4.9b), so the ask waits for `idle`. Before the call, the item checks `ClipDesk::current(prompt)`, and it makes no call when it is false. After the queue item ends, the task gives its result to `ClipDesk::asked`. An item that the queue drops ends with success, so the session then waits `timeout` for an answer.
- `handle` gives each request with a satellite to `ClipDesk::answer` after `hear`, with the correlated utterance of `hear`. `Some(Next)` returns `Handled` with empty text. `Some(Cancelled)` returns the reply from `cancelled`. Both return before `handle` takes the dialog, increases the generation, identifies the voice and routes. Thus the answer gets no prediction, no decision, no call, no habit count and no record. `None` keeps the steps of `handle` as before.
- A request without a satellite never reaches the desk.

**Acceptance criteria.**

- AC-23.2-1: When a session starts for the Kitchen satellite and `person.sam`, `FakeHome` records `ask` on the Kitchen satellite with "Say the wake word." after the hot cache shows the satellite `idle`, and not before.
- AC-23.2-2: When the user then says "Carson" on the Kitchen satellite and the utterance has its audio, `handle` returns empty text, and `FakeClipStore` has one clip of `person.sam` with that audio. `FakeClassifier` records no prediction, `FakeLog` has no interaction, and `FakeHome` records a second `ask` with "Say the wake word." and no service call.
- AC-23.2-3: When the user says "stop" on the Kitchen satellite during the session, `handle` returns "Okay.", `FakeClipStore` has no new clip, and `FakeHome` records no further `ask`.
- AC-23.2-4: When the Kitchen satellite has a session, "turn on the lights" on the Office satellite gets its System One reply, its call and its record. When no answer comes within 16 s after the end of the Kitchen ask, "turn on the lights" on the Kitchen satellite gets its System One reply, its call and its record.
- AC-23.2-5: When `ClipDesk::stop` runs while the ask waits in the queue for `idle`, `FakeHome` records no `ask` after the satellite becomes `idle`.
- AC-23.2-6: When `responses.toml` and `intents.toml` are read, `validate_pools` returns `Ok`. When the pool `clip_prompt` is missing, it returns `PoolError::Missing("clip_prompt")`.

**Proofs.**

- P-23.2-1, P-23.2-5. Requires: `AnnounceWhenIdle` (P-4.7-2). Argument: the ask is an item of the announce queue of the satellite, which waits for `idle` (P-4.9c-1). The item checks `current` before the call, and `stop` removes the session (P-23.1b-4).
- P-23.2-2, P-23.2-3. Argument: `handle` gives the request to `answer` after `hear` and before the dialog, the identification and `route`. Both `Some` arms return there. `answer` sends the next prompt only for `Next` (P-23.1b-1, P-23.1b-3).
- P-23.2-4. Argument: `answer` gives `None` for a satellite without a session and for a session that is not live (P-23.1b-2), and `None` keeps the steps of `handle`.
- P-23.2-6 (AC-23.2-6). Ensures: when `validate_pools` returns `Ok`, the pool `clip_prompt` exists. Argument: `validate_pools` requires it before `check_pools`, and returns the first failure (P-4.2-3).

---

### 23.3 Clip Tab

**Goal:** Add the clip sessions to the Jarvis tab: a list of the satellites and the people, a Record button and the live sessions with their clip counts and a Stop button. You can then record the wake word of each person through each satellite.

- **Implements:** G24, G27. **Depends on:** 23.2.
- **Files:** modify `src/ports.rs`, `src/app/clips.rs`, `src/app/conversation.rs` (a 23.2 test calls `start`, which now returns a `Result`), `src/lib.rs`, `src/adapters/web.rs`, `src/adapters/review.html`, `src/testing/fakes.rs`, `README.md` (the clip sessions, `CLAUDE.md` workflow item 15).

**Model.**

- `ClipDesk` also gets the receiver of the hot cache. `start` returns `Result<(), Refusal>`. It gives `Refusal::Invalid` with a message that names the value when the satellite is not an `assist_satellite` entity of the hot cache, or the person is not one of `speaker::people` (sub-phase 15.2). It then starts no session.
- `ClipDesk::view() -> Clips`. `Clips { satellites: Vec<Satellite>, sessions: Vec<ClipSession> }` is in `src/ports.rs`. `Satellite { satellite, name }` is each `assist_satellite` entity of the hot cache with its entity name, in entity ID order. `ClipSession { satellite, person, clips }` is each live session, in satellite order. A session that is not live leaves.
- `Control` gets `clips() -> Clips`, `start_clips(satellite, person) -> Result<(), Refusal>` and `stop_clips(satellite)`. The controller of `src/lib.rs` gets the `ClipDesk` of the app, as it gets the mute desk. During a training run, `start_clips` returns `Busy`, as `unmute` does (sub-phase 20.11), because the run mutes the satellites.
- `GET api/clips` returns `{ "satellites": [{ "satellite", "name" }], "sessions": [{ "satellite", "person", "clips" }] }`. `POST api/clips` with `{ "satellite", "person" }` returns 204, 400 with the message for `Invalid`, or 409 for `Busy`. `POST api/clips/stop` with `{ "satellite" }` returns 204, also when the satellite has no session.
- The page has a section `#clips` in the configuration tab: the list `select.clip-satellite` of the satellites, the list `select.clip-person` of the people of `api/people`, and the button "Record". Each live session is one `.clip-session` with the name of the satellite, the name of the person, the clip count and a button "Stop". The page reads `api/clips` with `api/status` each 5 s.

**Acceptance criteria.**

- AC-23.3-1: When `GET api/clips` runs after two answers of a session of the Kitchen satellite and `person.sam`, it gives the four satellites of the reference house with their names, and one session with `person.sam` and `"clips": 2`.
- AC-23.3-2: When `POST api/clips` has the Kitchen satellite and `person.sam`, the response is 204, and the prompt channel gets a prompt for the Kitchen satellite. With `person.nobody`, or with `light.kitchen` as the satellite, the response is 400 with a message that names the value, and the channel gets no prompt. During a training run, the response is 409.
- AC-23.3-3: When `POST api/clips/stop` has the Kitchen satellite, the response is 204, and `GET api/clips` gives no session.
- AC-23.3-4: When `GET /` runs, the HTML contains `#clips`, `select.clip-satellite` and `select.clip-person`, and the script reads `api/clips` and posts `api/clips` and `api/clips/stop`.

**Proofs.**

- P-23.3-2. Argument: `start_clips` checks the activity first, as `unmute` does (P-20.11-2). `start` checks the satellite and the person before it changes the sessions or sends a prompt.
- P-23.3-3. Argument: `stop` removes the session (P-23.1b-4), and `view` lists only the sessions in the map.
- P-23.3-1, P-23.3-4. Evidence: test.

---

### 23.4 Clip Export

**Goal:** Add the command `jarvis clips`, which writes each stored clip as a WAV file for the trainer. You can then import the clips of both people into the microWakeWord trainer.

- **Implements:** G27. **Depends on:** 23.3.
- **Files:** modify `src/adapters/sqlite.rs`, `src/adapters/web.rs`, `src/lib.rs`, `README.md` (the export, `CLAUDE.md` workflow item 15).

**Model.**

- `SqliteLog::clips()` gives each row of `clips` with its ID, its `Clip` and its audio, in ID order. Only the command uses it, so it is a method of the adapter, as `last_id` is (sub-phase 12.6b), and not a port method.
- `jarvis clips <config> <out>` opens `log.database` of the configuration file, makes the folder `out` when it does not exist, and writes each clip as `<object ID of the person>-<id>.wav`, for example `sam-1.wav`. A file is 16 kHz, mono, 16-bit PCM, the format that the trainer imports. The command uses the `wav` function of `src/adapters/web.rs`, which becomes public in the crate.
- For each file, the command prints one line: the file name and the transcript. A transcript that is not "Carson" shows a clip that can be cut or wrong.
- The command does not change the database. A second run writes the same files again.

**Acceptance criteria.**

- AC-23.4-1: When the adapter has two clips of `person.sam` and then one of `person.alex`, `clips` gives the three clips in ID order with their samples.
- AC-23.4-2: When `jarvis clips` runs on that database, `out` has `sam-1.wav`, `sam-2.wav` and `alex-3.wav`. Each file is a valid 16 kHz mono 16-bit WAV file with the stored samples. The output has three lines, each with the file name and the transcript.
- AC-23.4-3: When the database has no clips, the command makes the folder `out` and writes no file. After each run, the rows of the database do not change.

**Proofs.**

- P-23.4-3. Argument: the command only reads the database.
- P-23.4-1, P-23.4-2. Evidence: test.

## Field Log

These steps are not tests and gate nothing. Use the Office satellite first. Step 1 comes before the code of sub-phase 23.1. The other steps come after the release of sub-phase 23.4.

1. **Check the start of the answer audio.** On the GPU host with the current release, say "Hey Jarvis, turn on the lights in the hallway" in the Office. Jarvis asks "Which room?". Say "Carson" at once when the question ends. Jarvis asks again, so answer two more times: once at once, once after a pause of 1 s. Do this three times. In the Jarvis tab, play the audio of each answer (sub-phase 12.6d). Make sure that each answer has the whole word with silence before it, and that its transcript is "Carson". If an answer at once loses the start of the word, record it: the prompt then needs a pause before you speak, and the field log of each session says so. If each answer loses the start, stop and change this specification before 23.1.
2. **Record the clips.** In the Jarvis tab, start a session for each person on each satellite. Record about 25 clips for each person on each satellite, about 100 for each person. Speak after the prompt ends. Change the distance (0.5 m to 4 m), the direction, the volume, the speed and the noise of the room (quiet, TV, music). Say "stop" or press Stop to end a session. Make sure that the count of each session grows by one for each answer.
3. **Train on the GPU host.**
   1. Install Docker and the NVIDIA Container Toolkit, once. Make sure that the disk has room for the data sets of the trainer.
   2. Stop the GitHub runner service and the `jarvis` unit, so that no `gpu-test` job and no Jarvis use the GPU. Make sure that `nvidia-smi` shows no process.
   3. In the release folder, run `jarvis clips jarvis.toml ~/wakeword/data/personal_samples`. Make sure that the output has about 200 lines, and look at each line whose transcript is not "Carson".
   4. Start the trainer:
      ```sh
      docker run -d --name wakeword-trainer --gpus all --shm-size=8g --network host \
        -e REC_PORT=8789 -v ~/wakeword/data:/data \
        ghcr.io/tatertotterson/microwakeword:latest
      ```
   5. Open `http://<GPU host>:8789`. Open **Samples**, and make sure that it shows the clips. Trim or delete the clips that do not hold the whole word.
   6. Choose **Create a wake word**: the phrase "carson", the language English, and only the MicroWakeWord detector. Add phrases to reject, for example "carlson", "car son", "parson" and "garson". Start the training.
   7. When it ends, open **Results & JSON**. Record the quality report. Save `carson.esphome.json` and its `.tflite` file. If the training fails with "CUDA out of memory", record it.
   8. Stop the trainer with `docker stop wakeword-trainer`. Start the `jarvis` unit and the runner service. Make sure that the status entity is `online`.
4. **Flash the Office satellite.** Copy `carson.esphome.json` and its `.tflite` file to `/config/esphome/carson/` on the HA host. Make sure that the `model` field of the manifest names the `.tflite` file. In the ESPHome dashboard, add this to the YAML of the Office satellite and install it:
   ```yaml
   micro_wake_word:
     models:
       - id: !remove hey_jarvis
       - id: carson
         model: /config/esphome/carson/carson.esphome.json
   select:
     - id: !remove mww_sensitivity_select
   ```
   The sensitivity select calls `id(hey_jarvis)`, so the build fails without its removal. The `carson` model has the `probability_cutoff` and the `sliding_window_size` of its manifest. In HA, open the device of the satellite and select the wake word "Carson". Make sure that no other wake word is active. Say "Carson" ten times from 1 m and ten times from 3 m, for each person, and record the wakes.
5. **Flash the other satellites.** After three days of step 6 on the Office satellite, make the same change on the Kitchen, Living Room and Bedroom satellites.
6. **Measure each day.** For three days before step 4, count the values of "Hey Jarvis" on the Office satellite. Then count them for seven days after step 4 on the Office satellite, and for seven days after step 5 on all satellites. Record a table: the day, the satellite, the wakes, the false wakes, the misses and the hours of TV.
   - Wakes: the changes of the satellite entity to `listening` in the HA history of that day, without the questions of Jarvis.
   - False wakes: the wakes minus the requests of that satellite in the Jarvis tab, plus the requests that nobody made on purpose.
   - Misses: each person notes each "Carson" that does not wake the satellite at the first try.
7. **Retrain when necessary.** For many misses, record more clips in the conditions of the misses. For many false wakes, add the phrases to reject. Then use **Train a new version**, and flash the satellites again (steps 3 to 5). Keep the clips in `jarvis.db` for a retrain after a 4-mic firmware.
