//! `SpeechToText`, `VoiceEmbedder` and `VoiceProfiles` with sherpa-onnx.

use std::collections::BTreeMap;
use std::fs;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::time::Duration;

use anyhow::Context;
use arc_swap::ArcSwap;
use async_trait::async_trait;
use serde::Deserialize;
use serde::Serialize;
use sherpa_onnx::OfflineModelConfig;
use sherpa_onnx::OfflineRecognizer;
use sherpa_onnx::OfflineRecognizerConfig;
use sherpa_onnx::OfflineTransducerModelConfig;
use sherpa_onnx::OnlineModelConfig;
use sherpa_onnx::OnlineRecognizer;
use sherpa_onnx::OnlineRecognizerConfig;
use sherpa_onnx::OnlineStream;
use sherpa_onnx::OnlineTransducerModelConfig;
use sherpa_onnx::SileroVadModelConfig;
use sherpa_onnx::SpeakerEmbeddingExtractor;
use sherpa_onnx::SpeakerEmbeddingExtractorConfig;
use sherpa_onnx::SpeakerEmbeddingManager;
use sherpa_onnx::VadModelConfig;
use sherpa_onnx::VoiceActivityDetector;
use tempfile::NamedTempFile;

use crate::AsrConfig;
use crate::Device;
use crate::SpeakerConfig;
use crate::domain::speech;
use crate::domain::speech::Audio;
use crate::domain::state::EntityId;
use crate::ports::Partial;
use crate::ports::SpeechToText;
use crate::ports::Store;
use crate::ports::SttStream;
use crate::ports::VoiceEmbedder;
use crate::ports::VoiceProfiles;

/// The sample rate of the first pass in Hz.
const RATE: u16 = 16_000;

/// The samples of one Silero VAD frame.
const WINDOW: u16 = 512;

/// The zeros that flush the last word at the end of a VAD speech segment: 640 ms. The model emits
/// the last token about 410 ms of audio after the last voiced sample, and 480 ms is not enough.
const FLUSH: usize = 10_240;

/// The length of a short second-pass input. A shorter input decodes faster, and most commands
/// are shorter than 4 s.
const SHORT_UTTERANCE_MS: u64 = 4000;

/// A `SpeechToText` with a streaming transducer, the Silero VAD and an optional offline
/// transducer.
pub struct SherpaStt {
    /// The streaming recognizer.
    recognizer: Arc<OnlineRecognizer>,
    /// The offline recognizer of the second pass.
    second_pass: Option<OfflineRecognizer>,
    /// The VAD of each stream.
    vad: VadModelConfig,
    /// The silence in samples that ends a VAD speech segment.
    min_silence: u64,
    /// The length of a second-pass input longer than `SHORT_UTTERANCE_MS`.
    max_utterance_ms: u64,
    /// The factor of each input sample before the VAD and both passes.
    input_gain: u16,
    /// True when the second pass decodes with hotwords.
    hotwords: bool,
    /// The `hotword_text` of the last `set_hotwords`.
    hotword_text: ArcSwap<String>,
}

impl SherpaStt {
    /// Loads the models of `config` on `device`.
    ///
    /// # Errors
    ///
    /// The model cannot load.
    pub fn try_new(config: &AsrConfig, device: Device) -> anyhow::Result<Self> {
        Ok(Self {
            second_pass: second_pass(config, device)?,
            recognizer: Arc::new(first_pass(config, device)?),
            vad: vad(config),
            min_silence: config.vad_min_silence_ms * u64::from(RATE) / 1000,
            max_utterance_ms: config.max_utterance_ms,
            input_gain: config.input_gain,
            hotwords: config.hotwords,
            hotword_text: ArcSwap::default(),
        })
    }
}

/// The streaming recognizer of the Nemotron model in `model_dir` of `config` on `device`.
///
/// # Errors
///
/// The model cannot load.
fn first_pass(config: &AsrConfig, device: Device) -> anyhow::Result<OnlineRecognizer> {
    let dir = &config.model_dir;
    let file = |name: &str| Some(file(dir, name));
    let transducer = OnlineTransducerModelConfig {
        encoder: file(&config.encoder),
        decoder: file(&config.decoder),
        joiner: file(&config.joiner),
    };
    let model_config = OnlineModelConfig {
        transducer,
        tokens: file("tokens.txt"),
        provider: Some(stt_provider(device)),
        num_threads: 4,
        ..OnlineModelConfig::default()
    };
    let config = OnlineRecognizerConfig {
        model_config,
        ..OnlineRecognizerConfig::default()
    };
    OnlineRecognizer::create(&config)
        .with_context(|| format!("cannot load the STT model in {}", dir.display()))
}

/// The offline recognizer of the Parakeet model in `second_pass_dir` of `config` on `device`, or
/// `None` without `second_pass_dir`.
fn second_pass(config: &AsrConfig, device: Device) -> anyhow::Result<Option<OfflineRecognizer>> {
    let Some(dir) = &config.second_pass_dir else {
        return Ok(None);
    };
    let file = |name: &str| Some(file(dir, name));
    let transducer = OfflineTransducerModelConfig {
        encoder: file(&config.encoder),
        decoder: file(&config.decoder),
        joiner: file(&config.joiner),
    };
    let model_config = OfflineModelConfig {
        transducer,
        tokens: file("tokens.txt"),
        provider: Some(stt_provider(device)),
        num_threads: 4,
        model_type: Some("nemo_transducer".to_owned()),
        ..OfflineModelConfig::default()
    };
    let mut recognizer_config = OfflineRecognizerConfig {
        model_config,
        ..OfflineRecognizerConfig::default()
    };
    let _vocabulary = if config.hotwords {
        Some(beam_search(config, dir, &mut recognizer_config)?)
    } else {
        None
    };
    let recognizer = OfflineRecognizer::create(&recognizer_config)
        .with_context(|| format!("cannot load the second-pass model in {}", dir.display()))?;
    Ok(Some(recognizer))
}

/// Sets modified beam search with two active paths and the hotwords score of `config` in
/// `recognizer`, with the BPE vocabulary of `tokens.txt` in `dir`. Gives the vocabulary file,
/// which sherpa-onnx reads during the load.
///
/// # Errors
///
/// `tokens.txt` cannot be read, or the file cannot be written.
fn beam_search(
    config: &AsrConfig,
    dir: &Path,
    recognizer: &mut OfflineRecognizerConfig,
) -> anyhow::Result<NamedTempFile> {
    let tokens = fs::read_to_string(dir.join("tokens.txt"))?;
    let file = NamedTempFile::new()?;
    fs::write(file.path(), bpe_vocab(&tokens))?;
    recognizer.decoding_method = Some("modified_beam_search".to_owned());
    // On the GPU host, the fp16 files need 2 active paths to match a hotword, and 4 paths made a
    // decode about 100 ms slower.
    recognizer.max_active_paths = 2;
    recognizer.hotwords_score = config.hotwords_score;
    recognizer.model_config.modeling_unit = Some("bpe".to_owned());
    recognizer.model_config.bpe_vocab = Some(file.path().to_string_lossy().into_owned());
    Ok(file)
}

/// The BPE vocabulary of the text of `tokens.txt`: each token with the score -100 for `<unk>`,
/// else -1.
fn bpe_vocab(tokens: &str) -> String {
    let tokens = tokens
        .lines()
        .filter_map(|line| line.split_whitespace().next());
    let lines: Vec<String> = tokens
        .map(|token| {
            let score = if token == "<unk>" { -100 } else { -1 };
            format!("{token}\t{score}\n")
        })
        .collect();
    lines.concat()
}

/// The hotwords text of `phrases` for sherpa-onnx: each phrase in ASCII letters, digits,
/// apostrophes and single spaces, without empty phrases, joined by `/`.
fn hotword_text(phrases: &[String]) -> String {
    let words: Vec<String> = phrases
        .iter()
        .map(|phrase| hotword(phrase))
        .filter(|phrase| !phrase.is_empty())
        .collect();
    words.join("/")
}

