# Phase 21: TV Resume and Rewind

This phase adds a TV resume, a TV rewind and a bare "resume". "Pause the TV" has no opposite today, and "resume" acts only on the speaker of the room (`music_resume`, sub-phase 18.16). The work order follows the phase index (`00-overview.md` section 2), so this phase comes after phase 20.

You chose these rules (2026-11-15 and 2026-11-17):

- "Resume the TV" calls `media_player.media_play` on the TV. "Rewind" calls `media_player.media_seek` backward on the TV.
- A bare "rewind" or "go back" goes back 30 s. A spoken amount ("go back two minutes", "rewind ten seconds") is used as said.
- A bare "resume" or "unpause" resumes what was paused last in the room of the satellite: the TV or the speaker. "Resume the TV" and "resume the music" pick one.
- Jarvis never shuffles TV shows, movies or Plex titles. Only music plays shuffled (sub-phase 18.19d).

The TV intents act on the Apple TV `media_player.living_room` from each room (sub-phase 18.19b). Thus "the TV of the room" is this Apple TV, and `tv_resume` and `tv_rewind` act on it as `tv_pause` does. Thus each room has a TV for these two intents. A bare "resume" is about the room, so it counts the TV only when the hot cache puts the TV in the area of the satellite (`01-architecture.md` decision 39).

"Paused last" comes from the hot cache: the target of each candidate intent that is `paused`, and its `last_updated`. Jarvis stores no new state, so no table, no Quint model and no conformance sub-phase is necessary. The choice reads the hot cache once at the request, as the title match of sub-phase 18.9 reads the title list.

Each sub-phase adds intents at the end of `intents.toml`, so the contexts of the existing examples do not change (the preface of phase 18). `just fixture-model` trains the fixture model again. When the fixture model does not learn a new example, the PR changes the examples, not the tests. New seeds can lower the probability of other intents (sub-phase 18.19f). Thus each PR measures the light commands of AC-9.2-5. The new intents change `catalog_hash`, so the first training check after the release starts a training run (sub-phase 13.15). The live model knows the new intents only after that run.

---

### 21.1 TV Resume and Rewind

**Goal:** Add the intents `tv_resume` and `tv_rewind`, and the template filter `seconds`. "Resume the TV" then plays the TV again, and "go back two minutes" moves the play position back by 120 s.

- **Implements:** G3. **Depends on:** 20.11.
- **Files:** modify `src/domain/responses.rs`, `intents.toml`, `responses.toml`, `src/domain/catalog.rs` (tests only), `src/domain/decide.rs` (tests only), `src/adapters/onnx.rs` (tests only), `README.md` (the TV row, `CLAUDE.md` workflow item 15).

**Model.**

- `seconds(value) -> Result<u32, minijinja::Error>` in `src/domain/responses.rs`: the seconds of `timers::duration(value)` (sub-phase 19.2). `None` gives an error. `environment` adds it as the filter `seconds`, next to `number` (sub-phase 18.9). Thus "two minutes" gives 120, and "half an hour" does not render.
- `tv_resume`: `media_player.media_play`, `target = "entity"`, `entity = "media_player.living_room"`. Examples: "resume the tv", "unpause the tv", "resume the show", "resume the movie", "unpause the movie", "start the tv again". Pool: `Resuming the TV.`, `Right away, {{ address }}.`, `I will resume the TV for you, {{ address }}.` It has no verbs, because `music_resume` already has "Resume" and "Unpause" (sub-phase 18.18).
- `tv_rewind`: `media_player.media_seek`, `target = "entity"`, `entity = "media_player.living_room"`, `optional = ["duration"]`, `verbs = ["Rewind"]`. `data = { seek_position = "{{ [entity.position - (duration | seconds if duration else 30), 0] | max }}" }`. Examples: "rewind", "go back", "rewind the tv", "rewind the show", "rewind [ten seconds](duration)", "go back [two minutes](duration)", "rewind the movie [thirty seconds](duration)", "go back [one minute](duration) on the tv". Pool: `Rewinding.`, `Right away, {{ address }}.`, `Going back for you, {{ address }}.`
- The seek target is the play position at the time of the request minus the seconds, and 0 when that is less than 0. `entity.position` is the position of `position` (sub-phase 18.10): `media_position`, plus the seconds since `media_position_updated_at` while the TV plays. A missing optional slot is an empty string (sub-phase 4.5d), so a bare "rewind" goes back 30 s. The data value is one expression, so it keeps its number type (sub-phase 4.5d). `max` is a built-in filter of `minijinja`.
- A TV without `media_position` or without a state in the hot cache, or a duration that `seconds` does not read, gives `Defer` with `Job::Llm`, as `tv_skip` does (AC-18.10-5). System Two then answers.
- The two intents play no title and have no `mode`, so no Plezy link changes and nothing shuffles.
- These do not change: `decide`, `validate_catalog`, `music_resume`, `music_previous` ("go back a song"), the timer intents ("resume the timer") and the other TV intents. AC-3.12-1 checks that their trained examples keep their intents.
- The tests of AC-3.2-1 and AC-3.2c-2 get the two names. AC-15.9e-1 checks the address responses of the two pools.

