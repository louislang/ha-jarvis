# Jarvis Specification: Overview

## 0. About This Specification

This specification uses ASD-STE100 Simplified Technical English (STE).

- Sentences are short. Procedures have a maximum of 20 words for each sentence.
- Sentences use the active voice and the present tense.
- "Must" identifies a requirement. "Can" identifies an option.
- Technical names (crate names, file names, event names) are in `code` format.

### 0.1 Files of the Specification

| File | Contents |
|---|---|
| `00-overview.md` | This file: the specification format, technical names, goals, examples and the phase index. |
| `01-architecture.md` | Layers, ports, the System One model, decisions, latency budget, crates, files, configuration, machines, the reference house and the change map. |
| `02-rules.md` | Code rules, Python rules, test rules, Quint rules, proof rules, PR rules and the required checks. |
| `phase-00.md` to `phase-27.md` | One file for each phase. |

`CLAUDE.md` at the repository root holds the working rules for code changes. It must agree with `02-rules.md`.

### 0.2 Format of a Sub-Phase

Each sub-phase is exactly one pull request (PR) with one concern. Each sub-phase has these parts, in this order:

| Part | Contents |
|---|---|
| Title | `### <phase>.<n> <Title>`. The PR title is `<phase>.<n> <Title>`. A split part adds a letter to `<n>` (`02-rules.md` section 7.1, rule 8). |
| Goal | One or two sentences: what the sub-phase must achieve and why. It is written before the code. It is not the PR summary. |
| Implements | The goals (section 1) that the sub-phase serves. |
| Depends on | The sub-phases that must be merged first. |
| Files | The files that the PR creates, modifies or deletes. No other files are permitted. A sub-phase that writes domain code can also modify `src/domain/contracts.rs` (`02-rules.md` section 5.1, rule 8). |
| Quint | The Quint model that the sub-phase writes or checks against, if any. |
| Model | A high-level description of the data, the functions and the invariants. The Verus spec functions of a domain sub-phase come from this part. |
| Acceptance criteria | Numbered, binary, testable statements. `AC-<phase>.<n>-<k>`. |
| Proofs | Plain-English proofs for each criterion about Jarvis logic. `P-<phase>.<n>-<k>`. A proof about a domain function is also a Verus proof in the same PR. `02-rules.md` section 5 gives the format. |
| Field log | Optional. Steps on real hardware or accounts that are not tests. |

Every acceptance criterion gets a test before any code of the sub-phase is written (`02-rules.md` section 6). Every domain function gets its Verus clauses before its body (`02-rules.md` section 6.1). A sub-phase is complete only when all of its acceptance tests pass. A phase is complete only when the acceptance tests of all of its sub-phases pass on `main`.

Tags on acceptance criteria:

- No tag: an automated, deterministic test in `rust-test` or `python`.
- `[Bench]`: a deterministic instruction budget in `benches/domain.rs`, checked by `bench`.
- `[GPU host]`: an automated test that runs on the GPU host in the `gpu-test` job.
- `[Quint]`: a check that `just quint` does.

A sub-phase can also have a **Field log**: steps on real hardware or accounts (satellites, phones, GitHub settings). Field log steps are not tests and gate nothing. A phase can end with a field log section.

### 0.3 Technical Names

