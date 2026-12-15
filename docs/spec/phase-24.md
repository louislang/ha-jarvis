# Phase 24: Perceived Latency

This phase lowers the perceived latency of System One requests. The perceived latency is the time from the end of speech to the first sound on the satellite. It includes HA and the network, so it is wider than the response latency of G1 (`00-overview.md` section 0.3). Phase 24 has no code dependency on phase 23. The phase 23 code waits for its field log step 1, so you chose (2026-12-13) to build 24.1 while phase 23 waits.

You chose these rules (2026-12-13):

- The goal is a perceived latency of 300 ms for System One requests.
- Jarvis tunes its work inside the HA Assist pipeline first. It does not bypass the pipeline.

**Measurement.** On 2026-12-13, you measured the live GPU host with v0.1.52:

- Over Wyoming, the work of Jarvis is small: `handle` takes 5 ms to 8 ms, and the TTS gives the first audio chunk after 46 ms to 71 ms.
- In the debug data of the HA pipeline, `stt-vad-end` to `stt-end` takes 320 ms to 440 ms, and the conversation step takes about 300 ms. HA waits for the end that its own VAD finds before it reads the transcript.
- The audio from the satellites is very quiet: an RMS of about 0.005 to 0.009 of full scale. The TTS audio of the tests (`speech(text)`) has an RMS of about 0.05 to 0.1.
- The Silero VAD with `asr.vad_threshold = 0.65` finds no voice in the live audio. A partial with no voice end has no silence, so `should_commit` is false until `max_utterance_ms` (P-6.5-1). Thus Jarvis never commits early. It runs the second pass at `audio-stop`, 120 ms to 400 ms after the VAD end of HA.
- Five saved live requests from `jarvis.db` went to the live Jarvis at real time. With no gain, 0 of 5 committed early. With a gain of 4 or 8 on each input sample, clipped to `i16`, 3 of 5 committed early, with correct transcripts. "Turn off the lights" gave its transcript at 2.24 s of 5.03 s of audio.

Thus the response latency of G1 starts at a voice end that the live audio never had. The latency tests of sub-phase 9.2 use the TTS audio, which the VAD finds, so they did not show the problem. The value 0.65 of `vad_threshold` comes from the same TTS audio (sub-phase 9.2).

**The conversation step.** The conversation step of about 300 ms is probably the wait for the voice identification. `handle` waits for the voice embedding, which starts at the commit (`01-architecture.md` decision 15). An early commit starts the embedding earlier, so the wait can become shorter. This phase does not change the wait now. The field log measures it again after sub-phase 24.1.

**HA settings.** You changed the satellites in HA by hand, not in Jarvis code: "Finished speaking detection" of the Office satellite is "aggressive" (0.25 s). The other satellites keep "default" (0.7 s). The field log records this.

**Sub-phases.** For now, the phase has one sub-phase: 24.1 adds the input gain, the least change that gives the measured behavior. It changes about 190 lines. The later sub-phases come after a new measurement with sub-phase 24.1 on the GPU host (field log), in a new spec PR.

---

### 24.1 Input Gain

**Goal:** Multiply each input sample by `asr.input_gain` before the VAD and both STT passes. The VAD then finds the voice in the quiet audio of the satellites, so live System One requests commit early.

- **Implements:** G1, G2. **Depends on:** 9.3c.
- **Files:** modify `src/domain/speech.rs`, `src/adapters/sherpa.rs`, `src/lib.rs`, `src/testing/e2e.rs`, `jarvis.toml`, `README.md` (the input gain, `CLAUDE.md` workflow item 15).

**Model.**

