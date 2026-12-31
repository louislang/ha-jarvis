# Phase 27: Product 1.0

This phase makes Jarvis a product for a person who is not the developer. That person installs Jarvis with one command on a Linux x86-64 host with or without an NVIDIA GPU. The person completes the setup in a browser page. An upgrade keeps all settings. The work order follows the phase index (`00-overview.md` section 2), so this phase comes after phase 26. Phase 26 removes the RunPod fallback and makes the names of the environment variables constants: `HA_TOKEN`, `OPENAI_API_KEY`, `JARVIS_WEB_TOKEN`, `PLEX_TOKEN`, `MQTT_USERNAME` and `MQTT_PASSWORD`. This phase uses these names.

You chose these rules (2026-12-23):

- The license is out of scope until you choose one. The phase adds no `LICENSE`, `CONTRIBUTING` or `SECURITY` file.
- Two ways to install: the install script (`curl ... | sh`) first, then a Docker image for CUDA and for the CPU, with a compose file. The documentation is a short `README.md` and Markdown guides in `docs/guide/`. No site build.
- A host with no HA URL or no tokens starts in setup mode. The setup page on port 10701 takes the HA URL, the HA token, the OpenAI key and, optionally, Plex and MQTT. Jarvis checks each value against its service, saves it and starts again in normal mode. The tests use fake servers only.
- An upgrade never changes your settings. The shipped files hold no data of the house of the developer.
- Releases have semantic versions from 1.0.0. The version of `Cargo.toml` and of the add-on is the tag. The release notes come from the squash commits since the last tag. A clean-host check installs the release on a new Ubuntu LTS container on the CPU before each release. It runs in the release workflow, because only the release build makes the archive. The GPU install has no automated check: the GPU runner hosts live Jarvis. The field log checks it.

**Today.** The README Quickstart has 13 manual steps: a clone, two downloads, the fp16 models by hand, a Python build, edits of `jarvis.toml`, an environment file, the HA steps and a unit file. An install on the GPU host runs `git checkout -- jarvis.toml`, so it drops each save of the settings form. `jarvis.toml` has the URLs of the Plex server and the MQTT broker of the developer. `intents.toml` names the Apple TV `media_player.living_room` in each TV intent. The add-on has the URL `http://192.168.1.65:10701`. `Cargo.toml` has the version 0.1.0 for all releases. **Decisions.** `01-architecture.md` decisions 44 to 48 give the design: the split of the shipped defaults and your settings (44), the setup mode (45), the install script and the Docker image (46), the fp16 model release (47), and the versions and the release notes (48).

**Data of the house.** These shipped values are specific to the house of the developer. Sub-phases 27.3 and 27.5b remove or replace each of them:

| File | Value | After this phase |
|---|---|---|
| `jarvis.toml` | `[plugins.plex]` with `url = "http://plex.local:32400"` | No section. The setup page writes it into `settings.toml`. |
| `jarvis.toml` | `[mqtt]` with `url = "mqtt://homeassistant.local:1883"` | No section. The setup page writes it into `settings.toml`. |
| `jarvis.toml` | `[ha]` `url` | No key. The setup page writes it (sub-phases 27.5b and 27.5c). |
| `jarvis.toml` | `learn.plugin_requests = "plugin-requests"` (the plugin workflow of the developer, decision 32) | No key. |
| `jarvis.toml` | Comments with `person.louis`, `"person.ali" = "Lady Lang"` and `assist_satellite.carson_bedroom` | `person.alex`, `"person.alex" = "Captain"` and `assist_satellite.bedroom`. |
| `intents.toml` | `entity = "media_player.living_room"` in each TV intent | `entity = "{{ tv }}"`, with the new setting `tv`. |
| `addon/config.yaml` | `url: http://192.168.1.65:10701` | `url: null`, so HA asks for it. The install script prints the value. |

The other values fit any house: `asr.input_gain = 4` fits the Satellite1 of the spec (decision 42), and so do the ports, the time limits, the thresholds, the model files, the Open-Meteo URL and the seed examples. The TV playback through Plezy on an Apple TV (decision 35) stays a requirement of the TV intents, not data of the house. `src/testing/house.json` does not change.

**State.** No sub-phase adds a Quint model. Setup mode has one state change, the exit after a save, and the process manager starts Jarvis again. The settings split changes how files load and save, not a life cycle. No sub-phase adds a domain function, so no sub-phase adds a Verus proof. **Sub-phases.** The work has about 3700 lines, so the phase has 15 sub-phases of at most 400 lines each: 27.1 (about 230 lines), 27.2 (220), 27.2b (250), 27.3 (240), 27.4 (320), 27.5 (350), 27.5b (215), 27.5c (355), 27.6 (150), 27.7 (80), 27.8 (340), 27.9 (180), 27.10 (120), 27.11 (330) and 27.11b (340). A spec PR has the limit of 400 lines too, so two spec PRs wrote this file.

---

### 27.1 Version and Release Notes

**Goal:** Give each release a semantic version that `Cargo.toml`, the add-on and `jarvis --version` show, and release notes from the merged PRs. A user then knows which release runs and what changed.

- **Implements:** G17, G28. **Depends on:** the last sub-phase of phase 26.
- **Files:** modify `src/lib.rs`, `xtask/src/merge.rs`, `xtask/src/gates.rs`, `.github/workflows/release.yml`, `justfile`.

**Model.**

- `Command` gets the clap attribute `version`. `jarvis --version` prints `jarvis <version>` from `CARGO_PKG_VERSION`.
- A release PR (`02-rules.md` section 7.1, rule 1) has the title `Release: <version>` and the branch `release-<version>`. `<version>` is `<major>.<minor>.<patch>`. The PR changes only `Cargo.toml`, `Cargo.lock` and `addon/config.yaml`, and both `version` fields are `<version>`. `just merge` accepts it with the checks of rule 9.
- `just release <version>` makes the branch from `origin/main`, sets both versions, updates `Cargo.lock`, commits, pushes and opens the PR with a summary and the boxes of the template.
- The release workflow fails before the build when the tag is not `v` and the version of `Cargo.toml`, or when the add-on version is different.
- The `release` job writes the notes: one line `- **<title>**: <summary>` for each squash commit after the previous `v*` tag, in commit order. It skips the titles that start with `Spec:` or `Release:`. `gh release create` gets the notes with `--notes-file`. No `CHANGELOG.md`: the release notes are the change log.