| Name | Meaning |
|---|---|
| Jarvis | The Rust service that this specification describes. |
| HA | Home Assistant. |
| Satellite | A Future Proof Homes Satellite1 device. It runs microWakeWord on the device. HA does no wake word detection. After the wake word, HA streams the audio to the STT provider and decides the end of speech with its own voice activity detection (VAD). |
| Wake word | The word that makes a satellite listen. It is "Hey Jarvis" until phase 23, then "Carson". |
| Clip | One recording of the wake word by one person through one satellite, in the table `clips` of `jarvis.db`. The microWakeWord trainer learns the wake word from the clips. |
| Clip session | The record mode of one satellite and one person. Jarvis asks for the wake word with the Ask and keeps each answer as a clip. |
| Wyoming | The TCP protocol that HA uses to speak to STT, TTS and conversation services. It is a transport only. |
| STT | Speech to text. |
| TTS | Text to speech. |
| First pass | The streaming STT model. It gives partial text while the user speaks. |
| Second pass | The offline STT model. At commit, it decodes the whole utterance again and gives the final transcript. |
| Hotword | A name of the house or of the music library, or a command verb, that the second pass prefers when the audio matches it. |
| Early commit | Jarvis sends the final transcript before HA stops the audio stream. |
| System One | The local, fast path. The System One model classifies the request. Jarvis acts without a remote call. |
| System One model | A pre-trained text encoder that Jarvis fine-tunes. It gets the transcript and the satellite area. It gives a probability for each intent and for `unknown`. It also tags the slots. |
| System Two | The OpenAI path. It handles requests that System One cannot classify or cannot act on. |
| Intent | One action that Jarvis can take, for example `lights_on`. Each intent is one label of the System One model. |
| Unknown | The reserved label for a request that matches no intent. |
| Prediction | The output of the System One model for one transcript: the label probabilities and the slots. |
| Slot | A value in a transcript, for example `area = kitchen`. |
| Pool | A list of response templates for one intent or one filler type. |
| Filler | A response that Jarvis speaks immediately when the real answer needs more time. |
| Hot cache | The in-memory copy of HA entity states and registries. |
| Plugin | A Jarvis data source for one remote API, for example the weather forecast. System Two gets it as a tool, and a fetch intent names it. |
| Announce | The HA service `assist_satellite.announce`. It speaks text on one satellite. |
| Ask | The HA service `assist_satellite.start_conversation`. It speaks a question on one satellite, then listens without the wake word. |
| Dialog | The state of one open conversation on one satellite. |
| Timer helper | An HA `timer` entity whose entity ID starts with `timer.jarvis_`. You create it once. Jarvis runs its voice timers on these helpers. |
| Ring | The repeated announce of the end of a timer on the satellite that set it. |
| Voice mute | The mute of the microphones of one satellite that a mute request turns on: its `_mute_microphones` switch is `on`. A timed voice mute has an end. |
| Mirror | An HA Assist timer on the satellite that set a timer. It shows the progress of the timer on the LED ring of the satellite. Jarvis cancels it before its end. |
| Response latency | The time that Jarvis adds to a request: from the voice end that the VAD detects to the `transcript` event, from `transcript` to `handled`, and from `synthesize` to the first audio chunk. The time that HA takes between these events is not part of it. |
| Request habit | A spoken request that people make in the same time slot on several days, for example "what's the traffic like today?" on weekdays at 08:00. Its key is the intent name, or the name of the learned entry of a cluster of System Two requests. HA state changes and automations are not request habits. |
| Bucket | One time slot for request habits: the day type (weekday or weekend) and the hour. |
| Usual time | A bucket in which the decayed score of a request is `habits.min_score` or more. |
| Speaker | The person who speaks the request. |
| Voice profile | The stored voice embeddings of one person. |
| Learned intent | An intent that Jarvis adds itself from a cluster of requests that System Two answered. |
| Static intent | A learned intent with pre-generated responses and no service. |
| Prefetch intent | A learned intent whose answer depends on current data. System Two gives the answer to its question. |
| Prefetch | Jarvis gets the answer of a fetch intent or a prefetch intent before its usual time, then refreshes it each `fresh_min` of the intent until the window ends. A request with a fresh answer gets System One speed. |
| Window | The time in which Jarvis prefetches for one usual time: from `learn.prefetch_lead_min` before the hour to the end of the hour. |
| Proposal | A learned intent that System Two writes for one cluster. |
| Plugin request | One Markdown file in a local folder in which Jarvis asks Claude for a new plugin and its fetch intent, for a cluster that needs remote data that no plugin gives. |
| Approval | Your decision to accept or reject a proposal that calls an HA service. |
| Jarvis tab | The Jarvis panel in the HA sidebar. It has the review of interactions and proposals, the status of Jarvis and the settings form. |
| Jarvis add-on | The HA add-on in `addon/`. It puts the web server of Jarvis into the HA sidebar through HA ingress, and shows a down page when Jarvis does not answer. |
| Status entity | The HA entity `sensor.jarvis_status`: `online`, `training`, `restarting` or `offline`. Jarvis publishes it through MQTT discovery. |
| Settings form | The form of chosen fields of `jarvis.toml` in the Jarvis tab. A save restarts Jarvis. |
| Interaction | One record of one request: audio, transcript, model context, prediction, decision, service calls, responses, latency and marks. |
| Mark | Your rating of the action of an interaction: `good` or `bad`. |
| Correction | The intent that Jarvis should have selected. You give it with a bad action mark. |
| Training set | All labeled examples for the System One model. |
| Held-out set | The examples that Jarvis uses only to measure accuracy. Training never uses them. |
| Training run | One fine-tune of the System One model on the GPU host. |
| Change | One event that counts toward the next automatic training run: a new action mark or a new active learned intent. A release that changes the intents of the model in use starts a run without changes (sub-phase 13.15). |
| Fixture model | A System One model that `just fixture-model` trains on the CPU from the seed examples. |
| ONNX | The model file format. ONNX Runtime runs the models. |
| GPU host | The Linux x86-64 machine with an NVIDIA RTX 2060 (6 GB VRAM) that runs Jarvis. |
| Test machine | The Intel MacBook Pro. It runs Jarvis on the CPU for tests. |
| Device | `cuda` or `cpu`. It selects where the models run and where local training runs. |
| Discovery | Jarvis finds the satellite sensors and the person trackers from the HA registries. |
| Domain | The layer with the rules of Jarvis. It has only pure code. |
| Port | A Rust trait at the edge of the application. |
| Adapter | A struct that implements a port with one technology. |
| Composition root | `src/lib.rs`. It makes the adapters and connects them to the application. |
| Quint model | A formal model of one stateful part of Jarvis in the Quint language, in `quint/`. |
| Conformance test | A Rust test that replays traces of a Quint model against the Rust code with `quint-connect`. |
| Module graph | The graph of Rust modules and their `use` dependencies. `xtask` builds it from the source. |
| Architecture diagram | The Mermaid drawing of the module graph in `docs/architecture.md`. |
| Required check | A CI job that must pass before a PR can merge. `02-rules.md` section 7 lists them. |