- `amplify(sample, gain) -> i16` in `src/domain/speech.rs`, with `sample: i16` and `gain: u16`. It gives `sample * gain`, saturated at `i16::MIN` and `i16::MAX`. It multiplies in `i32`, where the product cannot overflow.
- `asr.input_gain` is a new key: an integer of 1 or more (`u16`). Without the key, the gain is 1, so a configuration file without it keeps its behavior. `Config::validate` makes sure that it is more than 0, as for the other counts (sub-phase 2.2).
- The gain is an integer, not a float. Verus does not compute float values (`02-rules.md` section 5.1, rule 9), and an integer gain gives exact clauses for the saturation and for gain 1. The measured gains, 4 and 8, are integers.
- `SherpaStt` keeps the gain of `[asr]`. `SherpaStream::accept` gives the VAD and the first pass the samples after `amplify`. `transcribe` gives the second pass the samples after `amplify`. `voice_end` also applies the gain of its `AsrConfig`, so the harness measures from the voice end that a stream finds (sub-phase 9.2).
- The stored utterance audio and the voice embedding keep the samples that HA sends, with no gain. Reasons:
  - The voice profiles have embeddings of the quiet audio with no gain. Raw samples keep the embeddings comparable, so this choice changes speaker identification least.
  - `accept` and `transcribe` take `&[i16]`, so they cannot change the samples of the session. The session keeps and embeds its own samples (sub-phases 12.1b and 15.4). Thus `src/app/speech.rs` does not change.
  - `SherpaEmbedder::embed` keeps its conversion with no gain.
  - The clips of phase 23 and the audio of the Jarvis tab keep the audio of the satellite. A replay of saved requests, as in the measurement, gets the same input as the live request.
- Speaker identification still changes in two ways. An early commit ends the utterance earlier, so the embedded audio has less silence at the end. The VAD now measures the voice, so `voiced_ms` can reach `speaker.min_enroll_ms`, and passive enrollment can occur (sub-phase 15.6d). The field log checks both.
- The audio stream has no satellite ID (`01-architecture.md` decision 2). Thus one gain applies to all satellites.
- `jarvis.toml` is the configuration of the GPU host (`01-architecture.md` section 9). It has the measured values of the GPU host, for example `vad_threshold = 0.65` (sub-phase 9.2). Thus `jarvis.toml` sets `input_gain = 4`. A gain of 4 and a gain of 8 both gave 3 of 5 early commits. A gain of 4 clips a loud request near the satellite less than a gain of 8.
- A gain of 4 clips the peaks of the TTS audio of the tests. Thus the tests of the existing STT criteria set `input_gain = 1`: the `config` of the tests of `src/adapters/sherpa.rs` and the `config` of the harness in `src/testing/e2e.rs`. The tests of sub-phases 6.6 to 9.3c then keep their audio, and the GPU host tests keep their measurements. For AC-24.1-6, the harness gets a start with a given input gain.
- The quiet copy of `speech(text)` has each sample divided by 32, rounded toward zero. Its RMS is about 0.0015. With gain 1, the VAD of `jarvis.toml` finds voice in the copies divided by 8 and by 16 (RMS about 0.006 and 0.003), and in none of the copies divided by 24 or more. Thus TTS audio and live audio of the same level do not give the same VAD result, and the copy is quieter than the live audio. A gain of 32 gives each sample back within 31 of the original. Thus the tests check the gain, and not the accuracy of the models on quieter audio.
- An early commit can come only before `audio-stop`, and `finish` still gives the transcript at `audio-stop`. Thus a request that the VAD does not find commits as before 24.1.
- The settings form does not get the key (`01-architecture.md` section 12).

**Acceptance criteria.**