**Acceptance criteria.**

- AC-27.1-1: `jarvis --version` prints `jarvis ` and the version of `Cargo.toml`, and exits with code 0.
- AC-27.1-2: The merge rules accept the title `Release: 1.0.0` on the branch `release-1.0.0` with changes of `Cargo.toml`, `Cargo.lock` and `addon/config.yaml` only. They refuse a change of another file, the title `Release: 1.0`, and a `Cargo.toml` or add-on version that is not the title version.
- AC-27.1-3: The structure test finds the version check before the build in `release.yml`, and `--notes-file` in `gh release create`. The gate test runs the notes step in a fixture repository with the tag `v0.1.0` and then the commits `Spec: A`, `27.1 B` with the summary `C.`, and `Release: 1.0.0`. The notes are the one line `- **27.1 B**: C.`.

**Proofs.**

- P-27.1-1 to P-27.1-3. Evidence: test.

---

### 27.2 User Settings File

**Goal:** Load your settings from `settings.toml` over the shipped defaults of `jarvis.toml`. An upgrade can then replace `jarvis.toml` and keep your settings, and a new default key reaches an upgraded host.

- **Implements:** G28. **Depends on:** the last sub-phase of phase 26.
- **Files:** modify `src/lib.rs`, `.gitignore`, `xtask/src/gates.rs`, `README.md` (a CPU host uses `settings.toml`, `CLAUDE.md` workflow item 15).

**Model.**

- `Config::load(path)` reads `path` and, when it exists, the file `settings.toml` in the folder of `path`. It merges them, then deserializes and validates the result as today.
- The merge: for each key of `settings.toml`, when both values are tables, the merge applies to the two tables. Else the value of `settings.toml` replaces the default. Thus an array, for example `dialog.cancel`, replaces the whole default.
- A key of `settings.toml` that `Config` does not know fails the load, and the error names the key.
- An empty `asr.second_pass_dir` means no second pass, as no key does. Thus `settings.toml` can turn off the second pass of the defaults.
- A CPU host puts `device = "cpu"`, the int8 file names, `asr.second_pass_dir = ""` and `asr.early_commit_ms = 250` into `settings.toml`, not into a copy `jarvis.local.toml` (`01-architecture.md` section 9).
- `.gitignore` adds `settings.toml`, its three files of sub-phase 27.2b and `jarvis.env`.

**Acceptance criteria.**

- AC-27.2-1: Without `settings.toml`, `Config::load` gives the same `Config` as before this sub-phase.
- AC-27.2-2: With a `settings.toml` that has only `[tts]` and `voice = 3`, `tts.voice` is 3, and `tts.num_steps` and each other field have the default.
- AC-27.2-3: When the defaults get a new key with a value and `settings.toml` does not change, the loaded `Config` has the new value.
- AC-27.2-4: With `dialog.cancel = ["stop"]` in `settings.toml`, `dialog.cancel` is `["stop"]` only.
- AC-27.2-5: With `[asr]` and `colour = 1` in `settings.toml`, the load fails, and the error names `colour`.
- AC-27.2-6: With `asr.second_pass_dir = ""` in `settings.toml`, Jarvis starts with no second pass, and the transcript is the first-pass text.
- AC-27.2-7: `git check-ignore` ignores `settings.toml`, `settings.toml.bak`, `settings.toml.trying`, `settings.toml.rollback` and `jarvis.env`.

**Proofs.**

- P-27.2-1 to P-27.2-7. Evidence: test.

---

### 27.2b Settings Form in the User File

**Goal:** Save the settings form into `settings.toml`, never into `jarvis.toml`. Each save of the form then stays after an upgrade.

- **Implements:** G24, G28. **Depends on:** 27.2.
- **Files:** modify `src/adapters/settings.rs`, `src/lib.rs`, `README.md` (the settings form saves `settings.toml`, `CLAUDE.md` workflow item 15).

**Model.**

- `settings::read` gives each field of `FIELDS` with its value from the merge of sub-phase 27.2, and the `[address]` entries of the merge.
- `settings::edit` edits the text of `settings.toml`. It sets each changed field, and it adds the table and the key when the text does not have them. The new value has the TOML type of the merged value. The other keys and their comments stay.
- The backup, the trial start marker and the rollback reason of sub-phases 12.9f and 12.9i move to `settings.toml.bak`, `settings.toml.trying` and `settings.toml.rollback`. Without `settings.toml`, the backup is an empty file, and a rollback puts the empty text back.
- Jarvis never writes `jarvis.toml`.

**Acceptance criteria.**

- AC-27.2b-1: A save of `tts.voice = 3` with no `settings.toml` writes `settings.toml` with only `[tts]` and `voice = 3`. `jarvis.toml` stays the same, byte for byte.
- AC-27.2b-2: After AC-27.2b-1, the form shows `tts.voice` as 3 and `tts.num_steps` with the default.
- AC-27.2b-3: A save of the form of address of `person.alex` adds `[address]` to `settings.toml` and keeps a comment that the file had before.
- AC-27.2b-4: When the trial start after a save fails, the next start puts the old `settings.toml` back, and the status shows `settings rolled back` with the reason. `jarvis.toml` stays the same.
- AC-27.2b-5: When `jarvis.toml` changes the default of `tts.num_steps` after AC-27.2b-1, the form shows the new default, and `tts.voice` stays 3.

**Proofs.**

- P-27.2b-1, P-27.2b-4. Argument: `edit` gets only the text of `settings.toml`, and the save writes only `settings.toml` and its backup. `begin` reads only the marker and the backup of `settings.toml` (P-12.9i-1). No step writes `jarvis.toml`.
- P-27.2b-2, P-27.2b-3, P-27.2b-5. Evidence: test.

---

### 27.3 Neutral Defaults

**Goal:** Remove the data of the house of the developer from the shipped files (the table of the phase preface). A new house then starts from defaults that fit it.