---

## 1. Goals

| ID | Goal |
|---|---|
| G1 | The response latency for System One requests is 300 ms or less (p95) on the GPU host. A System One request here has a top intent at or above `model.commit_threshold` and a response in the audio cache. The light commands of AC-9.2-5 have a target of 400 ms. |
| G2 | STT starts when the first audio chunk arrives. STT has two passes: a streaming first pass and an offline second pass at commit. On the GPU host, the first pass is NVIDIA Nemotron Speech Streaming EN 0.6B and the second pass is NVIDIA Parakeet Unified EN 0.6B. |
| G3 | The System One model classifies common requests locally. It gets the transcript and the satellite area. It gives a probability for each intent and for `unknown`, and tags the slots. The response path does not call a remote service. |
| G4 | Each intent has a pool of responses. Jarvis selects with variety and does not repeat the last response. |
| G5 | Jarvis adds new responses to a pool when the pool has too few unused responses. |
| G6 | For a request that needs external data, Jarvis speaks a filler immediately. Then Jarvis announces the real answer. |
| G7 | When the top label is `unknown`, no intent has enough probability, or System One cannot act on the top intent, Jarvis sends the request to OpenAI with the minimum possible latency. |
| G8 | Jarvis keeps a hot cache of HA entity states. The hot cache stays in sync with HA. |
| G9 | Jarvis knows the area of the satellite. "Turn on the lights" controls the lights in that area. |
| G10 | The code uses hexagonal architecture. It is modular: each change in the change map (`01-architecture.md` section 12) touches only the listed files. It obeys all rules in `02-rules.md`. |
| G11 | Jarvis learns the request habits of the house: which spoken request people make at which time of the week. Only spoken requests count, never HA state changes or automations. Before the usual time of a request whose answer needs current data, Jarvis prepares the answer. Thus the request moves from System Two speed to System One speed. |
| G12 | Jarvis identifies the speaker from who is home, phone or watch proximity to the satellite (through Bluetooth), the satellite presence sensor, and voice. Jarvis discovers the people (the `person` entities) and these entities from HA. A reply can address each person in their own form of address. In the Jarvis tab, you can assign the voice of a request to a person. |
| G13 | When Jarvis does not understand, or needs more data, it asks the user. It continues to ask until the request is clear, the user cancels, or the turn limit occurs. |
| G14 | Jarvis clusters frequent requests that System Two answers, not only `unknown` requests. For each cluster, System Two writes a new intent, so System One handles these requests after the next training run. Jarvis adds it automatically, except an intent that calls an HA service. That intent waits for your approval. When the requests of a cluster need remote data that no plugin gives, Jarvis writes one plugin request file into a local folder instead, and Claude writes the plugin and its intent in a normal PR. |
| G15 | Jarvis logs each request with its audio (for the last `audio_days` days), the action and the response. You can mark the action as good or bad, with an optional correction. Marks are labeled training data for the next training run of System One (phase 13). No mark changes a decision or a response before that run. |
| G16 | Marks and learned intents become training data. Jarvis starts a training run after `train.min_changes` changes, or when you ask by voice. The run uses the GPU host. During a local run, Jarvis mutes the satellites and pauses: it does not answer, and the run gets the full GPU. The new model replaces the old model only when its held-out accuracy is at most `train.margin` lower, or when it has an intent that the old model does not have. A release that changes the intents of `intents.toml` starts a run by itself. |
| G17 | The repository is on GitHub. The pre-commit hook and CI run the required checks. `just merge` merges a PR only when they all pass. A `v*` tag publishes release binaries for Linux x86-64 and macOS x86-64 (Intel), and the Jarvis images. |
| G18 | On the GPU host, STT, the System One model, TTS and voice identification run on the GPU. Other machines run the same code on the CPU. |
| G19 | Each stateful part of Jarvis with concurrency or a life cycle (the parts in `01-architecture.md` section 13) has a Quint model with named invariants. CI checks each model, and conformance tests replay its traces against the Rust code. A system model composes the parts of the request life cycle. Simple stores (use counts, the correlation buffer, interaction updates, voice profiles, habit storage) have unit tests instead. A model check to a step bound is bounded evidence, not a proof for all executions. |
| G20 | CI draws the module graph as a Mermaid diagram. On a PR, new modules are green, updated modules are orange and deleted modules are red. Each PR commits the full diagram in `docs/architecture.md`. The pre-commit hook writes it, and CI fails when it is stale. |
| G21 | Each PR has one concern, starts in a fresh context, is one layer of the phase's stack of PRs, has at most 400 changed lines, a two- or three-sentence summary written after the code, short bullet points and a check box for each required check, and gets a Codex code review with all threads resolved. |
| G22 | Every test is deterministic. Every check is a gated check in the pre-commit hook and in CI, not only a rule in `CLAUDE.md`. |
| G23 | Each proof about a domain function is a Verus proof, written in the same PR as the function. Verus also proves that no domain function overflows an integer, indexes out of bounds or fails an `expect`. The only trusted code is the contracts in `src/domain/contracts.rs`. |
| G24 | Jarvis has a tab in the HA sidebar: the review of interactions and proposals, the status of Jarvis (online, training or restarting) and a form of chosen settings. A save restarts Jarvis. When the start with the new settings fails, Jarvis puts the last good settings back and shows the rollback. The status entity shows the status to dashboards and automations, also when Jarvis is down, and it stays after an HA restart. |
| G25 | You can set a generic or a named timer by voice, ask for the time left, and cancel, pause and resume a timer. The timers run in the timer helpers of HA, and they survive a restart of Jarvis. When a timer ends, the satellite that set it announces it every 15 s for up to 2 minutes, or until the user says "stop". While a timer runs, the LED ring of that satellite shows its progress. |
| G26 | "Stop" or "never mind" on a satellite ends what Jarvis does there: its speech, its queued answers, its pending System Two and fetch work, its open question and its ringing timer, and Jarvis says "Okay.". "Stop the music" pauses all music that plays in the house, or only the speakers of a named area or group. A bare "stop" when Jarvis does nothing there pauses all music that plays in the house. "Mute" stops Jarvis and turns on the microphone mute of that satellite through HA, until you unmute it or until the end of "mute for N minutes". |
| G27 | The satellites wake on the bare word "Carson" with a microWakeWord model that is trained on the voices of the house. In the Jarvis tab, you start a clip session for one satellite and one person. Jarvis asks through that satellite, keeps each answer as a clip in `jarvis.db` and does not act on it. A command writes the clips as WAV files for the trainer, which runs outside Jarvis. |
| G28 | A person who is not the developer installs Jarvis with one command on a Linux x86-64 host, with or without an NVIDIA GPU, or with Docker. A setup page in the browser takes the HA URL and the tokens, checks them against each service and saves them. An upgrade replaces only the shipped files and never changes your settings. The shipped files hold no data of one house. Each release has a semantic version, release notes, and a passed install on a clean host. |