- AC-24.1-1: `amplify(1000, 4)` is 4000, `amplify(-1000, 4)` is -4000, `amplify(10000, 4)` is 32767, `amplify(-10000, 4)` is -32768, and `amplify(i16::MIN, 2)` is -32768.
- AC-24.1-2: For each sample of `i16::MIN`, -1, 0, 1 and `i16::MAX`, `amplify(sample, 1)` is the sample.
- AC-24.1-3: `Config::parse` of `jarvis.toml` gives `asr.input_gain = 4`. Without the key, it gives 1. With `input_gain = 0`, the error names `asr.input_gain` and "more than 0".
- AC-24.1-4: When `SherpaStt` of the CPU configuration with `input_gain = 1` gets the quiet copy of `speech("turn on the kitchen lights")` in 20 ms chunks, no partial has a voice end.
- AC-24.1-5: When `SherpaStt` of the CPU configuration with `input_gain = 32` gets the same quiet copy in 20 ms chunks, the voice end of the last partial is within 100 ms of the last voiced sample of `speech("turn on the kitchen lights")`. Its partials equal the partials of `SherpaStt` with `input_gain = 1` on the loud copy, which has each sample of the quiet copy multiplied by 32. The criterion does not compare the text with the request: the quiet copy loses 5 bits of each sample, and on the CI runner the first pass then gives "turned on the kitchen lights".
- AC-24.1-6: When the CPU pipeline with `input_gain = 32` gets the quiet copy of `speech("turn on the office lights")`, the kept utterance of its transcript has fewer samples than the voice end plus `endpoint_ms` of 16 kHz audio. Each kept sample equals the sent sample at the same position: the quiet copy, then the zeros of the harness.

**Proofs.**

- P-24.1-1, P-24.1-2 (AC-24.1-1, AC-24.1-2). Ensures: `result as int` is `sample * gain` when that is in `[i16::MIN, i16::MAX]`, `i16::MAX` when it is more, and `i16::MIN` when it is less. When `gain == 1`, `result == sample`. Argument: the product of an `i16` and a `u16` is in `[-32768 * 65535, 32767 * 65535]`, which is in the `i32` range, so the multiplication does not overflow. The two comparisons give the saturation. With `gain == 1`, the product is `sample`, which is in the range, so the result is `sample`.
- P-24.1-3. Evidence: test.
- P-24.1-4, P-24.1-5. Evidence: test. The voice ends come from the VAD model (`02-rules.md` section 5, rule 5).
- P-24.1-6. Argument: `accept` and `transcribe` take the samples as `&[i16]`, so the session keeps the samples that it gets (sub-phase 12.1b). The harness sends no `audio-stop`. Thus a kept utterance that is shorter than the voice end plus `endpoint_ms`, and shorter than `max_utterance_ms`, comes from a commit at `early_commit_ms` (P-6.5-1). Evidence: test for the voice end.

## Field Log

These steps are not tests and gate nothing. Use the Office satellite. Record the results in a table for the spec PR of the next sub-phase.

1. **HA settings.** Record the state of 2026-12-13: "Finished speaking detection" of the Office satellite is "aggressive" (0.25 s), and of the Kitchen, Living Room and Bedroom satellites is "default" (0.7 s). This is an HA setting, not Jarvis code.
2. **Install.** Install the release with sub-phase 24.1. Make sure that `jarvis.toml` on the GPU host has `input_gain = 4`.
3. **Replay.** Send the five saved live requests of 2026-12-13 from `jarvis.db` to Jarvis at real time, as in the measurement. Record the requests that commit early and their transcripts. The expected result is 3 of 5.
4. **Live requests.** In the Office, say each phrase of `00-overview.md` section 1.1 five times. For each request, record from the debug data of the HA pipeline the time from `stt-vad-end` to `stt-end` and the time of the conversation step. A negative time means that Jarvis committed before the VAD end of HA. Compare with 320 ms to 440 ms and about 300 ms of v0.1.52.
5. **Cut requests.** Record each request whose transcript misses words. An early commit or the "aggressive" end of HA can cut a request after a pause.
6. **Conversation step.** Send a request over Wyoming as HA does: the audio to `asr`, then the transcript with the device ID of the Office satellite. Record the time from `transcript` to `handled`. This time includes the wait for the voice embedding (decision 15). If the conversation step stays at about 300 ms, record it for the next sub-phase.
7. **Speaker identification.** For ten requests of each person in the Office, record the speaker and its source in the Jarvis tab. Compare them with the requests of the week before the install. Record the number of samples of each voice profile at the install and one day later. Record each wrong speaker.