- **Implements:** G28. **Depends on:** 27.2b.
- **Files:** modify `jarvis.toml`, `intents.toml`, `addon/config.yaml`, `src/lib.rs`, `src/adapters/settings.rs`, `xtask/src/gates.rs`, `README.md` (the TV setting, `CLAUDE.md` workflow item 15). The tests that read `intents.toml` get the catalog with a TV from `src/testing/fakes.rs`: `src/testing/e2e.rs`, `src/app/conversation.rs`, `src/app/mute.rs`, `src/app/timers.rs`, `src/domain/decide.rs`, `src/domain/select.rs`, `src/domain/catalog.rs`, `src/domain/responses.rs`, `src/domain/mute.rs`.

**Model.**

- `jarvis.toml` changes as the table of the phase preface states, except `ha.url`, which sub-phase 27.5b removes. It gets the new top-level key `tv = ""`: the entity ID of the TV media player. An empty value means no TV.
- `load_catalog` replaces each `entity` of `intents.toml` that is exactly `{{ tv }}` with the value of `tv`, before the validation. `jarvis dataset` uses the same load. With `tv = ""`, the hot cache has no entity for the TV intents, so `decide` cannot act and gives `Defer` (G7).
- `FIELDS` gets a new group `TV` with `tv`.
- The structure test reads `jarvis.toml`, `intents.toml`, `responses.toml` and each file of `addon/`. It fails on each of these texts: `plex.local`, `192.168.`, `media_player.living_room`, `person.louis`, `carson_`, `Lady Lang`.

**Acceptance criteria.**

- AC-27.3-1: The structure test passes, and it fails for a copy of `jarvis.toml` that has `url = "http://plex.local:32400"`.
- AC-27.3-2: With `tv = "media_player.living_room"` in the test configuration, the TV tests of phases 18 and 21 pass with no change of their criteria.
- AC-27.3-3: With `tv = ""`, when `FakeClassifier` gives `tv_pause`, `FakeReasoner` gets the request, and `FakeHome` records no call.
- AC-27.3-4: The settings form lists `tv` in `TV`. A save of `tv` writes it into `settings.toml`.

**Proofs.**

- P-27.3-3. Argument: the TV intents have the target `entity`. The hot cache has no entity with the empty ID, so `selection` gives `None`. Then `serve` gives `None`, and `defer` gives `Defer` with `Job::Llm`, as in P-25.1-3.
- P-27.3-1, P-27.3-2, P-27.3-4. Evidence: test.

---

### 27.4 Service Checks

**Goal:** Add one check for each service of the setup page: HA, OpenAI, Plex and MQTT. The setup page then refuses a wrong URL or token before it saves.

- **Implements:** G28. **Depends on:** the last sub-phase of phase 26.
- **Files:** modify `src/ports.rs`, `src/adapters/ha.rs`, `src/adapters/openai.rs`, `src/adapters/plex.rs`, `src/adapters/mqtt.rs`.

**Model.**

- `CheckFailure` in `src/ports.rs`: `Unreachable` (no connection, or no answer in `CHECK_TIMEOUT` = 10 s) or `Refused` (the service refuses the token or the user).
- `ha::check(url, token, connector)` opens the WebSocket through `connector` (sub-phase 2.2) and sends the token. `auth_ok` gives `Ok`. `auth_invalid` gives `Refused`.
- `openai::check(base, key)` sends `GET <base>/v1/models` with the key. 200 gives `Ok`. 401 gives `Refused`.
- `plex::check(url, token)` sends `GET <url>/library/sections` with the header `X-Plex-Token`. 200 gives `Ok`. 401 gives `Refused`.
- `mqtt::check(url, username, password)` connects with `rumqttc` and waits for `CONNACK`. `Success` gives `Ok`. `NotAuthorized` and `BadUserNamePassword` give `Refused`.
- Each other result gives `Unreachable`. Sub-phase 27.5c calls the checks. The library is public, so the functions are not dead code before it.

**Acceptance criteria.**

- AC-27.4-1: With the fake HA server, the right token gives `Ok`, and a wrong token gives `Refused`. A closed port gives `Unreachable`.
- AC-27.4-2: With `wiremock`, the OpenAI check gives `Ok` for 200 and `Refused` for 401. A closed port gives `Unreachable`.
- AC-27.4-3: With `wiremock`, the Plex check gives `Ok` for 200 and `Refused` for 401, and the request has the header `X-Plex-Token`.
- AC-27.4-4: With `rumqttd` and one user, the MQTT check gives `Ok` for the right password. A fake broker that answers `CONNECT` with the `CONNACK` codes 4 and 5 gives `Refused`, because `rumqttd` closes the link after a wrong password and sends no `CONNACK`. A closed port gives `Unreachable`.

**Proofs.**

- P-27.4-1 to P-27.4-4. Evidence: test.

---

### 27.5 Setup Page

**Goal:** Add the `Setup` port and the server of the setup page. Sub-phase 27.5c then serves the page in setup mode.

- **Implements:** G28. **Depends on:** 27.4.
- **Files:** create `src/adapters/setup.rs`, `src/adapters/setup.html`. Modify `src/ports.rs`, `src/testing/fakes.rs`, `src/lib.rs` (the module), `Cargo.toml` (the `form` feature of `axum`).

**Model.**

- The `Setup` port has `save(form) -> Result<(), Vec<(Service, CheckFailure)>>`. `SetupForm` has `code`, `ha_url`, `ha_token`, `openai_key`, and the optional `plex_url`, `plex_token`, `mqtt_url`, `mqtt_username` and `mqtt_password`. `Service` is `Home`, `OpenAi`, `Plex` or `Mqtt`.
- `setup.html` is a static page with a form and no script. It has the fields of `SetupForm`, a hint for each token, and the default HA URL `http://homeassistant.local:8123`.
- `setup::serve(listener, setup, code)` serves one route, `/`:
  1. A request from a peer that `local` refuses gets 403.
  2. `GET` gives `setup.html`.
  3. `POST` with a `code` that is not `code` gives 403 with the text "Wrong setup code.", and calls no check.
  4. Else it calls `save`, one call at a time. `Err` gives 422 with one line for each failure, for example "Home Assistant: the token is refused.". A line names the service only and never repeats a value of the form.
  5. `Ok` gives 200 with "Saved. Jarvis starts again.". Then `serve` returns.