### 1.1 Example System One Requests

- Turn on the fan.
- Turn on the lights. Turn off the lights.
- Put the TV on a specified show.
- Turn the air down.
- Play music. Pause music.

### 1.2 Example Request Habits

- On weekdays between 08:00 and 09:00, you ask "What's the traffic like today?". System Two answers slowly, or it cannot answer without a data source. After a few mornings, Jarvis notices the repeated request. When no plugin gives the data, Jarvis asks Claude for a new plugin (phase 14). When the new plugin is released, Jarvis knows the usual time: weekdays at 08:00. At about 07:55, Jarvis gets the traffic data and prepares the reply. It refreshes the reply until 09:00. At 08:10, the request gets System One speed.
- On weekends, the house asks "What is the weather like?" at about 09:00. At 08:55, Jarvis gets the forecast and prepares the reply.
- You ask for the traffic on two mornings only. That is not a request habit, so Jarvis prepares nothing.
- The living room lights turn on at 18:00. That is a device schedule, not a request habit. A native HA automation does it.

### 1.3 Example Dialogs

- User: "Turn on the lights." (The satellite has no area.) Jarvis: "Which room?" User: "The kitchen." Jarvis: "Turning on the kitchen lights."
- User: "Plan dinner for tonight." Jarvis: "Let me look into that." Then System Two asks: "How many people?" User: "Four." Jarvis announces the answer.