/// `phrase` after NFKD without the characters that are not ASCII, with each other character
/// that is not a letter, a digit or an apostrophe as a space, and with single spaces.
fn hotword(phrase: &str) -> String {
    use unicode_normalization::UnicodeNormalization;

    let kept = |c: char| c.is_ascii_alphanumeric() || c == '\'';
    let ascii: String = phrase
        .nfkd()
        .filter(char::is_ascii)
        .map(|c| if kept(c) { c } else { ' ' })
        .collect();
    let words: Vec<&str> = ascii.split_whitespace().collect();
    words.join(" ")
}

/// The Silero VAD configuration of `config`. The VAD runs on the CPU, where it is faster than on
/// CUDA.
fn vad(config: &AsrConfig) -> VadModelConfig {
    let seconds = |ms: u64| Duration::from_millis(ms).as_secs_f32();
    let silero_vad = SileroVadModelConfig {
        model: Some(config.vad_model.to_string_lossy().into_owned()),
        threshold: config.vad_threshold,
        min_silence_duration: seconds(config.vad_min_silence_ms),
        // sherpa-onnx replaces 0 with 0.25 s.
        min_speech_duration: seconds(u64::from(WINDOW) * 1000 / u64::from(RATE)),
        window_size: i32::from(WINDOW),
        // An utterance commits at `max_utterance_ms`, so the VAD never splits a segment.
        max_speech_duration: seconds(config.max_utterance_ms),
    };
    VadModelConfig {
        silero_vad,
        sample_rate: i32::from(RATE),
        num_threads: 1,
        provider: Some(provider(Device::Cpu)),
        ..VadModelConfig::default()
    }
}

/// A new VAD of `config`.
///
/// # Errors
///
/// The VAD cannot load.
fn detector(config: &VadModelConfig) -> anyhow::Result<VoiceActivityDetector> {
    VoiceActivityDetector::create(config, 30.0).context("cannot load the VAD")
}

/// Removes the first finished speech segment of `vad` and gives its end and its length in
/// samples.
fn pop_segment(vad: &VoiceActivityDetector) -> Option<(u64, u64)> {
    let segment = vad.front()?;
    vad.pop();
    let length = u64::from(segment.n().unsigned_abs());
    Some((segment.start().unsigned_abs() + length, length))
}

/// The voice end in samples that a stream of `config`, with its input gain, gives for the 16 kHz
/// `samples`, or `None` when the VAD finds no speech. The latency tests measure from it
/// (sub-phase 9.2).
///
/// # Errors
///
/// The VAD cannot load.
#[cfg(test)]
pub(crate) fn voice_end(config: &AsrConfig, samples: &[i16]) -> anyhow::Result<Option<u64>> {
    let vad = detector(&vad(config))?;
    let mut end = None;
    // A stream gives the VAD at most one frame in each call.
    for window in wave(samples, config.input_gain).chunks(usize::from(WINDOW)) {
        vad.accept_waveform(window);
        while let Some((segment_end, _)) = pop_segment(&vad) {
            end = Some(segment_end);
        }
    }
    Ok(end)
}

impl SpeechToText for SherpaStt {
    fn stream(&self) -> anyhow::Result<Box<dyn SttStream>> {
        let vad = detector(&self.vad)?;
        Ok(Box::new(SherpaStream {
            stream: self.recognizer.create_stream(),
            recognizer: Arc::clone(&self.recognizer),
            vad,
            min_silence: self.min_silence,
            input_gain: self.input_gain,
            fed: 0,
            decided: 0,
            voice_end: None,
            voiced: 0,
        }))
    }

    fn transcribe(&self, samples: &[i16]) -> anyhow::Result<Option<String>> {
        let Some(recognizer) = &self.second_pass else {
            return Ok(None);
        };
        let text = self.hotword_text.load();
        let stream = if self.hotwords && !text.is_empty() {
            recognizer.create_stream_with_hotwords(&text)
        } else {
            recognizer.create_stream()
        };
        let wave = padded(samples, self.input_gain, self.max_utterance_ms)?;
        stream.accept_waveform(i32::from(RATE), &wave);
        recognizer.decode(&stream);
        let result = stream
            .get_result()
            .context("the second pass gives no result")?;
        Ok(Some(number_words(&result.text)))
    }

    fn set_hotwords(&self, phrases: &[String]) {
        self.hotword_text.store(Arc::new(hotword_text(phrases)));
    }
}

/// A `VoiceEmbedder` with a speaker embedding model.
pub struct SherpaEmbedder {
    /// The speaker embedding extractor.
    extractor: SpeakerEmbeddingExtractor,
}

impl SherpaEmbedder {
    /// Loads the speaker model of `config` on `device`.
    ///
    /// # Errors
    ///
    /// The model cannot load.
    pub fn try_new(config: &SpeakerConfig, device: Device) -> anyhow::Result<Self> {
        let extractor_config = SpeakerEmbeddingExtractorConfig {
            model: Some(config.model.to_string_lossy().into_owned()),
            provider: Some(provider(device)),
            num_threads: 4,
            ..SpeakerEmbeddingExtractorConfig::default()
        };
        let extractor = SpeakerEmbeddingExtractor::create(&extractor_config)
            .with_context(|| format!("cannot load the speaker model {}", config.model.display()))?;
        Ok(Self { extractor })
    }
}

impl VoiceEmbedder for SherpaEmbedder {
    fn embed(&self, audio: &Audio) -> anyhow::Result<Vec<f32>> {
        let stream = self
            .extractor
            .create_stream()
            .context("no speaker stream")?;
        // The voice profiles hold embeddings of the samples from HA, with no gain (decision 42).
        stream.accept_waveform(i32::try_from(audio.rate)?, &wave(&audio.samples, 1));
        stream.input_finished();
        anyhow::ensure!(self.extractor.is_ready(&stream), "the audio is too short");
        self.extractor
            .compute(&stream)
            .context("no voice embedding")
    }
}

/// The content of the voice store.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Voices {
    /// The voice sample of each interaction ID.
    pub samples: BTreeMap<u64, Sample>,
    /// The last pick of each interaction ID: a `person` entity ID, or `None` for no person.
    #[serde(default)]
    pub picks: BTreeMap<u64, Option<String>>,
}

/// The voice sample of one request.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Sample {
    /// The `person` entity ID.
    pub person: String,
    /// The voice embedding.
    pub embedding: Vec<f32>,
}

/// A `VoiceProfiles` with the speaker embedding manager and a voice store.
pub struct SherpaVoices {
    /// The samples of the store.
    voices: Mutex<Voices>,
    /// The voice store.
    store: Arc<dyn Store<Voices>>,
    /// The samples that each profile keeps.
    max_samples: usize,
}

impl SherpaVoices {
    /// The profiles of `store`, each with the `max_samples` of `config`.
    ///
    /// # Errors
    ///
    /// The store cannot load.
    pub fn try_new(config: &SpeakerConfig, store: Arc<dyn Store<Voices>>) -> anyhow::Result<Self> {
        Ok(Self {
            voices: Mutex::new(store.load()?.unwrap_or_default()),
            store,
            max_samples: config.max_samples,
        })
    }

    /// The samples of the store.
    fn voices(&self) -> MutexGuard<'_, Voices> {
        self.voices.lock().expect("no lock holder panics")
    }

    /// Adds the sample of the interaction `id` to the profile of `person`, then trims that
    /// profile to `max_samples`.
    fn add(&self, voices: &mut Voices, person: &EntityId, id: u64, embedding: &[f32]) {
        let sample = Sample {
            person: person.0.clone(),
            embedding: embedding.to_vec(),
        };
        voices.samples.insert(id, sample);
        trim(&mut voices.samples, &person.0, self.max_samples);
    }

    /// Saves `changed` to the store, then puts it in place of `voices`.
    fn save(&self, mut voices: MutexGuard<'_, Voices>, changed: Voices) -> anyhow::Result<()> {
        self.store.save(&changed)?;
        *voices = changed;
        Ok(())
    }
}