- `local(address) -> bool` is true for a loopback, private (RFC 1918), link-local or IPv6 unique-local address, and for an IPv4-mapped IPv6 address of these. It uses the `std` methods of `IpAddr`.
- `FakeSetup` records each form and gives a fixed result.

**Acceptance criteria.**

- AC-27.5-1: `GET /` from `127.0.0.1` gives 200 with each field of `SetupForm`.
- AC-27.5-2: `local` is true for `10.0.0.1`, `172.16.0.1`, `192.168.1.2`, `169.254.0.1`, `::1`, `fd00::1`, `fe80::1` and `::ffff:192.168.1.2`, and false for `8.8.8.8`, `172.32.0.1` and `2001:db8::1`. A request from a peer that is not local gets 403.
- AC-27.5-3: A `POST` with a wrong code gives 403, and `FakeSetup` records no form.
- AC-27.5-4: When `FakeSetup` gives `Refused` for `Home`, the `POST` gives 422 with "Home Assistant: the token is refused.", and `serve` continues.
- AC-27.5-5: When `FakeSetup` gives `Ok`, the `POST` gives 200, and `serve` returns.

**Proofs.**

- P-27.5-3. Argument: step 3 compares the code before step 4, the only step that calls `save`.
- P-27.5-1, P-27.5-2, P-27.5-4, P-27.5-5. Evidence: test.

---

### 27.5b Setup Save

**Goal:** Save the values of a checked setup form: the URLs into `settings.toml` and the tokens into `jarvis.env`. Sub-phase 27.5c then calls the save from the setup page.

- **Implements:** G28. **Depends on:** 27.2b, 27.5.
- **Files:** modify `src/lib.rs`, `src/adapters/settings.rs`, `src/adapters/ha.rs` (the test configuration sets `url`), `jarvis.toml`, `README.md` (`ha.url` in `settings.toml`, `CLAUDE.md` workflow item 15).

**Model.**

- `ha.url` becomes optional: an absent or empty value is not set. `jarvis.toml` has no `ha.url`. Until sub-phase 27.5c, a start without `ha.url` fails, and the error names `ha.url`. The README tells you to put `ha.url` into `settings.toml`.
- `install(path, form)` in `src/lib.rs` saves `form` for the configuration file `path`:
  1. It makes the HA WebSocket URL from the HA URL: `http` becomes `ws`, `https` becomes `wss`, and the path is `/api/websocket`.
  2. It saves `ha.url`, and `plugins.plex.url` and `mqtt.url` when they are set, into `settings.toml` as the settings form does (sub-phase 27.2b), with `settings::edit_urls`. When the merged configuration fails the checks of the start, it changes no file. A failed first start puts the old file back.
  3. Then `settings::write_env` sets `HA_TOKEN` and `OPENAI_API_KEY`, and `PLEX_TOKEN`, `MQTT_USERNAME` and `MQTT_PASSWORD` when they are set, in `jarvis.env` in the folder of `path`.
- `settings::write_env(path, entries)` keeps the other lines of the file, writes each value in single quotes, writes atomically and sets the mode 600. A value with `'` or a line break gives an error, and the file does not change. The systemd unit (sub-phase 27.8) and the `sh` start command of the Docker image (sub-phase 27.9) both read single-quoted values. Jarvis does not read the file.

**Acceptance criteria.**

- AC-27.5b-1: `install` with the HA URL `http://127.0.0.1:8123` and no `settings.toml` writes `[ha]` with `url = "ws://127.0.0.1:8123/api/websocket"` and an empty `settings.toml.bak`. With Plex and MQTT URLs, the file also has `[plugins.plex]` and `[mqtt]` with `url`. A comment of the old `settings.toml` stays. The HA URL `https://127.0.0.1:8123/lovelace/?a=1#b` gives `wss://127.0.0.1:8123/api/websocket`. With the HA URL `http://127.0.0.1`, the start connects to the port 80.
- AC-27.5b-2: `write_env` on a file with the mode 644, the line `JARVIS_WEB_TOKEN=x` and an old `HA_TOKEN` line sets `HA_TOKEN` and `OPENAI_API_KEY` in single quotes, keeps the `JARVIS_WEB_TOKEN` line and gives the mode 600. A missing file is made. A value with `'` gives an error, and the file does not change.
- AC-27.5b-3: An `install` whose merged configuration fails the checks of the start changes no file.
- AC-27.5b-4: The shipped `jarvis.toml` has no `ha.url`. A start without `ha.url` fails, and the error names `ha.url`.

**Proofs.**

- P-27.5b-3. Argument: the check of the merged configuration comes before the first write.
- P-27.5b-1, P-27.5b-2, P-27.5b-4. Evidence: test.

---

### 27.5c Setup Mode

**Goal:** Start in setup mode when the HA URL or a required token is not set, save the checked values of the setup page, and start again in normal mode. A new host then needs no edit of a file.

- **Implements:** G28. **Depends on:** 27.5b.
- **Files:** modify `src/lib.rs`, `src/adapters/setup.rs`, `README.md` (the setup page, `CLAUDE.md` workflow item 15).

**Model.**

- After `begin`, `serve` starts in setup mode when `ha.url` is not set, or when `HA_TOKEN` or `OPENAI_API_KEY` is not set or is empty. Both modes need `JARVIS_WEB_TOKEN`, and setup mode uses it as the setup code.
- Setup mode loads no model, opens no HA connection and serves no Wyoming port. It binds `web.listen` and ends the trial start of sub-phase 27.2b. Thus the next start does not roll back the save. It logs `setup mode: open http://<host>:<port>/` and runs `setup::serve` with `Installer`. After the save, `serve` gives `Ended::Restart`. Thus Jarvis exits with code 75, and the process manager starts it again. A shutdown signal gives `Ended::Stop`.
- `serve_setup` runs the page with an `Installer` on an OpenAI base URL. `run` gives `https://api.openai.com`. The tests give the URL of `wiremock`.
- `Installer` in `src/lib.rs` implements `Setup`:
  1. It runs the checks of sub-phase 27.4 at the same time: HA and OpenAI, Plex when `plex_url` is set, and MQTT when `mqtt_url` is set. The HA check uses the WebSocket URL of 27.5b step 1 and the `connector` of the start.
  2. With one or more failures, it changes no file.
  3. Else it calls `install` (sub-phase 27.5b). A file error gives `Err` with no failure, and the log has the reason.