### 1.4 Example Learned Intents

- Users often say "Tell me a joke". The model gives `unknown`, so System Two answers. Jarvis clusters these requests. System Two proposes `tell_joke`, a static intent with 10 jokes. It has no service, so Jarvis adds it automatically. After the next training run, "Tell me a joke" gets System One speed.
- Users often ask "What is playing on the living room TV?". System One guesses a wrong intent and cannot act, so System Two answers. Jarvis clusters these requests, and System Two proposes a new intent. After the next training run, System One answers it.
- Users often say "Good night". System Two proposes `good_night` with the service `scene.turn_on`. It calls an HA service, so it waits for your approval in the Jarvis tab.
- Users often ask "What is on the family calendar today?" at about 07:00 on weekdays. System Two answers with `calendar.get_events` and proposes a prefetch intent. At 06:55 Jarvis gets the answer. At 07:00 the answer is ready.

### 1.5 Example Training Triggers

- You mark the action of 18 interactions, and Jarvis adds 2 learned intents. That is 20 changes. With `train.min_changes = 20`, Jarvis starts a training run.
- You say "Start training." Jarvis starts a training run now, with any number of changes.
- A release changes the seed examples of `intents.toml`. At the first check after the start, Jarvis starts a training run with no changes.

### 1.6 Non-Goals

- Wake word detection and wake word training. The satellite detects the wake word with microWakeWord. The trainer runs outside Jarvis, and Jarvis only records the clips for it (phase 23).
- Custom satellite firmware. The wake word change of phase 23 is a change of the configuration of the stock firmware.
- Languages other than English.

---

## 2. Phase Index

Each line is one PR. The work order follows the rows of this table, not the phase numbers. Thus phases 17 and 18 come after phase 9 and before phase 10.