**Acceptance criteria.**

- AC-21.1-1: `seconds` gives 120 for "two minutes", 10 for "ten seconds" and 30 for "30 seconds". It gives an error for "half an hour" and "".
- AC-21.1-2: When the intent is `tv_resume` from the Office satellite, the call is `media_player.media_play` with the target `media_player.living_room`.
- AC-21.1-3: When the TV is `paused` with `media_position = 600`, the `tv_rewind` call is `media_player.media_seek` with `seek_position = 570` as a number with no slot, 480 with `duration = two minutes`, and 590 with `duration = ten seconds`.
- AC-21.1-4: When the TV is `playing` with `media_position = 600` and `media_position_updated_at` 60 s before `now`, the `tv_rewind` call with no slot has `seek_position = 630`.
- AC-21.1-5: When the TV is `paused` with `media_position = 20`, the `tv_rewind` call with no slot has `seek_position = 0`.
- AC-21.1-6: When the TV has no `media_position`, or the slot is `duration = half an hour`, the result of `tv_rewind` is `Defer` with `Job::Llm`.
- AC-21.1-7: When `intents.toml` and `responses.toml` are read, `validate_catalog` and `validate_pools` return `Ok`.
- AC-21.1-8: When the fixture model gets each trained example of `tv_resume` and `tv_rewind` with the context `area: none`, the top label is the intent of the example, and the slots are those of its markup.
- AC-21.1-9: When the fixture model gets "turn on the office lights", "office lights on" and "turn the office lights on" with the context `area: none`, the top label is `lights_on` with a probability of `model.commit_threshold` or more.

**Proofs.**

- P-21.1-1 (AC-21.1-1). Ensures: `seconds(value)` is `Ok(s)` when `duration(value)` is `Some(s)`, and an error when it is `None`. Argument: `seconds` makes one match on `duration` (P-19.2-2).
- P-21.1-2. Evidence: test. The rules are P-4.5c-1 and P-18.19b-1.
- P-21.1-3 to P-21.1-5. Evidence: test. The rules are P-18.10-2, P-21.1-1 and P-4.5d-1. The subtraction and `max` run in `minijinja` (`02-rules.md` section 5, rule 5).
- P-21.1-6. Evidence: test. Without `position`, or with an error of `seconds`, the expression does not evaluate, which gives `Defer` with `Job::Llm` (sub-phase 4.5d).
- P-21.1-7 to P-21.1-9. Evidence: test. The probabilities come from the model file (`02-rules.md` section 5, rule 5).

---

### 21.2 Bare Resume

**Goal:** Add the intent `resume` and the choice of what it resumes. A bare "resume" then plays again the TV or the speaker that was paused last in the room, and says "Nothing is paused." when nothing is.

- **Implements:** G3, G9. **Depends on:** 21.1.
- **Files:** modify `src/domain/select.rs`, `src/app/conversation.rs`, `intents.toml`, `responses.toml`, `src/domain/catalog.rs` (tests only), `src/adapters/onnx.rs` (tests only), `README.md` (the bare resume, `CLAUDE.md` workflow item 15).

**Model.**

- `RESUMES = ["music_resume", "tv_resume"]`, a constant in `src/domain/select.rs`: the candidates of a bare resume, in this order.
- `resume_target(intent, area, cache) -> Option<EntityId>` in `src/domain/select.rs`: the target of `intent` when the hot cache puts it in `area` (`area_of_entity`), else `None`. The target is the `entity` of `intent`, else the first ID of `select(intent, area, cache)`. The area check applies to both, because `select` falls back to the only matching speaker of the house when the area has none (sub-phase 4.4c). Thus `music_resume` gives the speaker of the area with the lowest entity ID (sub-phase 4.4c), and `tv_resume` gives the Apple TV only in the Living Room.
- `resumed(catalog, area, cache) -> Option<String>` in `src/domain/select.rs`: of the intents of `catalog` with a name in `RESUMES`, the name of the intent whose `resume_target` is `paused` with the latest `last_updated`. On equal times, the earlier name of `RESUMES` wins. `None` when no target is `paused`.
- HA also changes `last_updated` at an attribute change, for example a volume change of a paused speaker. That player then counts as paused later. The hot cache has no `last_changed`, so Jarvis accepts this.
- The intent `resume`: `kind = "command"`, no `service`, no slots. Examples: "resume", "unpause", "resume playing", "unpause it", "resume it", "carry on playing". Pool: `Nothing is paused.`, `Nothing is paused, {{ address }}.` A command with no service only replies (sub-phase 4.5), so this pool is the reply when nothing is paused.
- `Conversation::decide` changes the prediction after the title match (sub-phase 18.9) and before `decide`. When the prediction is clear (sub-phase 18.9), its top label is `resume`, the request has an area, and `resumed` gives a name, the top label becomes that name with the same probability. Else the prediction does not change. Thus `decide` acts as for "resume the music" or "resume the TV", in the area of the request, and the reply names what plays again.
- A request with no area, for example typed text, and a room with no paused target get the `resume` reply with no call.
- The record of the request keeps the prediction of the model, and it gets the call of the changed decision, as for the title match (sub-phase 18.9).
- "Resume the music", "resume the TV" and "resume the timer" do not change. The choice reads the hot cache once at the request, so no Quint model changes.