- `setup::serve` gives 500 with "Jarvis cannot save the settings. The log has the reason." for `Err` with no failure, and continues.
- Jarvis has no TLS client for HA. Thus an `https` URL gives `Unreachable` for `Home`. The install guide (sub-phase 27.11) names the `http` URL.

**Acceptance criteria.**

- AC-27.5c-1: With the shipped `jarvis.toml`, a CPU `settings.toml` and only `JARVIS_WEB_TOKEN` set, `run` serves the setup page on `web.listen`, and a connection to `listen` is refused.
- AC-27.5c-2: With an `Installer` on the `wiremock` base, a `POST` with the HA URL `http://127.0.0.1:<port>` of the fake HA, its token, and an OpenAI key that `wiremock` accepts gives 200. `settings.toml` has `[ha]` with `url = "ws://127.0.0.1:<port>/api/websocket"`. `jarvis.env` has the mode 600, `HA_TOKEN`, `OPENAI_API_KEY` and the old `JARVIS_WEB_TOKEN` line. `serve_setup` gives `Ended::Restart`.
- AC-27.5c-3: With a wrong HA token, the `POST` gives 422, and `settings.toml` and `jarvis.env` do not change.
- AC-27.5c-4: With Plex and MQTT values that their fake servers accept, `settings.toml` also has `[plugins.plex]` with `url` and `[mqtt]` with `url`, and `jarvis.env` has `PLEX_TOKEN`, `MQTT_USERNAME` and `MQTT_PASSWORD`.
- AC-27.5c-5: With `ha.url` in `settings.toml` and no `HA_TOKEN`, Jarvis starts in setup mode. Without `JARVIS_WEB_TOKEN`, the start fails, and the error names it.
- AC-27.5c-6: When `FakeSetup` gives `Err` with no failure, the `POST` gives 500 with "Jarvis cannot save the settings. The log has the reason.", and `serve` continues.

**Proofs.**

- P-27.5c-3. Argument: step 2 returns before step 3, the only step that writes a file.
- P-27.5c-1, P-27.5c-2, P-27.5c-4, P-27.5c-5, P-27.5c-6. Evidence: test.

---

### 27.6 First Training Run

**Goal:** Start one training run after the setup, when Jarvis is first connected to HA. The first System One model then learns the names of the house, not only the seed examples of the install.

- **Implements:** G16, G28. **Depends on:** 27.5c.
- **Files:** modify `src/domain/training.rs`, `src/app/training.rs`, `src/lib.rs`, `README.md` (the first training run, `CLAUDE.md` workflow item 15).

**Model.**

- `TrainingState` gets `after_setup: bool`, false when the field is absent. The save of `Installer` (sub-phase 27.5c) sets it to true in `train.state`. `training.qnt` does not change: the start is its `voiceStart` action.
- After the first snapshot of the hot cache in normal mode, when `after_setup` is true, Jarvis starts a run as "Start training" does (the `voiceStart` action, sub-phases 13.9c and 13.11). When the run starts, Jarvis saves the state with `after_setup` false. Thus a failed run does not start again by itself, and "Start training" can try again.
- The run is a normal local run: it mutes the satellites, pauses Jarvis and takes the contexts from the areas of the hot cache (sub-phases 13.10e and 13.12).

**Acceptance criteria.**

- AC-27.6-1: After the save of AC-27.5c-2, `train.state` has `after_setup` true. After the first snapshot of the next start, `FakeTrainer` records one call with a change count of 0. The saved state has `after_setup` false.
- AC-27.6-2: When the state has no `after_setup`, `FakeTrainer` records no call at the start.

**Proofs.**

- P-27.6-1, P-27.6-2. Argument: the start step calls `voice` only for `after_setup`, and `voice` starts at most one run (P-13.11-1).

---

### 27.7 fp16 Model Download

**Goal:** Download the fp16 STT files from the model release `fp16-models` (decision 47). The install script, the runner and `just gpu-models` then need no copy by hand.

- **Implements:** G17, G18, G28. **Depends on:** field log step 1.
- **Files:** modify `justfile`, `xtask/src/gates.rs`.

**Model.**

- `copy-fp16` first downloads each file of its list that is missing in `fp16_models` or has a wrong SHA-256, from `https://github.com/louislang/ha-jarvis/releases/download/fp16-models/`, and `NOTICE.md`. Then it checks the sums and copies, as today. The runner keeps `/opt/jarvis-models/fp16`, so it downloads only a missing file.

**Acceptance criteria.**

- AC-27.7-1: The structure test finds the URL of the model release, `NOTICE.md` and the download of each file of `nemotron_fp16_sums` and `parakeet_fp16_sums` in `copy-fp16`, before the sum check.

**Proofs.**

- P-27.7-1. Evidence: test.

---

### 27.8 Install Script

**Goal:** Install or upgrade Jarvis with one command. The script installs the release, the models and the System One model, and starts Jarvis in setup mode.

- **Implements:** G17, G28. **Depends on:** 27.5c, 27.7.
- **Files:** create `install.sh`. Modify `.github/workflows/release.yml`, `xtask/src/gates.rs`, `README.md` (the install command, `CLAUDE.md` workflow item 15).

**Model.**