| Phase | Sub-phases |
|---|---|
| [0 Repository and Delivery](phase-00.md) | 0.1 Repository, coverage gate, hook and CI · 0.2 Lint gates · 0.3 Complexity gate · 0.4 Duplication gate · 0.5 PR template, stacks and review · 0.6 PR size gate · 0.7 Module graph · 0.7b Module graph paths · 0.8 Layer and modularity rules · 0.9 Architecture diagram · 0.10 PR diagram with change colors · 0.11 Diagram in each PR · 0.12 Quint gate · 0.13 GPU runner · 0.14 Release workflow · 0.15 Merge rules · 0.16 Merge command · 0.17 Pre-push guard · 0.18 Verus gate |
| [1 Configuration](phase-01.md) | 1.1 Configuration file · 1.2 Secrets from the environment |
| [2 Home and Hot Cache](phase-02.md) | 2.1 Home port and reference house · 2.2 HA connection and authentication · 2.3 HA requests and snapshot · 2.4 HA background connection · 2.4b HA events · 2.4c HA reconnect and ping · 2.5 HA service calls · 2.6 Cache sync Quint model · 2.7 State cache updates · 2.8 State cache queries · 2.8b Area names · 2.8c Domain benchmarks · 2.9 Sync use case |
| [3 System One Model](phase-03.md) | 3.1 Normalize · 3.1b Example markup · 3.2 Intent catalog · 3.2b Template slots and normalized examples · 3.2c Labels and tags · 3.3 Context samples and held-out split · 3.3b Seed training set · 3.3c Character offsets in the training set file · 3.4 Dataset command · 3.5 Python project and gates · 3.6 Training set loader and tag alignment · 3.7 Joint model and loss · 3.8 Training loop and ONNX export · 3.9 Fixture model · 3.10 Training image release · 3.11 Softmax · 3.11b BIO decoding · 3.11c Ranking · 3.12 Classifier port and ONNX adapter · 3.12b Execution providers and output checks · 3.12c Labels file checks |
| [4 System One Decisions](phase-04.md) | 4.1 Response selection · 4.2 Templates and pool validation · 4.3 File store · 4.4 Entity filters · 4.4b Name words and skipped entities · 4.4c Single entity and house fallback · 4.5 Decide commands · 4.5b Area rules · 4.5c Service call · 4.5d Slots and service data · 4.6 Decide queries and fetches · 4.7 Announce Quint model · 4.8 Dispatch replies · 4.9 Announce port · 4.9b Announce queue · 4.9c Failed reply announce · 4.9d Dispatch fetches |
| [5 Wyoming Conversation Agent](phase-05.md) | 5.1 Assistant port and Wyoming server · 5.2 Transcript handling in the adapter · 5.3 Handle use case · 5.4 Composition root · 5.4b HA unavailable at startup · 5.4c Graceful shutdown |
| [6 Speech](phase-06.md) | 6.1 Shared ONNX Runtime and GPU recipes · 6.2 TTS adapter · 6.3 Audio chunks and duration · 6.3b Audio cache and speak · 6.4 Commit Quint model · 6.5 Commit policy · 6.6 First-pass STT adapter · 6.6b First-pass voice activity · 6.6c First pass on the GPU host · 6.7 Second-pass STT · 6.8 Listen use case · 6.8b Second pass and wiring · 6.9 Wyoming STT events · 6.10 Wyoming TTS events · 6.11 Logs |
| [7 System Two](phase-07.md) | 7.1 Reasoner port and warm connection · 7.2 Prompt builder · 7.3 Sentence streaming · 7.4 Tool calls · 7.5 Deferred answers · 7.5b Tool calls through HA · 7.5c Answers without a satellite · 7.6 Area states tool · 7.7 Entities without an area |
| [8 Response Backfill](phase-08.md) | 8.1 Backfill policy · 8.2 Response generation · 8.3 Backfill Quint model · 8.4 Backfill use case · 8.4b Backfill pre-render and wiring |
| [9 End-to-End Verification](phase-09.md) | 9.1 Pipeline harness · 9.1b Exact silence · 9.2 Latency tests · 9.3 Supertonic TTS adapter · 9.3b Fixed TTS input lengths · 9.3c TTS adapter switch |
| [17 Plugins](phase-17.md) | 17.1 Plugin port and cache · 17.2 Plugin tools in System Two · 17.3 Open-Meteo weather plugin · 17.3b One plugin registry · 17.4 Weather intent through the plugin |
| [18 Queries and Media](phase-18.md) | 18.1 List queries · 18.2 Light queries · 18.3 Door, window and lock queries · 18.4 Climate and fan queries · 18.5 Presence and alarm queries · 18.6 Now playing query · 18.7 Music playback · 18.8 Music controls · 18.9 Plex playback · 18.10 TV controls · 18.11 Plex plugin · 18.12 New shows intent · 18.13 Music search data · 18.13b Music search playback · 18.14 Fast artist start · 18.15 Speaker groups · 18.15b Speaker group controls · 18.16 Opposite commands · 18.17 Second-pass hotwords · 18.18 Hotword list · 18.18b Hotword refresh · 18.19 Plezy library data · 18.19b Apple TV target · 18.19c Plezy playback · 18.19d Continue shows · 18.19e Show hotwords · 18.19f TV seed examples · 18.19g Plex play tool |
| [10 Multi-Turn Dialogs](phase-10.md) | 10.1 Dialog Quint model · 10.2 Dialog state · 10.3 Answer fill and cancel · 10.4 Ask decision and HA ask · 10.5 Dialog routing · 10.5b Dialog generations · 10.5c Dialog fill context · 10.6 System Two questions · 10.6b System Two answers · 10.7 Early commit for answers |
| [11 Request Habits](phase-11.md) | 11.1 Source and action · 11.1b Bucket · 11.2 Remove device habits · 11.3 Request habit scores · 11.3b Usual times and habit file · 11.4 Request recording · 11.4b Habit store · 11.5 Remove habits from the model context |
| [12 Interaction Log and Feedback](phase-12.md) | 12.1 Audio correlation · 12.1b Utterance buffer · 12.2 Feedback Quint model · 12.3 Blocked decisions · 12.3b Apply marks · 12.3c Bad responses and corrections · 12.4 Interaction log port and SQLite storage · 12.4b Interaction updates and audio · 12.5 Marks · 12.5b Deferred requests and pruning · 12.6 Record interactions · 12.6b Record decisions and daily prune · 12.6c Interaction updates · 12.6d Dialog links · 12.7 Review port and use case · 12.8 Web API · 12.8b Web server start · 12.9 Review page · 12.9b Status · 12.9c Status entity · 12.9h Status entity start · 12.9d Settings fields · 12.9e Settings form · 12.9f Restart after save · 12.9i Settings rollback · 12.9g Home Assistant add-on |
| [13 Training](phase-13.md) | 13.1 Mark examples · 13.1b Training set · 13.2 Held-out split and acceptance · 13.3 Change count · 13.4 Training Quint model · 13.5 Paraphrase generation · 13.6 Generated example store · 13.7 Trainer port and process adapter · 13.8 RunPod handler · 13.8b RunPod adapter · 13.8c RunPod configuration · 13.9 Training run · 13.9b Training swap · 13.9c Training trigger · 13.9d Training start · 13.10 Training fallback · 13.10c Mute switches · 13.10d Live models · 13.10f GPU release · 13.10e Training pause · 13.10g Restore failure · 13.10b Training status · 13.11 Voice trigger · 13.12 Contexts from the text · 13.13 Accept margin · 13.14 New intent accept · 13.15 Catalog change trigger |
| [14 Learned Intents](phase-14.md) | 14.1 Clusters · 14.2 Proposal rules · 14.2b Proposal validation · 14.2c Proposal kinds · 14.3 Learned intent Quint model · 14.4 Proposal generation · 14.5 Learned intent file · 14.5b Learned intent check · 14.5c Learned intent start · 14.5d Learned intent conformance · 14.5e Cluster request habits · 14.6 Proposal review · 14.7 Activation · 14.7b Live catalog · 14.8 Prefetch Quint model · 14.9 Prefetch rules · 14.10 Prefetch use case · 14.10c Prefetch schedule · 14.10d Prefetch replies · 14.10e Prefetch conformance · 14.10b Fetch intent prefetch · 14.11 Learned intents in training · 14.12 Plugin request port and file adapter · 14.13 Plugin requests |
| [15 Speaker Identification](phase-15.md) | 15.1 Tracker discovery · 15.1b Presence sensor discovery · 15.2 People and presence · 15.2b Discovery report · 15.2c Tracker proximity · 15.3 Voice embedder · 15.3b Voice profiles · 15.4 Voice embedding at commit · 15.5 Speaker Quint model · 15.6 Speaker signals · 15.6c Identification · 15.6d Enrollment rule · 15.6e Identification use case · 15.6b Speaker record · 15.8 Voice sample assignment · 15.8b Voice assignment use case · 15.8d Assignment conformance · 15.8c Voice assignment page · 15.8e Voice match confirmation · 15.8f Speaker pick needs a voice · 15.9 Form of address · 15.9c Address reply · 15.9b Address settings and System Two · 15.9d Voice address · 15.9e Addressed command responses |
| [16 System Model](phase-16.md) | 16.1 System Quint model · 16.1b Newest request at handle · 16.2 System conformance · 16.2b System conformance of model swaps · 16.2c System conformance of calls and announces · 16.3 Composed Quint model · 16.4 Composed conformance · 16.4b Composed conformance of training runs |
| [19 Voice Timers](phase-19.md) | 19.1 Timer Quint model · 19.2 Timer durations · 19.3 Time left · 19.4 Timer table · 19.4b Timer candidates · 19.4c Timer plan · 19.5 Timer intents · 19.6 Timer answers · 19.6b Timer questions · 19.7 Timer events · 19.7b Timer inputs · 19.8 Timer store · 19.9 Timer start rules · 19.9b Timer desk · 19.9c Timer requests · 19.9e Timer start guard · 19.9d Timer waits · 19.10 Timer ring · 19.10b Timer stop · 19.11 Early stop commit · 19.12 Timer conformance · 19.12b Timer ring model · 19.13 Mirror Quint model · 19.14 Assist commands · 19.15 Mirror rules · 19.16 Timer LED ring · 19.17 Satellite restart mirror · 19.18 Mirror conformance |
| [20 Stop and Mute](phase-20.md) | 20.1 Stop route · 20.2 Satellite work · 20.3 Stop pauses the music · 20.4 Mute Quint model · 20.5 Mute plan · 20.6 Mute intent · 20.7 Mute desk · 20.8 Timed unmute · 20.8b Training hold · 20.9 Mute store · 20.10 Mute conformance · 20.11 Unmute in the Jarvis tab |
| [21 TV Resume and Rewind](phase-21.md) | 21.1 TV resume and rewind · 21.2 Bare resume |
| [22 Music Shuffle](phase-22.md) | 22.1 Shuffle target · 22.2 Shuffle commands · 22.3 Playlist shuffle |
| [23 Wake Word Carson](phase-23.md) | 23.1 Clip store · 23.1b Clip sessions · 23.2 Clip prompts · 23.3 Clip tab · 23.4 Clip export |
| [24 Perceived Latency](phase-24.md) | 24.1 Input gain |
| [25 Stop All Music](phase-25.md) | 25.1 Playing speakers · 25.2 Pause all music |
| [26 Simplification](phase-26.md) | 26.1 No person variable · 26.2 One catalog lookup · 26.3 One saved row port · 26.4 Discovered speakers only · 26.5 Commands on the playing speakers · 26.6 Fixed configuration names · 26.7 No RunPod wiring · 26.8 No training fallback · 26.9 No RunPod adapter tests · 26.10 No RunPod adapter · 26.11 No training image · 26.12 Supertonic test voices |
| [27 Product 1.0](phase-27.md) | 27.1 Version and release notes · 27.2 User settings file · 27.2b Settings form in the user file · 27.3 Neutral defaults · 27.4 Service checks · 27.5 Setup page · 27.5b Setup save · 27.5c Setup mode · 27.6 First training run · 27.7 fp16 model download · 27.8 Install script · 27.9 Docker image · 27.10 Clean-host check · 27.11 Install guides · 27.11b Use guides |