#[async_trait]
impl VoiceProfiles for SherpaVoices {
    async fn enroll(&self, person: &EntityId, id: u64, embedding: &[f32]) -> anyhow::Result<()> {
        let voices = self.voices();
        if voices.samples.contains_key(&id) || voices.picks.contains_key(&id) {
            return Ok(());
        }
        let mut changed = voices.clone();
        self.add(&mut changed, person, id, embedding);
        self.save(voices, changed)
    }

    async fn assign(
        &self,
        id: u64,
        person: Option<&EntityId>,
        embedding: &[f32],
    ) -> anyhow::Result<()> {
        let voices = self.voices();
        let mut changed = voices.clone();
        changed
            .picks
            .insert(id, person.map(|person| person.0.clone()));
        changed.samples.remove(&id);
        if let Some(person) = person {
            self.add(&mut changed, person, id, embedding);
        }
        self.save(voices, changed)
    }

    async fn similarities(&self, embedding: &[f32]) -> anyhow::Result<BTreeMap<String, f32>> {
        let manager = SpeakerEmbeddingManager::create(i32::try_from(embedding.len())?)
            .context("no speaker embedding manager")?;
        let mut profiles: BTreeMap<String, Vec<Vec<f32>>> = BTreeMap::new();
        for sample in self.voices().samples.values() {
            let profile = profiles.entry(sample.person.clone()).or_default();
            profile.push(sample.embedding.clone());
        }
        for (person, embeddings) in &profiles {
            let added = manager.add_list(person, embeddings);
            anyhow::ensure!(added, "a sample of {person} has another length");
        }
        let matches = manager.get_best_matches(embedding, f32::MIN, manager.num_speakers());
        Ok(matches
            .into_iter()
            .map(|found| (found.name, found.score))
            .collect())
    }

    fn sample_count(&self, person: &EntityId) -> usize {
        let voices = self.voices();
        let samples = voices.samples.values();
        samples.filter(|sample| sample.person == person.0).count()
    }
}

/// Removes the samples of `person` with the oldest interaction IDs until `max_samples` are left.
fn trim(samples: &mut BTreeMap<u64, Sample>, person: &str, max_samples: usize) {
    let ids: Vec<u64> = samples
        .iter()
        .filter(|(_, sample)| sample.person == person)
        .map(|(&id, _)| id)
        .collect();
    let excess = ids.len().saturating_sub(max_samples);
    for id in ids.iter().take(excess) {
        samples.remove(id);
    }
}

/// `text` with its numbers as words.
fn number_words(text: &str) -> String {
    let words: Vec<String> = text.split_whitespace().map(colon_time).collect();
    meridiems(&text_processing_rs::tn_normalize_sentence(&words.join(" ")))
}

/// `word` with a time "H.MM" written as "H:MM", because the text normalization reads "H.MM" as a
/// decimal.
fn colon_time(word: &str) -> String {
    let (time, rest) = word.split_at(
        word.trim_end_matches(|c: char| c.is_ascii_punctuation())
            .len(),
    );
    match time.split_once('.') {
        Some((hour, minute)) if in_range(hour, 1..=2, 23) && in_range(minute, 2..=2, 59) => {
            format!("{hour}:{minute}{rest}")
        }
        _ => word.to_owned(),
    }
}

/// True when `text` has a count of decimal digits in `digits` and a value of `max` or less.
fn in_range(text: &str, digits: RangeInclusive<usize>, max: u8) -> bool {
    digits.contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && text.parse().is_ok_and(|value: u8| value <= max)
}

/// `text` with "a.m.", "p.m.", "a m" and "p m" written as "am" and "pm".
fn meridiems(text: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match (words.last_mut(), word) {
            (_, "a.m." | "p.m.") => words.push(word.replace('.', "")),
            (Some(letter), _) if split_meridiem(letter, word) => letter.push_str(word),
            _ => words.push(word.to_owned()),
        }
    }
    words.join(" ")
}

/// True when `letter` and `word` are a meridiem in two words, as "p" and "m" or "m.".
fn split_meridiem(letter: &str, word: &str) -> bool {
    matches!(letter, "a" | "p")
        && word
            .strip_prefix('m')
            .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_punctuation()))
}

/// The recognizer stream and the VAD of one utterance, with audio positions in samples.
struct SherpaStream {
    /// The recognizer of `stream`.
    recognizer: Arc<OnlineRecognizer>,
    /// The decoded audio.
    stream: OnlineStream,
    /// The VAD of the same audio.
    vad: VoiceActivityDetector,
    /// The silence that ends a VAD speech segment.
    min_silence: u64,
    /// The factor of each sample before the VAD and the recognizer.
    input_gain: u16,
    /// The number of samples so far.
    fed: u64,
    /// The end of the audio that the VAD has decided: all accepted audio out of a speech segment.
    decided: u64,
    /// The end of the last voiced frame, or `None` before any speech.
    voice_end: Option<u64>,
    /// The length of the finished speech segments.
    voiced: u64,
}

impl SherpaStream {
    /// Feeds `wave` to the recognizer and decodes it.
    fn decode(&self, wave: &[f32]) {
        self.stream.accept_waveform(i32::from(RATE), wave);
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
        }
    }

    /// Updates the VAD positions after `count` more samples of at most one frame. Gives true when
    /// the VAD ends a speech segment.
    fn track(&mut self, count: usize) -> bool {
        self.fed += count as u64;
        let mut ended = false;
        while let Some((end, length)) = pop_segment(&self.vad) {
            (self.voice_end, self.voiced) = (Some(end), self.voiced + length);
            ended = true;
        }
        let detected = self.vad.detected();
        // In a segment, the VAD holds the frames that can end it. Out of one, speech that the VAD
        // has not detected yet counts as silence.
        let decided = if detected {
            let run = self.fed - self.fed % u64::from(WINDOW);
            run.saturating_sub(self.min_silence)
        } else {
            self.fed
        };
        self.decided = self.decided.max(decided);
        if detected {
            self.voice_end = Some(self.decided);
        }
        ended
    }
}

impl SttStream for SherpaStream {
    fn accept(&mut self, samples: &[i16]) {
        let wave = wave(samples, self.input_gain);
        self.decode(&wave);
        // The VAD gives one decision for all frames of one call.
        let mut ended = false;
        for window in wave.chunks(usize::from(WINDOW)) {
            self.vad.accept_waveform(window);
            ended |= self.track(window.len());
        }
        // sherpa-onnx cannot clone a stream, so the zeros go into the live stream, where a commit
        // and `reset` can follow. They do not move the audio positions.
        if ended {
            self.decode(&vec![0.0; FLUSH]);
        }
    }

    fn partial(&self) -> Partial {
        let result = self.recognizer.get_result(&self.stream);
        let ms = |samples: u64| samples * 1000 / u64::from(RATE);
        Partial {
            text: result.map(|result| result.text).unwrap_or_default(),
            voice_end_ms: self.voice_end.map(ms),
            vad_ms: ms(self.decided),
            voiced_ms: ms(self.voiced),
        }
    }

    /// Makes a new recognizer stream, which has no decoded tokens, and resets the VAD.
    fn reset(&mut self) {
        self.stream = self.recognizer.create_stream();
        self.vad.reset();
        (self.fed, self.decided, self.voice_end, self.voiced) = (0, 0, None, 0);
    }

    fn flush(&mut self) {
        self.vad.flush();
        self.track(0);
    }
}

/// The samples in [-1, 1] of the 16-bit `samples`, each first multiplied by `gain`.
fn wave(samples: &[i16], gain: u16) -> Vec<f32> {
    samples
        .iter()
        .map(|&sample| f32::from(speech::amplify(sample, gain)) / f32::from(i16::MAX))
        .collect()
}