- The command is `curl -sSfL https://github.com/louislang/ha-jarvis/releases/latest/download/install.sh | sudo sh`. The release workflow writes the tag into `install.sh` and attaches it to the release. Thus each script installs its own release.
- The Linux archive also has `jarvis.toml`, `intents.toml`, `responses.toml`, `sherpa-cuda.config`, `justfile`, `install.sh` and `train/` without the tests. One Linux archive serves the GPU and the CPU (decision 46).
- The script is POSIX `sh`. `JARVIS_PREFIX` (default `/opt/jarvis`) is the folder. `JARVIS_ARCHIVE` is a local archive in place of the download. `JARVIS_UNIT_DIR` (default `/etc/systemd/system`) is the folder of the unit. The steps:
  1. It stops when the host is not Linux x86-64. On a host with `apt-get`, it installs `curl`, `bzip2`, `perl` and `ca-certificates` when one is missing.
  2. When `systemctl` is on `PATH`, it stops the unit `jarvis` when it runs, and it adds the system user `jarvis` in the groups `video` and `render` when the user is missing.
  3. It extracts the archive into the folder, over the old shipped files. The archive has no file of your settings or of the data, so they stay.
  4. It uses `just` and `uv` from `PATH`, or downloads their pinned versions with their SHA-256 into `bin/`.
  5. It runs `just models`. When `nvidia-smi -L` succeeds, it also runs `just fp16_models=<folder>/models/fp16 gpu-models`.
  6. When `.venv` is missing, it makes it with Python 3.12 through `uv`. `UV_PYTHON_INSTALL_DIR` is `<folder>/python`, because the user `jarvis` cannot read `/root`, and a new container keeps only the volume (sub-phase 27.9). Then it runs `uv pip install --torch-backend auto ./train`.
  7. When `jarvis.env` is missing, it writes it with the mode 600 and `JARVIS_WEB_TOKEN`: 64 hexadecimal characters from `/dev/urandom`. With no GPU, when `settings.toml` is missing, it writes the CPU keys of sub-phase 27.2.
  8. When `models/system-one/fixture/model.onnx` is missing, it runs `jarvis dataset` and `train/train.py` as `just fixture-model` does, with `--device cuda` or `--device cpu`.
  9. When `systemctl` is on `PATH`, it writes the unit `jarvis.service` (decision 46), gives the folder to `jarvis`, and runs `systemctl daemon-reload` and `systemctl enable --now jarvis`.
  10. It prints the version, the setup page URL `http://<host address>:10701/`, the setup code at the first install, and the values of the add-on options `url` and `token`.

**Acceptance criteria.**

The tests run on Linux. They run `install.sh` with a temporary folder, a temporary unit folder and `JARVIS_ARCHIVE` set to a fixture archive. Stub commands on `PATH` (`just`, `uv`, `systemctl`, `useradd`, `chown`, and `nvidia-smi` for the GPU) record their arguments. The fixture `jarvis` records its arguments.

- AC-27.8-1: With no `nvidia-smi`, the folder has the archive files, and `jarvis.env` has the mode 600 and one `JARVIS_WEB_TOKEN` line with 64 hexadecimal characters. `settings.toml` has the CPU keys. The stub `uv` records `UV_PYTHON_INSTALL_DIR` with `<folder>/python`. The records have `just models` and no `gpu-models`, then `jarvis dataset`, `train.py` with `--device cpu`, and `systemctl enable --now jarvis`. The output has the setup code.
- AC-27.8-2: With an `nvidia-smi` that succeeds, the records have `gpu-models` and `train.py` with `--device cuda`, and the folder has no `settings.toml`.
- AC-27.8-3: A second run with a fixture archive that has another `jarvis.toml` replaces `jarvis.toml`. `settings.toml`, `jarvis.env` and a file `jarvis.db` stay the same, byte for byte. The records have `systemctl stop jarvis` before the extract, and no second `jarvis dataset`.
- AC-27.8-4: The unit has `User=jarvis`, `WorkingDirectory`, `EnvironmentFile` with `jarvis.env`, `LD_LIBRARY_PATH` and `ORT_DYLIB_PATH` of the folder, `Restart=on-failure` and `RestartForceExitStatus=75`.
- AC-27.8-5: The structure test finds in the release job the tag in the copy of `install.sh`, the upload of `install.sh` and each file of the archive.

**Proofs.**

- P-27.8-3. Argument: steps 7 and 8 write only missing files, and the archive has no file of your settings or of the data (step 3).
- P-27.8-1, P-27.8-2, P-27.8-4, P-27.8-5. Evidence: test.

---

### 27.9 Docker Image

**Goal:** Publish a CUDA image and a CPU image of each release, and a compose file that runs one of them (decision 49). A host with Docker then installs and upgrades Jarvis with no install step on the host.

- **Implements:** G17, G28. **Depends on:** 27.8.
- **Files:** create `Dockerfile`, `compose.yaml`. Modify `.github/workflows/release.yml`, `xtask/src/gates.rs`, `README.md` (the Docker install, `CLAUDE.md` workflow item 15).

**Model.**

- `Dockerfile` has `ARG BASE` and `FROM ${BASE}`. It installs `curl`, `bzip2`, `perl` and `ca-certificates` with `apt-get`. It copies `jarvis.tar.gz` of the build folder to `/usr/local/share/jarvis.tar.gz`, and extracts its `install.sh` into `/usr/local/bin`.
- It sets `JARVIS_ARCHIVE=/usr/local/share/jarvis.tar.gz`, `LD_LIBRARY_PATH=/opt/jarvis` and `ORT_DYLIB_PATH=/opt/jarvis/libonnxruntime.so`. It has `VOLUME /opt/jarvis`, `WORKDIR /opt/jarvis` and `EXPOSE 10700 10701`.
- The start command is `sh -c` with `install.sh && set -a && . ./jarvis.env && set +a && exec ./jarvis serve jarvis.toml`. Thus each start installs or upgrades the volume (sub-phase 27.8), and a failed install does not start Jarvis. Setup mode, the setup code and the exit code 75 after a save are the same as on a host (sub-phase 27.5c).
- `compose.yaml` has the services `cpu` and `gpu`, each with the profile of its name. Each has the image `ghcr.io/louislang/jarvis:<tag>-cpu` or `ghcr.io/louislang/jarvis:<tag>-cuda`, the ports `10700:10700` and `10701:10701`, the named volume `jarvis` on `/opt/jarvis`, and `restart: unless-stopped`. `<tag>` is the release tag, for example `v1.0.0`. Only `gpu` has `deploy.resources.reservations.devices` with `driver: nvidia`, `count: all` and `capabilities: [gpu]`.
- The release workflow gets the job `image` with `needs: build`, `packages: write` and a matrix of two entries: `cuda` with `BASE=nvidia/cuda:12.8.1-cudnn-runtime-ubuntu24.04`, and `cpu` with `BASE=ubuntu:24.04`. It downloads the Linux archive as `jarvis.tar.gz`, builds the image, logs in to `ghcr.io` with `GITHUB_TOKEN`, pushes `ghcr.io/<owner>/jarvis:<tag>-<entry>` and inspects its manifest, as the training image job did (sub-phase 3.10).
- The `release` job gets `needs: image`. It writes the tag into `compose.yaml` as into `install.sh`, and attaches `compose.yaml` to the release.