**Acceptance criteria.**

- AC-21.2-1: When `media_player.carson_kitchen` is `paused`, `resumed` gives `music_resume` for the Kitchen. When `media_player.carson_living_room` is `paused` at 12:00 and `media_player.living_room` is `paused` at 12:05, it gives `tv_resume` for the Living Room. With the times in the other order, it gives `music_resume`. With equal times, it gives `music_resume`.
- AC-21.2-2: When `media_player.living_room` is `paused` and no speaker of the Kitchen is `paused`, `resumed` gives `None` for the Kitchen. When no target of the Living Room is `paused`, it gives `None` for the Living Room. When the only speaker of the hot cache is `media_player.carson_kitchen` and it is `paused`, it gives `None` for the Office.
- AC-21.2-3: When `FakeClassifier` gives `resume` on the Living Room satellite, `media_player.carson_living_room` is `paused` at 12:00 and `media_player.living_room` is `paused` at 12:05, `handle` returns "Resuming the TV.", and `FakeHome` records `media_player.media_play` on `media_player.living_room` after the reply.
- AC-21.2-4: When `FakeClassifier` gives `resume` on the Office satellite and `media_player.carson_office` is `paused`, `handle` returns "Resuming the music.", and `FakeHome` records `media_player.media_play` on `media_player.carson_office`.
- AC-21.2-5: When `FakeClassifier` gives `resume` on the Office satellite and no target of the Office is `paused`, or the request has no satellite, `handle` returns "Nothing is paused.", and `FakeHome` records no call.
- AC-21.2-6: When `intents.toml` and `responses.toml` are read, `validate_catalog` and `validate_pools` return `Ok`.
- AC-21.2-7: When the fixture model gets each trained example of `resume` with the context `area: none`, the top label is `resume`. The light commands of AC-21.1-9 keep a probability of `model.commit_threshold` or more.

**Proofs.**

- P-21.2-1, P-21.2-2 (AC-21.2-1, AC-21.2-2). Ensures: `resumed` gives `Some(n)` only when `n` is in `RESUMES`, the intent `n` of `catalog` has a target in `area` with the state `paused`, and no other name of `RESUMES` has a paused target with a later `last_updated`, or with an equal one and an earlier position in `RESUMES`. It gives `None` only when no name of `RESUMES` has a paused target. `resume_target` gives a target only when `area_of_entity` gives `area`. Argument: one pass over `RESUMES` with the loop invariant that the result is the chosen name of the names before the index. The pass replaces the result only for a strictly later time. `resume_target` takes the `entity`, else the first ID of `select` (P-4.4c-4), and then checks its area.
- P-21.2-3, P-21.2-4. Argument: the use case changes the label of a clear `resume` before `decide`. `decide` then targets the `entity` of `tv_resume` (P-18.19b-1) or the lowest speaker ID of `music_resume` (P-4.4c-4), which is the target that `resumed` compared. The reply comes before the call (P-4.8-1).
- P-21.2-5. Argument: with no area or no paused target, the label stays `resume`. A command with no service replies from its pool with no call (sub-phase 4.5).
- P-21.2-6, P-21.2-7. Evidence: test. The probabilities come from the model file (`02-rules.md` section 5, rule 5).

## Field Log

These steps are not tests and gate nothing. Use the Office satellite. Before the steps, install the release and wait for the training run of sub-phase 13.15 to end.

1. Play a show in Plezy on the Apple TV. Say "Hey Jarvis, pause the TV". Then say "Hey Jarvis, resume the TV". Make sure that the TV plays again.
2. Say "Hey Jarvis, rewind". Make sure that the show goes back about 30 s. Say "Hey Jarvis, go back two minutes". Make sure that it goes back about 2 minutes. Record the `seek_position` of each call in the log.
3. If a rewind fails, record the `media_position` attributes of `media_player.living_room`. If "go back" gives `music_previous`, record the prediction.
4. Play music in the Office. Say "Hey Jarvis, pause the music", then "Hey Jarvis, resume". Make sure that the music plays and that Jarvis says "Resuming the music.".
5. Play music in the Office and wait 15 s. Say "Hey Jarvis, stop", then "Hey Jarvis, unpause". Make sure that the music plays again.
6. With no paused player in the Office, say "Hey Jarvis, resume". Make sure that Jarvis says "Nothing is paused." and that nothing changes.
7. With no paused player in the Office, say "Hey Jarvis, pause the TV". Then say "Hey Jarvis, resume". Make sure that Jarvis says "Nothing is paused." and that the TV stays paused, because the TV is not in the Office.
8. The Living Room branch of the bare resume is not field-tested, because the steps use only the Office satellite.