/// The wave of `samples` with `gain` and zeros up to `SHORT_UTTERANCE_MS`, or up to
/// `max_utterance_ms` for longer samples. ONNX Runtime builds new cuDNN plans for each new input
/// length of the fp16 encoder, which adds about 190 ms to a decode.
///
/// # Errors
///
/// A length does not fit in `usize`.
fn padded(samples: &[i16], gain: u16, max_utterance_ms: u64) -> anyhow::Result<Vec<f32>> {
    let length = |ms: u64| usize::try_from(ms * u64::from(RATE) / 1000);
    let short = length(SHORT_UTTERANCE_MS)?;
    let target = if samples.len() <= short {
        short
    } else {
        length(max_utterance_ms)?
    };
    let mut wave = wave(samples, gain);
    wave.resize(wave.len().max(target), 0.0);
    Ok(wave)
}

/// The path of the file `name` in `dir`.
fn file(dir: &Path, name: &str) -> String {
    dir.join(name).to_string_lossy().into_owned()
}

/// The execution provider of an STT session on `device`. sherpa-onnx reads the CUDA options from
/// the file after the colon.
fn stt_provider(device: Device) -> String {
    match device {
        Device::Cuda => "cuda:sherpa-cuda.config".to_owned(),
        Device::Cpu => provider(device),
    }
}

/// The sherpa-onnx execution provider of `device`.
fn provider(device: Device) -> String {
    match device {
        Device::Cuda => "cuda",
        Device::Cpu => "cpu",
    }
    .to_owned()
}

/// Tests of the STT adapter with the Nemotron model and the Silero VAD.
#[cfg(test)]
mod tests {
    use std::iter;
    use std::thread;
    use std::time::Instant;

    use sherpa_onnx::GenerationConfig;
    use sherpa_onnx::OfflineTts;
    use sherpa_onnx::OfflineTtsConfig;
    use sherpa_onnx::OfflineTtsModelConfig;
    use sherpa_onnx::OfflineTtsVitsModelConfig;

    use super::*;
    use crate::Config;
    use crate::domain::intent;
    use crate::testing::fakes;
    use crate::testing::fakes::FakeStore;

    /// The request of the STT tests.
    const REQUEST: &str = "turn on the kitchen lights";

    /// The 20 ms chunks of 16 kHz audio.
    const CHUNK: usize = 320;

    /// The configuration of `jarvis.toml` with an input gain of 1, so the tests keep the audio of
    /// `speech(text)`.
    fn config() -> anyhow::Result<Config> {
        let mut config = Config::parse(include_str!("../../jarvis.toml"))?;
        config.asr.input_gain = 1;
        Ok(config)
    }

    /// The `SherpaStt` of `jarvis.toml` on `device`. The CPU loads the int8 files without the second
    /// pass, as on a CPU machine.
    fn stt(device: Device) -> anyhow::Result<SherpaStt> {
        let mut asr = config()?.asr;
        if device == Device::Cpu {
            asr = AsrConfig {
                second_pass_dir: None,
                ..int8(asr)
            };
        }
        SherpaStt::try_new(&asr, device)
    }

    /// `asr` with the int8 files.
    fn int8(asr: AsrConfig) -> AsrConfig {
        let int8 = |part: &str| format!("{part}.int8.onnx");
        AsrConfig {
            encoder: int8("encoder"),
            decoder: int8("decoder"),
            joiner: int8("joiner"),
            ..asr
        }
    }

    /// The `SherpaStt` of `jarvis.toml` on the CPU with the int8 files of both passes, `hotwords`
    /// and the hotwords `phrases`.
    fn int8_second_pass(hotwords: bool, phrases: &[String]) -> anyhow::Result<SherpaStt> {
        let asr = AsrConfig {
            hotwords,
            ..int8(config()?.asr)
        };
        let stt = SherpaStt::try_new(&asr, Device::Cpu)?;
        stt.set_hotwords(phrases);
        Ok(stt)
    }

    /// The names and aliases of the areas and entities of the reference house.
    fn house_names() -> Vec<String> {
        let house = fakes::house();
        let areas = house
            .areas
            .into_iter()
            .flat_map(|area| iter::once(area.name).chain(area.aliases));
        let entities = house
            .entities
            .into_iter()
            .flat_map(|entity| iter::once(entity.name).chain(entity.aliases));
        areas.chain(entities).collect()
    }

    /// The normalized second-pass text of `audio`.
    fn second_pass_text(stt: &SherpaStt, audio: &Audio) -> anyhow::Result<String> {
        let text = stt.transcribe(&audio.samples)?;
        Ok(intent::normalize(&text.context("no second pass")?))
    }

    /// The 50 phrases of the word error test: 40 commands and 10 phrases with numbers.
    fn phrases() -> Vec<String> {
        let actions = [
            ("turn on", "lights"),
            ("turn off", "fan"),
            ("open", "blinds"),
            ("close", "door"),
            ("pause", "speaker"),
        ];
        let areas = [
            "kitchen",
            "office",
            "bedroom",
            "garage",
            "hallway",
            "basement",
            "bathroom",
            "living room",
        ];
        let mut phrases = Vec::new();
        for (action, device) in actions {
            for area in areas {
                phrases.push(format!("{action} the {area} {device}"));
            }
        }
        let numbers = [
            "set a timer for ten minutes",
            "set a timer for twenty five minutes",
            "set the thermostat to seventy two",
            "dim the kitchen lights to thirty percent",
            "set the bedroom lights to eighty percent",
            "set the volume to fifty percent",
            "wake me up at seven thirty",
            "remind me to call mom at three pm",
            "turn off the porch lights at ten fifteen pm",
            "start the dishwasher at nine forty five pm",
        ];
        phrases.extend(numbers.map(str::to_owned));
        phrases
    }

    /// The word error rate of `text` against `phrase`, both normalized.
    fn word_error_rate(phrase: &str, text: &str) -> anyhow::Result<f64> {
        let (phrase, text) = (intent::normalize(phrase), intent::normalize(text));
        let phrase: Vec<&str> = phrase.split_whitespace().collect();
        let text: Vec<&str> = text.split_whitespace().collect();
        let errors = u32::try_from(strsim::generic_levenshtein(&phrase, &text))?;
        Ok(f64::from(errors) / f64::from(u32::try_from(phrase.len())?))
    }

    /// The partials of `speech(REQUEST)` on the CPU.
    async fn partials() -> anyhow::Result<Vec<Partial>> {
        partials_of(&stt(Device::Cpu)?, &fakes::speech(REQUEST).await?)
    }

    /// Speech cut at its voice end has the voiced time of the same speech with its silence,
    /// within 100 ms, after `flush`.
    #[tokio::test]
    async fn flush_counts_the_open_speech_segment() -> anyhow::Result<()> {
        let (stt, mut audio) = (stt(Device::Cpu)?, fakes::speech(REQUEST).await?);
        let ended = partials_of(&stt, &audio)?
            .last()
            .map_or(0, |last| last.voiced_ms);
        let end = voice_end(&config()?.asr, &audio.samples)?.unwrap_or_default();
        audio.samples.truncate(usize::try_from(end)?);
        let mut stream = stt.stream()?;
        for chunk in speech::chunks(&audio, CHUNK) {
            stream.accept(chunk);
        }
        stream.flush();
        let voiced = stream.partial().voiced_ms;
        assert!(
            ended > 0 && voiced.abs_diff(ended) <= 100,
            "voiced {voiced}, not {ended}"
        );
        Ok(())
    }

    /// The partial after each 20 ms chunk of `audio` in a new first pass of `stt`.
    fn partials_of(stt: &SherpaStt, audio: &Audio) -> anyhow::Result<Vec<Partial>> {
        let mut stream = stt.stream()?;
        let chunks = speech::chunks(audio, CHUNK);
        let decode = |chunk: &[i16]| {
            stream.accept(chunk);
            stream.partial()
        };
        Ok(chunks.into_iter().map(decode).collect())
    }