**Acceptance criteria.**

- AC-27.9-1: The structure test finds in `Dockerfile` `ARG BASE`, `FROM ${BASE}`, the copy of `jarvis.tar.gz`, the extract of `install.sh`, `JARVIS_ARCHIVE`, `LD_LIBRARY_PATH`, `ORT_DYLIB_PATH`, `VOLUME /opt/jarvis` and `WORKDIR /opt/jarvis`.
- AC-27.9-2: The gate test runs the start command of `Dockerfile` in a temporary folder. A stub `install.sh` on `PATH` writes `jarvis.env` with `HA_TOKEN=a`. The stub `jarvis` records the arguments `serve jarvis.toml` and `HA_TOKEN=a`. With a stub `install.sh` that fails, the stub `jarvis` records nothing.
- AC-27.9-3: The structure test reads `compose.yaml`. The services `cpu` and `gpu` have their profiles, images, ports, volume and restart policy. Only `gpu` has the device reservation with `driver: nvidia`.
- AC-27.9-4: The structure test finds in the release workflow the job `image` with its two matrix entries, `packages: write`, the build with `BASE`, and the push to `ghcr.io`. The `release` job has `needs: image`, the tag in the copy of `compose.yaml` and its upload.

**Proofs.**

- P-27.9-1 to P-27.9-4. Evidence: test.

---

### 27.10 Clean-Host Check

**Goal:** Before each release, install the release in a new Ubuntu 24.04 container on the CPU, and check that Jarvis starts in setup mode and answers the setup page. A release then cannot publish an install that fails on a clean host.

- **Implements:** G17, G28. **Depends on:** 27.9.
- **Files:** modify `.github/workflows/release.yml`, `xtask/src/gates.rs`.

**Model.**

- The job `clean-host` runs on `ubuntu-latest` with `needs: build` and `timeout-minutes: 60`. It downloads the Linux archive as `jarvis.tar.gz` and builds the image of `Dockerfile` with `BASE=ubuntu:24.04`, as the `cpu` entry of `image` does. Thus the container is a clean Ubuntu 24.04 host, and its start runs `install.sh` on an empty volume.
- It starts the container with `-p 10701:10701`. It runs `curl` on `http://127.0.0.1:10701/` with retries for up to 50 minutes. The start downloads the models, Python and `torch`, and trains the fixture model on the CPU before Jarvis listens.
- The check passes when the page gives 200 with the field `ha_url`, a `POST` with the code `wrong` gives 403, and the log of the container has `setup mode: open`. At the end, the job prints the log of the container.
- `image` gets `needs: clean-host`. Thus a failed check pushes no image, and `release` publishes no release.
- A PR cannot run the check. The archive exists only in the `build` job of the release workflow. The start also downloads from the network, and the tests of `rust-test` use only local servers (`02-rules.md` section 6.2).
- The GPU install has no job. The GPU runner hosts live Jarvis, and a check there stops the unit `jarvis`. Field log step 6 checks it.

**Acceptance criteria.**

- AC-27.10-1: The structure test finds in the job `clean-host` `needs: build`, the build of `Dockerfile` with `BASE=ubuntu:24.04`, the start with port 10701, and `curl` of `http://127.0.0.1:10701/` with retries. It also finds the checks of `ha_url`, of 403 for the code `wrong`, and of `setup mode: open` in the log.
- AC-27.10-2: The job `image` has `needs: clean-host`, and the job `release` has `needs: image`.

**Proofs.**

- P-27.10-1, P-27.10-2. Evidence: test.

---

### 27.11 Install Guides

**Goal:** Write the guides that take a new user from an empty host to a first voice request, and replace the Quickstart of `README.md` with links to them. A user then installs Jarvis from short guides, not from the specification.

- **Implements:** G28. **Depends on:** 27.10.
- **Files:** create `docs/guide/install.md`, `docs/guide/setup.md`, `docs/guide/satellites.md`, `docs/guide/addon.md`. Modify `README.md`, `xtask/src/gates.rs`.

**Model.**

- A guide PR is a sub-phase PR, not a spec PR. The docs-only rule (`02-rules.md` section 7.3) covers `docs/guide/`, but the PR also changes `xtask/src/gates.rs`, so `gpu-test` runs. A guide uses STE (`00-overview.md` section 0): numbered steps, one action in each step. The examples use `person.alex`, `homeassistant.local` and `<host>`, because the house-data texts of sub-phase 27.3 are not permitted.
- `install.md`: the requirements (Linux x86-64, an optional NVIDIA GPU with its driver, HA with satellites, an OpenAI API key, and optionally Music Assistant, Plex and an MQTT broker). The install command of sub-phase 27.8 and its output. The Docker install: the NVIDIA container toolkit for the GPU, the download of `compose.yaml` from the latest release, `docker compose --profile gpu up -d` or `docker compose --profile cpu up -d`, and `docker compose logs` for the setup code. The upgrade: the same command, or a new `compose.yaml`. The files that an upgrade keeps (decision 44). Port 10700 only from the HA host (`01-architecture.md` section 10).
- `setup.md`: the setup page URL and the setup code. Each field, and where to get its value: the long-lived access token of the HA profile, an OpenAI API key, the Plex token and an MQTT user. In Docker, the HA URL has the IP address of HA, because a container does not resolve `.local` names. Each failure line and its fix. The start in normal mode and the first training run (sub-phase 27.6).
- `satellites.md`: the Wyoming integration with the host and port 10700. The Assist pipeline with Jarvis for speech-to-text, conversation and text-to-speech, and "Prefer handling commands locally" off. The pipeline and the area of each satellite. The presence sensors with a device class (decision 23) and the trackers of the people. The wake word "Hey Jarvis".
- `addon.md`: the add-on repository, the install, the options `url` and `token` that the install prints, and "Show in sidebar". The Jarvis tab: the review, the marks, the person list of a request, the unmute and the clip sessions.
- `README.md`: the Quickstart becomes the install command and a link to each guide of this sub-phase.

**Acceptance criteria.**

- AC-27.11-1: The structure test finds each guide of this sub-phase, and a link to each in `README.md`. `README.md` has no `## Quickstart`. Each relative link of `README.md` and of each `docs/guide/*.md` names a file of the repository.
- AC-27.11-2: `README.md` and `docs/guide/install.md` have the install command of sub-phase 27.8. `install.md` has `docker compose --profile gpu up -d` and `docker compose --profile cpu up -d`.
- AC-27.11-3: No `docs/guide/*.md` has a house-data text of sub-phase 27.3. The test fails for a copy of `setup.md` with `192.168.1.65`.

**Proofs.**

- P-27.11-1 to P-27.11-3. Evidence: test.

---

### 27.11b Use Guides

**Goal:** Write the guides of daily use, and move the capability table out of `README.md`. `README.md` then has only what Jarvis is, the install command and the links to the guides.

- **Implements:** G28. **Depends on:** 27.11.
- **Files:** create `docs/guide/requests.md`, `docs/guide/timers.md`, `docs/guide/music-and-tv.md`, `docs/guide/settings.md`, `docs/guide/troubleshooting.md`. Modify `README.md`, `xtask/src/gates.rs`.

**Model.**

- The guides obey the rules of sub-phase 27.11. Each row of the capability table of `README.md` goes to one guide, and the examples use `person.alex`.
- `requests.md`: the rows of the requests that are not music, TV or timers. How Jarvis learns: the marks, the training runs, the learned intents, the prefetch and the plugin requests.
- `timers.md`: the helpers `timer.jarvis_1` to `timer.jarvis_5` with "Restore", the pipeline with `conversation.home_assistant` for the LED ring, the ring and "stop".
- `music-and-tv.md`: Music Assistant, the speaker groups and shuffle. The TV: the Apple TV with Plezy and the HA Apple TV integration, the setting `tv` (sub-phase 27.3), and the Plex plugin with its URL and token.
- `settings.md`: `settings.toml` over `jarvis.toml` (decision 44), the settings form and the rollback, the form of address, and `jarvis.env` with its variables (`01-architecture.md` section 9). An edit by hand and the restart: `systemctl restart jarvis` or `docker compose restart`. The status entity through MQTT, and `learn.plugin_requests`.
- `troubleshooting.md`: the logs (`journalctl -u jarvis` and `docker compose logs`). The setup page refuses the peer or the code. The failure lines of the setup, and `.local` names in Docker. The down page of the Jarvis tab and `settings rolled back`. The CUDA provider (`nvidia-smi` and the container toolkit), a failed training run, and quiet audio (`asr.input_gain`).
- `README.md`: what Jarvis is (its first two paragraphs of today), the install command, a link to each guide, and the part `## Development`.

**Acceptance criteria.**

- AC-27.11b-1: Each `docs/guide/*.md` of `01-architecture.md` section 8 exists, and `README.md` links each. `README.md` has at most 30 lines and no table.
- AC-27.11b-2: `README.md` has no house-data text of sub-phase 27.3.
- AC-27.11b-3: `docs/guide/settings.md` names each environment variable of `01-architecture.md` section 9.

**Proofs.**

- P-27.11b-1 to P-27.11b-3. Evidence: test.

## Field Log

These steps are not tests and gate nothing.

1. Before sub-phase 27.7, make the model release once on the MacBook: `gh release create fp16-models --latest=false --title "fp16 speech models" models/fp16/*.fp16.* models/fp16/NOTICE.md`. With `--latest=false`, the install URL stays on the newest `v*` release. The largest file has 1 218 545 664 bytes, less than the limit of 2 GiB for each asset.
2. After sub-phase 27.8, run `just release 0.2.0`, merge the PR, and push the tag `v0.2.0`. Make sure that the release has the notes and `install.sh`. Version 1.0.0 comes after the last sub-phase of the phase.
3. On a second machine with Ubuntu 24.04 and no GPU, run the install command. Record the time. Open the setup page, give the HA URL, the HA token and the OpenAI key, and make sure that Jarvis starts again in normal mode. Add the Wyoming integration and a pipeline for the Office satellite. Install the add-on with the printed `url` and `token`. Say "Hey Jarvis, turn on the lights". On the second machine, save a field in the settings form. Run the install command again. Make sure that the field keeps its value.
4. Upgrade the GPU host from 0.1.x. Stop the unit `jarvis`. Copy the data files (`01-architecture.md` section 8) and `models/system-one/` from the old folder to `/opt/jarvis`. Copy the tokens of the old environment file to `/opt/jarvis/jarvis.env` with the mode 600. Write `/opt/jarvis/settings.toml` from your settings: the `[address]` entries, `[plugins.plex]` with `url = "https://plex.lang.sh"`, `[mqtt]` with `url = "mqtt://192.168.1.128:1883"`, `tv = "media_player.living_room"` and `learn.plugin_requests`. These values come from your settings, never from the defaults. Then run the install command. Make sure that the settings form shows these values, the status entity is `online`, and the Office satellite answers.
5. After the first release with sub-phase 27.9, open the package `jarvis` in the GitHub packages of the account. Make sure that it is public. A new package can be private, and then `docker compose` cannot pull it without a login.
6. On the GPU host, install the NVIDIA container toolkit. Stop the unit `jarvis`. Download `compose.yaml` of the release, and run `docker compose --profile gpu up -d`. Make sure that the log shows the download of the fp16 files, a fixture training run with `--device cuda`, and `setup mode: open`. Give the setup page the IP address of HA, the tokens of `/opt/jarvis/jarvis.env` and the OpenAI key. Say "Hey Jarvis, turn on the office lights" on the Office satellite. Make sure that the log shows the CUDA execution provider. Then run `docker compose down -v`, and start the unit `jarvis` again.
7. After sub-phase 27.11b, on the machine of step 3, remove `/opt/jarvis` and the unit `jarvis`. Install Jarvis again with `docker compose --profile cpu up -d`, and follow only `README.md` and the guides to the first voice request and a timer. Record each step that a guide does not make clear, and correct the guide in a fix PR.