    /// Each partial of `speech(REQUEST)` on the CPU with `vad_ms > voice_end_ms`, with the length
    /// in ms of the audio that the stream accepted before it.
    async fn silent_partials() -> anyhow::Result<Vec<(u64, Partial)>> {
        let audio = fakes::speech(REQUEST).await?;
        let partials = partials_of(&stt(Device::Cpu)?, &audio)?;
        let accepted = |index: usize| {
            let samples = ((index + 1) * CHUNK).min(audio.samples.len());
            samples as u64 * 1000 / u64::from(RATE)
        };
        let silent =
            |partial: &Partial| partial.voice_end_ms.is_some_and(|end| partial.vad_ms > end);
        let pairs = partials.into_iter().enumerate();
        Ok(pairs
            .filter(|(_, partial)| silent(partial))
            .map(|(index, partial)| (accepted(index), partial))
            .collect())
    }

    /// The partial of `speech("lights on")`, then the partial after `reset`.
    async fn reset_partials() -> anyhow::Result<(Partial, Partial)> {
        let audio = fakes::speech("lights on").await?;
        let mut stream = stt(Device::Cpu)?.stream()?;
        stream.accept(&audio.samples);
        let before = stream.partial();
        stream.reset();
        Ok((before, stream.partial()))
    }

    /// The position in ms of the last voiced sample of `audio`: the last sample above 1% of full
    /// scale. Supertonic adds quiet audio after the speech.
    fn last_voiced_ms(audio: &Audio) -> u64 {
        let voiced = |sample: &i16| sample.unsigned_abs() > u16::MAX / 200;
        let last = audio.samples.iter().rposition(voiced).unwrap_or_default();
        last as u64 * 1000 / u64::from(audio.rate)
    }

    /// The normalized text of the last of `partials`.
    fn final_text(partials: &[Partial]) -> Option<String> {
        partials
            .last()
            .map(|partial| intent::normalize(&partial.text))
    }

    /// The time of the first pass on `device` of `speech(REQUEST)` up to its last voiced sample,
    /// after a warm-up, divided by the audio time. The VAD does not end the speech segment, so
    /// no flush runs.
    async fn real_time_factor(device: Device) -> anyhow::Result<f64> {
        let (stt, mut audio) = (stt(device)?, fakes::speech(REQUEST).await?);
        let end = usize::try_from(last_voiced_ms(&audio))? * usize::from(RATE) / 1000;
        audio.samples.truncate(end);
        partials_of(&stt, &audio)?;
        let start = Instant::now();
        partials_of(&stt, &audio)?;
        Ok(start.elapsed().as_secs_f64() / speech::duration(&audio).as_secs_f64())
    }

    /// The time from the last voiced sample of `audio` to the first partial with `REQUEST` in a
    /// new first pass of `stt`, with each chunk at its real time.
    fn last_word_latency(stt: &SherpaStt, audio: &Audio) -> anyhow::Result<Duration> {
        let mut stream = stt.stream()?;
        let start = Instant::now();
        let voiced = start + Duration::from_millis(last_voiced_ms(audio));
        let chunks = speech::chunks(audio, CHUNK);
        for (index, chunk) in chunks.into_iter().enumerate() {
            let arrival = start + Duration::from_millis(20) * u32::try_from(index + 1)?;
            thread::sleep(arrival.saturating_duration_since(Instant::now()));
            stream.accept(chunk);
            if intent::normalize(&stream.partial().text) == REQUEST {
                return Ok(Instant::now().saturating_duration_since(voiced));
            }
        }
        anyhow::bail!("no partial has the last word")
    }

    /// AC-6.6-1.
    #[tokio::test]
    async fn ac_6_6_1_final_partial_is_the_request() -> anyhow::Result<()> {
        let partials = partials().await?;
        let text = final_text(&partials);
        assert_eq!(text.as_deref(), Some(REQUEST), "{partials:?}");
        Ok(())
    }

    /// AC-6.6-2.
    #[tokio::test]
    async fn ac_6_6_2_partial_has_text_before_the_last_chunk() -> anyhow::Result<()> {
        let partials = partials().await?;
        let early = &partials[..partials.len() - 1];
        assert!(
            early.iter().any(|partial| !partial.text.is_empty()),
            "no partial before the last chunk has text: {partials:?}"
        );
        Ok(())
    }

    /// AC-6.6-3.
    #[tokio::test]
    async fn ac_6_6_3_reset_drops_the_text() -> anyhow::Result<()> {
        let (before, after) = reset_partials().await?;
        assert!(!before.text.is_empty(), "the audio gives text: {before:?}");
        assert_eq!(after, Partial::default());
        Ok(())
    }

    /// AC-6.6b-1.
    #[tokio::test]
    async fn ac_6_6b_1_voice_end_after_silence_and_speech() -> anyhow::Result<()> {
        let lights = fakes::speech("lights on").await?;
        let mut samples = vec![0; 8000];
        samples.extend(&lights.samples);
        let audio = Audio { samples, ..lights };
        let partials = partials_of(&stt(Device::Cpu)?, &audio)?;
        let silence = &partials[..8000 / CHUNK];
        assert!(
            silence.iter().all(|partial| partial.voice_end_ms.is_none()),
            "a partial of the silence has a voice end: {silence:?}"
        );
        let end = partials.last().and_then(|partial| partial.voice_end_ms);
        let voiced = last_voiced_ms(&audio);
        assert!(
            end.is_some_and(|end| end.abs_diff(voiced) < 100),
            "voice end {end:?}, last voiced sample {voiced} ms"
        );
        Ok(())
    }

    /// AC-6.6b-2.
    #[tokio::test]
    async fn ac_6_6b_2_silence_stays_short_until_the_last_voiced_sample() -> anyhow::Result<()> {
        let audio = fakes::speech(REQUEST).await?;
        let early_commit_ms = config()?.asr.early_commit_ms;
        let partials = partials_of(&stt(Device::Cpu)?, &audio)?;
        let count = usize::try_from(last_voiced_ms(&audio))? / 20;
        for partial in &partials[..count] {
            if let Some(voice_end) = partial.voice_end_ms {
                assert!(partial.vad_ms - voice_end < early_commit_ms, "{partial:?}");
            }
        }
        Ok(())
    }

    /// AC-6.6b-3.
    #[tokio::test]
    async fn ac_6_6b_3_reset_drops_the_voice_end() -> anyhow::Result<()> {
        let (before, after) = reset_partials().await?;
        assert!(
            before.voice_end_ms.is_some(),
            "the audio is voiced: {before:?}"
        );
        assert_eq!(after.voice_end_ms, None);
        Ok(())
    }

    /// AC-9.1b-1.
    #[tokio::test]
    async fn ac_9_1b_1_silence_ends_at_the_accepted_audio() -> anyhow::Result<()> {
        let silent = silent_partials().await?;
        assert!(!silent.is_empty(), "no partial has silence");
        for (accepted_ms, partial) in &silent {
            assert_eq!(partial.vad_ms, *accepted_ms, "{partial:?}");
        }
        Ok(())
    }

    /// AC-9.1b-2.
    #[tokio::test]
    async fn ac_9_1b_2_first_silence_is_min_silence_and_less_than_one_frame() -> anyhow::Result<()>
    {
        let min_silence = config()?.asr.vad_min_silence_ms;
        let silent = silent_partials().await?;
        let (_, first) = silent.first().context("no partial has silence")?;
        let silence = first.vad_ms - first.voice_end_ms.unwrap_or_default();
        assert!(
            (min_silence..min_silence + 32).contains(&silence),
            "silence {silence} ms, vad_min_silence_ms {min_silence}: {first:?}"
        );
        Ok(())
    }

    /// AC-6.6c-1.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_6_6c_1_cuda_final_partial_is_the_request() -> anyhow::Result<()> {
        let partials = partials_of(&stt(Device::Cuda)?, &fakes::speech(REQUEST).await?)?;
        let text = final_text(&partials);
        assert_eq!(text.as_deref(), Some(REQUEST), "{partials:?}");
        Ok(())
    }

    /// AC-6.6c-2.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_6_6c_2_cuda_last_word_latency() -> anyhow::Result<()> {
        let (stt, audio) = (stt(Device::Cuda)?, fakes::speech(REQUEST).await?);
        // The first run warms up the model.
        last_word_latency(&stt, &audio)?;
        let latencies: anyhow::Result<Vec<Duration>> =
            (0..10).map(|_| last_word_latency(&stt, &audio)).collect();
        let mut latencies = latencies?;
        latencies.sort();
        let p90 = latencies[latencies.len() * 9 / 10];
        assert!(
            p90 < Duration::from_millis(300),
            "p90 {p90:?} of {latencies:?}"
        );
        Ok(())
    }

    /// AC-6.7-6.
    #[test]
    fn ac_6_7_6_numbers_become_words() {
        let text = "Set the lights to 30% at 7.30 p.m. and the heat to 72.5 at 3 p.m.";
        assert_eq!(
            intent::normalize(&number_words(text)),
            "set the lights to thirty percent at seven thirty pm and the heat to seventy two point five at three pm"
        );
    }

    /// AC-6.7-1.
    #[tokio::test]
    async fn ac_6_7_1_no_second_pass_gives_none() -> anyhow::Result<()> {
        let audio = fakes::speech(REQUEST).await?;
        assert_eq!(stt(Device::Cpu)?.transcribe(&audio.samples)?, None);
        Ok(())
    }

    /// AC-6.7-2.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_6_7_2_second_pass_gives_the_request() -> anyhow::Result<()> {
        let request = "add dentist to my calendar for monday";
        let audio = fakes::speech(request).await?;
        assert_eq!(second_pass_text(&stt(Device::Cuda)?, &audio)?, request);
        Ok(())
    }

    /// AC-6.7-3.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_6_7_3_second_pass_has_no_higher_word_error_rate() -> anyhow::Result<()> {
        let stt = stt(Device::Cuda)?;
        let (mut first, mut second, mut worse) = (0.0, 0.0, Vec::new());
        for phrase in phrases() {
            let audio = fakes::speech(&phrase).await?;
            let mut stream = stt.stream()?;
            stream.accept(&audio.samples);
            let first_rate = word_error_rate(&phrase, &stream.partial().text)?;
            let text = second_pass_text(&stt, &audio)?;
            let second_rate = word_error_rate(&phrase, &text)?;
            if second_rate > first_rate {
                worse.push(text);
            }
            first += first_rate;
            second += second_rate;
        }
        assert!(
            second <= first,
            "word error rates: {first} in the first pass, {second} in the second pass, worse: {worse:?}"
        );
        Ok(())
    }

    /// AC-6.6c-3.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_6_6c_3_cuda_real_time_factor() -> anyhow::Result<()> {
        let factor = real_time_factor(Device::Cuda).await?;
        assert!(factor < 0.15, "real-time factor {factor}");
        Ok(())
    }

    /// AC-6.6c-5.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_6_6c_5_cpu_real_time_factor() -> anyhow::Result<()> {
        let factor = real_time_factor(Device::Cpu).await?;
        assert!(factor < 0.6, "real-time factor {factor}");
        Ok(())
    }

    /// The first pass of the CPU int8 configuration with `input_gain` and no second pass.
    fn gained_stt(input_gain: u16) -> anyhow::Result<SherpaStt> {
        let asr = AsrConfig {
            input_gain,
            second_pass_dir: None,
            ..int8(config()?.asr)
        };
        SherpaStt::try_new(&asr, Device::Cpu)
    }

    /// `speech(REQUEST)`, and the partials of its quiet copy on the CPU with `input_gain`. The
    /// quiet copy has each sample divided by 32. With 8 and 16, the VAD of `jarvis.toml` finds
    /// voice in the quiet copy with no gain.
    async fn quiet_partials(input_gain: u16) -> anyhow::Result<(Audio, Vec<Partial>)> {
        let audio = fakes::speech(REQUEST).await?;
        let samples = audio.samples.iter().map(|sample| sample / 32).collect();
        let quiet = Audio { samples, ..audio };
        let partials = partials_of(&gained_stt(input_gain)?, &quiet)?;
        Ok((audio, partials))
    }

    /// AC-24.1-4.
    #[tokio::test]
    async fn ac_24_1_4_quiet_speech_without_gain_has_no_voice_end() -> anyhow::Result<()> {
        let (_, partials) = quiet_partials(1).await?;
        let voiced = partials
            .iter()
            .find(|partial| partial.voice_end_ms.is_some());
        assert_eq!(voiced, None);
        Ok(())
    }

    /// AC-24.1-5.
    #[tokio::test]
    async fn ac_24_1_5_gain_gives_the_partials_of_the_loud_copy() -> anyhow::Result<()> {
        let (audio, partials) = quiet_partials(32).await?;
        let voiced = last_voiced_ms(&audio);
        let end = partials.last().and_then(|partial| partial.voice_end_ms);
        assert!(
            end.is_some_and(|end| end.abs_diff(voiced) <= 100),
            "voice end {end:?}, last voiced sample {voiced} ms"
        );
        let samples = audio
            .samples
            .iter()
            .map(|sample| sample / 32 * 32)
            .collect();
        let loud = Audio { samples, ..audio };
        assert_eq!(partials, partials_of(&gained_stt(1)?, &loud)?);
        Ok(())
    }

    /// The samples of `speech("add dentist to my calendar for monday")` with zeros or a cut to
    /// `tenths` tenths of a second.
    async fn dentist(tenths: usize) -> anyhow::Result<Vec<i16>> {
        let mut samples = fakes::speech("add dentist to my calendar for monday")
            .await?
            .samples;
        samples.resize(tenths * usize::from(RATE) / 10, 0);
        Ok(samples)
    }

    /// The p95 of the times of `run` of each of `inputs`, after a warm-up with `warm_up`, and the
    /// sorted times.
    fn p95<T>(
        run: impl Fn(&[i16]) -> anyhow::Result<T>,
        warm_up: &[i16],
        inputs: &[&[i16]],
    ) -> anyhow::Result<(Duration, Vec<Duration>)> {
        run(warm_up)?;
        let mut times = Vec::new();
        for input in inputs {
            let start = Instant::now();
            run(input)?;
            times.push(start.elapsed());
        }
        times.sort();
        // The 95th percentile of 20 times is the 19th, of 100 times the 95th.
        let index = (times.len() * 95 / 100).saturating_sub(1);
        Ok((times[index], times))
    }

    /// AC-6.7-4.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_6_7_4_three_second_utterance_p95() -> anyhow::Result<()> {
        let samples = dentist(30).await?;
        let stt = stt(Device::Cuda)?;
        let (p95, times) = p95(
            |input| stt.transcribe(input),
            &samples,
            &[samples.as_slice(); 20],
        )?;
        assert!(p95 < Duration::from_millis(90), "p95 {p95:?} of {times:?}");
        Ok(())
    }

    /// AC-6.7-7.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_6_7_7_new_lengths_p95() -> anyhow::Result<()> {
        use std::io::Write;

        let samples = dentist(34).await?;
        let prefix = |tenths: usize| &samples[..tenths * usize::from(RATE) / 10];
        let inputs: Vec<&[i16]> = (15..35).map(prefix).collect();
        // The warm-up has a length that no run has.
        let stt = stt(Device::Cuda)?;
        let (p95, times) = p95(|input| stt.transcribe(input), prefix(10), &inputs)?;
        // The test harness captures `eprintln!` of a test that passes, but not a direct write.
        writeln!(std::io::stderr(), "AC-6.7-7: p95 {p95:?} of {times:?}")?;
        assert!(p95 <= Duration::from_millis(90), "p95 {p95:?} of {times:?}");
        Ok(())
    }

    /// AC-6.7-8.
    #[tokio::test]
    async fn ac_6_7_8_input_has_zeros_to_4_s_or_max_utterance() -> anyhow::Result<()> {
        let max_utterance_ms = config()?.asr.max_utterance_ms;
        let short = fakes::speech(REQUEST).await?.samples;
        let long: Vec<i16> = short
            .iter()
            .copied()
            .cycle()
            .take(5 * usize::from(RATE))
            .collect();
        for (samples, ms) in [(short, 4000), (long, max_utterance_ms)] {
            let length = usize::try_from(ms)? * usize::from(RATE) / 1000;
            assert!(samples.len() < length, "{} samples", samples.len());
            let input = padded(&samples, 1, max_utterance_ms)?;
            assert_eq!(input.len(), length, "{} samples", samples.len());
            let (speech, zeros) = input.split_at(samples.len());
            assert_eq!(speech, wave(&samples, 1));
            assert!(zeros.iter().all(|&zero| zero == 0.0), "{zeros:?}");
        }
        Ok(())
    }

    /// AC-18.17-2.
    #[test]
    fn ac_18_17_2_hotword_text_has_ascii_phrases() {
        let phrases = [
            "Beyoncé",
            "AC/DC",
            " Guns N' Roses ",
            "Night: Day",
            "",
            "Desk Lamp",
        ]
        .map(str::to_owned);
        assert_eq!(
            hotword_text(&phrases),
            "Beyonce/AC DC/Guns N' Roses/Night Day/Desk Lamp"
        );
    }

    /// AC-18.17-3.
    #[test]
    fn ac_18_17_3_bpe_vocab_scores_each_token() {
        assert_eq!(
            bpe_vocab("<unk> 0\n\u{2581}the 1\ns 2\n"),
            "<unk>\t-100\n\u{2581}the\t-1\ns\t-1\n"
        );
    }

    /// AC-18.17-4.
    #[tokio::test]
    async fn ac_18_17_4_without_hotwords_radiohead_is_two_words() -> anyhow::Result<()> {
        let audio = fakes::speech("play radiohead").await?;
        let stt = int8_second_pass(false, &["Radiohead".to_owned()])?;
        assert_eq!(second_pass_text(&stt, &audio)?, "play radio head");
        Ok(())
    }

    /// AC-18.17-5.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_18_17_5_cuda_hotword_gives_radiohead() -> anyhow::Result<()> {
        let audio = fakes::speech("play radiohead").await?;
        let stt = stt(Device::Cuda)?;
        stt.set_hotwords(&["Radiohead".to_owned()]);
        assert_eq!(second_pass_text(&stt, &audio)?, "play radiohead");
        Ok(())
    }

    /// AC-18.17-6.
    #[tokio::test]
    async fn ac_18_17_6_house_hotwords_keep_the_request() -> anyhow::Result<()> {
        let request = "add dentist to my calendar for monday";
        let audio = fakes::speech(request).await?;
        let stt = int8_second_pass(true, &house_names())?;
        assert_eq!(second_pass_text(&stt, &audio)?, request);
        Ok(())
    }

    /// AC-18.17-7.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_18_17_7_two_thousand_hotwords_p95() -> anyhow::Result<()> {
        let mut phrases = house_names();
        let count = 2000_usize.saturating_sub(phrases.len());
        phrases.extend((1..=count).map(|number| format!("Name {number}")));
        let stt = stt(Device::Cuda)?;
        stt.set_hotwords(&phrases);
        let samples = dentist(30).await?;
        // 100 runs: with 20 runs, one slow run on a shared GPU fails the p95.
        let (p95, times) = p95(
            |input| stt.transcribe(input),
            &samples,
            &[samples.as_slice(); 100],
        )?;
        assert!(p95 < Duration::from_millis(90), "p95 {p95:?} of {times:?}");
        Ok(())
    }

    /// AC-15.3-6.
    #[tokio::test]
    #[ignore = "GPU host"]
    async fn ac_15_3_6_cpu_voice_embedding_p95() -> anyhow::Result<()> {
        let embedder = SherpaEmbedder::try_new(&config()?.speaker, Device::Cpu)?;
        let rate = u32::from(RATE);
        let embed = |samples: &[i16]| {
            embedder.embed(&Audio {
                samples: samples.to_vec(),
                rate,
            })
        };
        let samples = dentist(30).await?;
        let (p95, times) = p95(embed, &samples, &[samples.as_slice(); 20])?;
        assert!(p95 < Duration::from_millis(80), "p95 {p95:?} of {times:?}");
        Ok(())
    }

    /// The folder of the multi-speaker test voice.
    const TEST_VOICE: &str = "models/vits-piper-en_US-libritts_r-medium";

    /// The IPA of "turn on the kitchen lights". The sherpa-onnx 2 VITS takes phonemes, not text.
    const KITCHEN: &str = "tˈɜːn ɑːn ðə kˈɪtʃən lˈaɪts.";

    /// The IPA of "what is the weather like today".
    const WEATHER: &str = "wʌt ɪz ðə wˈɛðɚ lˈaɪk tədˈeɪ?";

    /// The test voice. The C API replaces a noise scale of 0 with the default, and the smallest
    /// positive scale removes the noise, so the audio is the same in each run.
    fn test_voice() -> anyhow::Result<OfflineTts> {
        let vits = OfflineTtsVitsModelConfig {
            model: Some(format!("{TEST_VOICE}/en_US-libritts_r-medium.onnx")),
            tokens: Some(format!("{TEST_VOICE}/tokens.txt")),
            noise_scale: f32::MIN_POSITIVE,
            noise_scale_w: f32::MIN_POSITIVE,
            ..OfflineTtsVitsModelConfig::default()
        };
        let model = OfflineTtsModelConfig {
            vits,
            ..OfflineTtsModelConfig::default()
        };
        let config = OfflineTtsConfig {
            model,
            ..OfflineTtsConfig::default()
        };
        OfflineTts::create(&config).context("cannot load the test voice")
    }

    /// The voice embedding of `phonemes` from the test voice speaker `sid` of `tts`.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the test voice gives samples in [-1, 1]"
    )]
    fn spoken(tts: &OfflineTts, sid: i32, phonemes: &str) -> anyhow::Result<Vec<f32>> {
        let codepoints: Result<Vec<i32>, _> = phonemes
            .chars()
            .map(|c| i32::try_from(u32::from(c)))
            .collect();
        let generation = GenerationConfig {
            sid,
            phoneme_codepoints: Some(vec![codepoints?]),
            ..GenerationConfig::default()
        };
        let audio = tts
            .generate_with_config("", &generation, None::<fn(&[f32], f32) -> bool>)
            .context("the test voice gives no audio")?;
        let scale = f32::from(i16::MAX);
        let samples = audio
            .samples()
            .iter()
            .map(|&sample| (sample * scale) as i16)
            .collect();
        let rate = u32::try_from(audio.sample_rate())?;
        let embedder = SherpaEmbedder::try_new(&config()?.speaker, Device::Cpu)?;
        embedder.embed(&Audio { samples, rate })
    }

    /// The `person.ali` entity.
    fn ali() -> EntityId {
        EntityId("person.ali".to_owned())
    }

    /// The similarity to `person.ali` of the test voice speaker `sid` with `WEATHER`, when the
    /// profile of `person.ali` has speaker 0 with `KITCHEN`.
    async fn similarity(sid: i32) -> anyhow::Result<f32> {
        let tts = test_voice()?;
        let voices = SherpaVoices::try_new(&config()?.speaker, Arc::new(FakeStore::new(None)))?;
        voices.enroll(&ali(), 1, &spoken(&tts, 0, KITCHEN)?).await?;
        let similarities = voices.similarities(&spoken(&tts, sid, WEATHER)?).await?;
        similarities
            .get("person.ali")
            .copied()
            .context("no similarity")
    }

    /// AC-15.3b-1.
    #[tokio::test]
    async fn ac_15_3b_1_one_speaker_is_above_the_voice_threshold() -> anyhow::Result<()> {
        let (similarity, threshold) = (similarity(0).await?, config()?.speaker.voice_threshold);
        assert!(
            similarity > threshold,
            "similarity {similarity}, threshold {threshold}"
        );
        Ok(())
    }

    /// AC-15.3b-2.
    #[tokio::test]
    async fn ac_15_3b_2_two_speakers_are_below_the_voice_threshold() -> anyhow::Result<()> {
        let (similarity, threshold) = (similarity(900).await?, config()?.speaker.voice_threshold);
        assert!(
            similarity < threshold,
            "similarity {similarity}, threshold {threshold}"
        );
        Ok(())
    }

    /// The sample of `person` with `embedding`.
    fn sample(person: &str, embedding: &[f32]) -> Sample {
        Sample {
            person: person.to_owned(),
            embedding: embedding.to_vec(),
        }
    }

    /// The voices of `store` with `max_samples`.
    fn voices(store: &Arc<FakeStore<Voices>>, max_samples: usize) -> anyhow::Result<SherpaVoices> {
        let speaker = SpeakerConfig {
            max_samples,
            ..config()?.speaker
        };
        SherpaVoices::try_new(&speaker, Arc::clone(store) as _)
    }

    /// AC-15.3b-3.
    #[tokio::test]
    async fn ac_15_3b_3_profile_keeps_the_newest_max_samples() -> anyhow::Result<()> {
        let store = Arc::new(FakeStore::new(None));
        let voices = voices(&store, 2)?;
        voices
            .enroll(&EntityId("person.louis".to_owned()), 0, &[0.0, 1.0])
            .await?;
        for id in [3, 1, 2] {
            voices.enroll(&ali(), id, &[1.0, 0.0]).await?;
        }
        let saved = store.saves().pop().context("no save")?;
        let ids: Vec<u64> = saved.samples.into_keys().collect();
        assert_eq!(ids, [0, 2, 3]);
        Ok(())
    }

    /// AC-15.3b-4.
    #[tokio::test]
    async fn ac_15_3b_4_start_loads_all_profiles() -> anyhow::Result<()> {
        let samples = BTreeMap::from([
            (1, sample("person.ali", &[1.0, 0.0])),
            (2, sample("person.louis", &[0.0, 1.0])),
        ]);
        let store = Arc::new(FakeStore::new(Some(Voices {
            samples,
            ..Voices::default()
        })));
        let similarities = voices(&store, 20)?.similarities(&[1.0, 0.0]).await?;
        let people: Vec<&str> = similarities.keys().map(String::as_str).collect();
        assert_eq!(people, ["person.ali", "person.louis"]);
        assert!(
            similarities["person.ali"] > similarities["person.louis"],
            "{similarities:?}"
        );
        Ok(())
    }

    /// AC-15.6e-5.
    #[test]
    fn ac_15_6e_5_sample_count_counts_the_samples_of_the_person() -> anyhow::Result<()> {
        let samples = BTreeMap::from([
            (1, sample("person.alex", &[1.0, 0.0])),
            (2, sample("person.sam", &[0.0, 1.0])),
            (3, sample("person.alex", &[1.0, 0.1])),
        ]);
        let store = Arc::new(FakeStore::new(Some(Voices {
            samples,
            ..Voices::default()
        })));
        let alex = EntityId("person.alex".to_owned());
        assert_eq!(voices(&store, 20)?.sample_count(&alex), 2);
        Ok(())
    }

    /// AC-15.3b-5.
    #[tokio::test]
    async fn ac_15_3b_5_known_interaction_id_changes_nothing() -> anyhow::Result<()> {
        let store = Arc::new(FakeStore::new(None));
        let voices = voices(&store, 20)?;
        voices.enroll(&ali(), 1, &[1.0, 0.0]).await?;
        voices
            .enroll(&EntityId("person.louis".to_owned()), 1, &[0.0, 1.0])
            .await?;
        let saves = store.saves();
        assert_eq!(saves.len(), 1, "{saves:?}");
        assert_eq!(saves[0].samples[&1], sample("person.ali", &[1.0, 0.0]));
        Ok(())
    }

    /// The `person.sam` entity.
    fn sam() -> EntityId {
        EntityId("person.sam".to_owned())
    }

    /// The voices with `max_samples` and the samples of `person` at `ids`, and their store.
    fn profile(
        person: &str,
        ids: &[u64],
        max_samples: usize,
    ) -> anyhow::Result<(Arc<FakeStore<Voices>>, SherpaVoices)> {
        let samples = ids.iter().map(|&id| (id, sample(person, &[1.0, 0.0])));
        let saved = Voices {
            samples: samples.collect(),
            ..Voices::default()
        };
        let store = Arc::new(FakeStore::new(Some(saved)));
        let voices = voices(&store, max_samples)?;
        Ok((store, voices))
    }

    /// The last voices that `store` saved.
    fn last_save(store: &FakeStore<Voices>) -> anyhow::Result<Voices> {
        store.saves().pop().context("no save")
    }

    /// AC-15.8-1.
    #[tokio::test]
    async fn ac_15_8_1_assign_moves_the_sample() -> anyhow::Result<()> {
        let (store, voices) = profile("person.alex", &[1], 20)?;
        voices.assign(1, Some(&sam()), &[0.0, 1.0]).await?;
        let samples = last_save(&store)?.samples;
        assert_eq!(
            samples,
            BTreeMap::from([(1, sample("person.sam", &[0.0, 1.0]))])
        );
        Ok(())
    }

    /// AC-15.8-2.
    #[tokio::test]
    async fn ac_15_8_2_assign_none_removes_the_sample() -> anyhow::Result<()> {
        let (store, voices) = profile("person.alex", &[1], 20)?;
        voices.assign(1, None, &[1.0, 0.0]).await?;
        let saved = last_save(&store)?;
        assert!(saved.samples.is_empty(), "{saved:?}");
        Ok(())
    }

    /// AC-15.8-3.
    #[tokio::test]
    async fn ac_15_8_3_enroll_after_assign_none_adds_no_sample() -> anyhow::Result<()> {
        let (_store, voices) = profile("person.alex", &[], 20)?;
        voices.assign(1, None, &[1.0, 0.0]).await?;
        voices.enroll(&ali(), 1, &[1.0, 0.0]).await?;
        assert_eq!(voices.sample_count(&ali()), 0);
        Ok(())
    }

    /// AC-15.8-4.
    #[tokio::test]
    async fn ac_15_8_4_assign_keeps_the_newest_max_samples() -> anyhow::Result<()> {
        let (store, voices) = profile("person.sam", &[1, 2], 2)?;
        voices.assign(3, Some(&sam()), &[1.0, 0.0]).await?;
        let ids: Vec<u64> = last_save(&store)?.samples.into_keys().collect();
        assert_eq!(ids, [2, 3]);
        Ok(())
    }

    /// AC-15.8-5.
    #[tokio::test]
    async fn ac_15_8_5_trimmed_pick_still_wins_over_enroll() -> anyhow::Result<()> {
        let (store, voices) = profile("person.sam", &[2, 3], 2)?;
        voices.assign(1, Some(&sam()), &[1.0, 0.0]).await?;
        voices.enroll(&ali(), 1, &[1.0, 0.0]).await?;
        let saves = store.saves();
        assert_eq!(saves.len(), 1, "{saves:?}");
        assert!(!saves[0].samples.contains_key(&1), "{saves:?}");
        assert_eq!(saves[0].picks[&1].as_deref(), Some("person.sam"));
        Ok(())
    }
}
