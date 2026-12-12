//! `Classifier` and `ModelLoader` with ONNX Runtime and a Hugging Face tokenizer.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::Context;
use async_trait::async_trait;
use ort::execution_providers::CPUExecutionProvider;
use ort::execution_providers::CUDAExecutionProvider;
use ort::session::Session;
use ort::session::SessionOutputs;
use ort::session::builder::SessionBuilder;
use ort::value::Tensor;
use serde::Deserialize;
use tokenizers::Encoding;
use tokenizers::Tokenizer;

use crate::Device;
use crate::domain::model;
use crate::domain::model::Prediction;
use crate::ports::Classifier;
use crate::ports::ModelLoader;

/// Loads the model folders that `train/train.py` writes.
pub struct OnnxLoader;

#[async_trait]
impl ModelLoader for OnnxLoader {
    async fn load(&self, dir: &Path, device: Device) -> anyhow::Result<Arc<dyn Classifier>> {
        let dir = dir.to_owned();
        let model =
            tokio::task::spawn_blocking(move || Model::open(&dir, builder(device)?)).await??;
        Ok(Arc::new(OnnxClassifier(Arc::new(model))))
    }
}

/// A `Classifier` that runs each prediction on a blocking thread.
struct OnnxClassifier(Arc<Model>);

#[async_trait]
impl Classifier for OnnxClassifier {
    async fn predict(&self, context: &str, text: &str) -> anyhow::Result<Prediction> {
        let model = Arc::clone(&self.0);
        let (context, text) = (context.to_owned(), text.to_owned());
        tokio::task::spawn_blocking(move || model.predict(&context, &text)).await?
    }
}

/// The contents of `labels.json`.
#[derive(Deserialize)]
struct Labels {
    /// The intent labels in `intent_logits` order.
    labels: Vec<String>,
    /// The slot tags in `slot_logits` order.
    tags: Vec<String>,
}

impl Labels {
    /// Checks that the labels and the tags are unique and match the outputs of `session`.
    ///
    /// # Errors
    ///
    /// A count is not the last dimension of its output, or a name occurs twice.
    fn check(&self, session: &Session) -> anyhow::Result<()> {
        let lists = [
            ("labels", &self.labels, "intent_logits"),
            ("tags", &self.tags, "slot_logits"),
        ];
        for (kind, names, output) in lists {
            let width = width(session, output)?;
            anyhow::ensure!(
                i64::try_from(names.len()) == Ok(width),
                "labels.json has {} {kind}, but {output} has {width}",
                names.len()
            );
            let mut seen = BTreeSet::new();
            if let Some(name) = names.iter().find(|name| !seen.insert(name.as_str())) {
                anyhow::bail!("labels.json has {name} twice in {kind}");
            }
        }
        Ok(())
    }
}

/// One model folder: the session, the tokenizer, the labels and the tags.
struct Model {
    /// The ONNX Runtime session. A run needs exclusive access.
    session: Mutex<Session>,
    /// The tokenizer of `tokenizer.json`.
    tokenizer: Tokenizer,
    /// The labels and the tags.
    labels: Labels,
}

impl Model {
    /// Opens the model folder `dir` with the session options of `builder`.
    ///
    /// # Errors
    ///
    /// A file cannot be read or parsed.
    fn open(dir: &Path, builder: SessionBuilder) -> anyhow::Result<Self> {
        let path = dir.join("labels.json");
        let text =
            fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let labels: Labels = serde_json::from_str(&text)?;
        let session = builder.commit_from_file(dir.join("model.onnx"))?;
        labels.check(&session)?;
        let tokenizer =
            Tokenizer::from_file(dir.join("tokenizer.json")).map_err(anyhow::Error::from_boxed)?;
        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            labels,
        })
    }

    /// The prediction for the pair `(context, text)`.
    ///
    /// # Errors
    ///
    /// The tokenizer or the session fails, or `decode_bio` fails.
    fn predict(&self, context: &str, text: &str) -> anyhow::Result<Prediction> {
        let encoding = self
            .tokenizer
            .encode((context, text), true)
            .map_err(anyhow::Error::from_boxed)?;
        let inputs = ort::inputs![
            "input_ids" => tensor(encoding.get_ids())?,
            "attention_mask" => tensor(encoding.get_attention_mask())?,
            "token_type_ids" => tensor(encoding.get_type_ids())?,
        ];
        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow::anyhow!("a run panicked"))?;
        let outputs = session.run(inputs)?;
        self.prediction(
            &encoding,
            text,
            logits(&outputs, "intent_logits")?,
            logits(&outputs, "slot_logits")?,
        )
    }

    /// The prediction from the logits of the session for `encoding` of `text`.
    ///
    /// # Errors
    ///
    /// The logits are empty or not finite, or `decode_bio` fails.
    fn prediction(
        &self,
        encoding: &Encoding,
        text: &str,
        intent_logits: &[f32],
        slot_logits: &[f32],
    ) -> anyhow::Result<Prediction> {
        anyhow::ensure!(
            valid(intent_logits) && valid(slot_logits),
            "the session output is empty or not finite"
        );
        let ranked = model::ranked(&self.labels.labels, &model::softmax(intent_logits));
        let tokens = encoding
            .get_sequence_ids()
            .into_iter()
            .zip(encoding.get_offsets())
            .zip(slot_logits.chunks(self.labels.tags.len()));
        let mut offsets = Vec::new();
        let mut tag_ids = Vec::new();
        for ((sequence, offset), tag_logits) in tokens {
            if sequence == Some(1) {
                offsets.push(*offset);
                tag_ids.push(top(tag_logits));
            }
        }
        let slots = model::decode_bio(text, &offsets, &tag_ids, &self.labels.tags)
            .map_err(|error| anyhow::anyhow!("cannot decode the slots: {error:?}"))?;
        Ok(Prediction { ranked, slots })
    }
}

/// A session builder that registers the execution provider of `device`.
///
/// # Errors
///
/// ONNX Runtime cannot create its environment or register the provider.
fn builder(device: Device) -> ort::Result<SessionBuilder> {
    let provider = match device {
        Device::Cuda => CUDAExecutionProvider::default().build(),
        Device::Cpu => CPUExecutionProvider::default().build(),
    };
    // The CUDA provider of ort 2.0.0-rc.10 needs the environment but does not create it.
    ort::environment::get_environment()?;
    Session::builder()?.with_execution_providers([provider.error_on_failure()])
}

/// Whether `logits` is not empty and has only finite values.
fn valid(logits: &[f32]) -> bool {
    !logits.is_empty() && logits.iter().all(|logit| logit.is_finite())
}

/// The last dimension of the output `name` of `session`.
///
/// # Errors
///
/// The output is absent or is not a tensor.
fn width(session: &Session, name: &str) -> anyhow::Result<i64> {
    let output = session.outputs.iter().find(|output| output.name == name);
    let shape = output.and_then(|output| output.output_type.tensor_shape());
    shape
        .and_then(|shape| shape.last().copied())
        .context(format!("no tensor output {name}"))
}

/// The input tensor of shape `[1, n]` with the `n` token values `values`.
///
/// # Errors
///
/// ONNX Runtime cannot make the tensor.
fn tensor(values: &[u32]) -> ort::Result<Tensor<i64>> {
    let values: Vec<i64> = values.iter().copied().map(i64::from).collect();
    Tensor::from_array(([1, values.len()], values))
}

/// The values of the `f32` output `name` of `outputs`.
///
/// # Errors
///
/// The output is absent or is not an `f32` tensor.
fn logits<'outputs>(
    outputs: &'outputs SessionOutputs,
    name: &str,
) -> anyhow::Result<&'outputs [f32]> {
    let output = outputs.get(name).context(format!("no output {name}"))?;
    Ok(output.try_extract_tensor::<f32>()?.1)
}

/// The index of the largest of `logits`.
fn top(logits: &[f32]) -> usize {
    let largest = logits
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1));
    largest.map_or(0, |(index, _)| index)
}

/// Tests of the ONNX adapter with the fixture model.
#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::time::Duration;
    use std::time::Instant;

    use crate::domain::model::Slot;
    use crate::domain::training::Example;
    use crate::domain::training::Label;

    /// The fixture model folder.
    const FIXTURE: &str = "models/system-one/fixture";

    /// A context that gives 32 tokens with `TEXT`.
    const CONTEXT: &str = "area: kitchen";

    /// A text that gives 32 tokens with `CONTEXT`.
    const TEXT: &str = "turn on the lights in the kitchen and the living room and set the brightness to fifty percent in the office and the bedroom right now";

    /// Serializes the latency tests, so that one test does not slow the other.
    static LATENCY: Mutex<()> = Mutex::new(());

    /// The fixture model on `device`.
    fn fixture(device: Device) -> anyhow::Result<Model> {
        Model::open(Path::new(FIXTURE), builder(device)?)
    }

    /// The encoding of `CONTEXT` and `TEXT` by the tokenizer of `model`.
    fn encoding(model: &Model) -> anyhow::Result<Encoding> {
        let encoding = model.tokenizer.encode((CONTEXT, TEXT), true);
        encoding.map_err(anyhow::Error::from_boxed)
    }

    /// The execution providers of the nodes that one prediction on `device` runs.
    fn providers(device: Device) -> anyhow::Result<BTreeSet<String>> {
        let folder = tempfile::tempdir()?;
        let builder = builder(device)?.with_profiling(folder.path().join("profile"))?;
        let mut model = Model::open(Path::new(FIXTURE), builder)?;
        model.predict(CONTEXT, TEXT)?;
        let session = model.session.get_mut().expect("no run panicked");
        let profile = fs::read_to_string(session.end_profiling()?)?;
        let events: Vec<serde_json::Value> = serde_json::from_str(&profile)?;
        let providers = events
            .iter()
            .filter_map(|event| event["args"]["provider"].as_str());
        Ok(providers.map(str::to_owned).collect())
    }

    /// The p99 time of `predict` on `device` with 32 tokens, after a warm-up.
    fn p99(device: Device) -> anyhow::Result<Duration> {
        let _only = LATENCY.lock().expect("no latency test panicked");
        let model = fixture(device)?;
        assert_eq!(encoding(&model)?.len(), 32, "token count of the input");
        for _ in 0..100 {
            model.predict(CONTEXT, TEXT)?;
        }
        let mut times = Vec::new();
        for _ in 0..1000 {
            let start = Instant::now();
            model.predict(CONTEXT, TEXT)?;
            times.push(start.elapsed());
        }
        times.sort_unstable();
        Ok(times[989])
    }

    /// Each seed example that is not held out, with its prediction by the fixture model.
    async fn predictions() -> anyhow::Result<Vec<(Example, Prediction)>> {
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        let house = Path::new("src/testing/house.json");
        let set = crate::seed_examples(Path::new("jarvis.toml"), Some(house))?;
        let mut pairs = Vec::new();
        for example in set.examples {
            let prediction = classifier.predict(&example.context, &example.text).await?;
            pairs.push((example, prediction));
        }
        Ok(pairs)
    }

    /// Asserts that the top label is the intent of each example whose intent `wanted` accepts.
    async fn assert_top(wanted: fn(&str) -> bool) -> anyhow::Result<()> {
        for (example, prediction) in predictions().await? {
            if let Label::Intent(intent) = &example.label
                && wanted(intent)
            {
                let top = prediction.ranked.first().map(|pair| pair.0.as_str());
                assert_eq!(top, Some(intent.as_str()), "top label of {}", example.text);
            }
        }
        Ok(())
    }

    /// Asserts that the slots of each example contain the value of each of its `slot` spans.
    async fn assert_slot(slot: &str) -> anyhow::Result<()> {
        for (example, prediction) in predictions().await? {
            for span in example
                .spans
                .iter()
                .flatten()
                .filter(|span| span.slot == slot)
            {
                let expected = Slot {
                    name: slot.to_owned(),
                    value: example.text[span.start..span.end].to_owned(),
                };
                assert!(
                    prediction.slots.contains(&expected),
                    "{expected:?} is not in {:?} of {}",
                    prediction.slots,
                    example.text
                );
            }
        }
        Ok(())
    }

    /// AC-3.12-1.
    #[tokio::test]
    async fn ac_3_12_1_top_label_is_the_intent() -> anyhow::Result<()> {
        assert_top(|intent| intent != "unknown").await
    }

    /// AC-3.12-2.
    #[tokio::test]
    async fn ac_3_12_2_slots_contain_the_area() -> anyhow::Result<()> {
        assert_slot("area").await
    }

    /// AC-3.12-3.
    #[tokio::test]
    async fn ac_3_12_3_slots_contain_the_show() -> anyhow::Result<()> {
        assert_slot("show").await
    }

    /// AC-3.12-4.
    #[tokio::test]
    async fn ac_3_12_4_top_label_is_unknown() -> anyhow::Result<()> {
        assert_top(|intent| intent == "unknown").await
    }

    /// Fails when the fixture model does not give the slot name and value of a case for the text of
    /// that case.
    async fn assert_slots(cases: &[(&str, &str, &str)]) -> anyhow::Result<()> {
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        for (text, name, value) in cases {
            let prediction = classifier.predict(CONTEXT, text).await?;
            let expected = Slot {
                name: (*name).to_owned(),
                value: (*value).to_owned(),
            };
            assert!(
                prediction.slots.contains(&expected),
                "{expected:?} is not in {:?} of {text}",
                prediction.slots
            );
        }
        Ok(())
    }

    /// AC-18.7-7.
    #[tokio::test]
    async fn ac_18_7_7_slots_contain_the_whole_media_name() -> anyhow::Result<()> {
        assert_slots(&[
            ("play hip hop", "media", "hip hop"),
            (
                "play red hot chili peppers",
                "media",
                "red hot chili peppers",
            ),
            ("play some lo fi beats", "media", "lo fi beats"),
        ])
        .await
    }

    /// AC-18.19f-1.
    #[tokio::test]
    async fn ac_18_19f_1_put_show_on_the_tv_is_tv_show() -> anyhow::Result<()> {
        let cases = [
            ("put the floor on the tv", "show", "the floor"),
            ("put survivor on the tv", "show", "survivor"),
        ];
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        for (text, _, _) in cases {
            let prediction = classifier.predict(CONTEXT, text).await?;
            let top = prediction.ranked.first().map(|pair| pair.0.as_str());
            assert_eq!(top, Some("tv_show"), "top label of {text}");
        }
        assert_slots(&cases).await
    }

    /// AC-18.7-8.
    #[tokio::test]
    async fn ac_18_7_8_genre_music_phrase_tags_media_and_group() -> anyhow::Result<()> {
        let threshold = crate::Config::load(Path::new("jarvis.toml"))?
            .model
            .threshold;
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        let text = "play christmas music downstairs";
        let expected =
            [("media", "christmas music"), ("area", "downstairs")].map(|(name, value)| Slot {
                name: name.to_owned(),
                value: value.to_owned(),
            });
        for context in ["area: Office", "area: Kitchen", "area: none"] {
            let prediction = classifier.predict(context, text).await?;
            let (top, probability) = &prediction.ranked[0];
            assert_eq!(top, "play_music", "top label with {context}");
            assert!(
                *probability >= threshold,
                "{context} gives {probability}, under {threshold}"
            );
            assert_eq!(prediction.slots, expected, "slots with {context}");
        }
        Ok(())
    }

    /// AC-18.15-9.
    #[tokio::test]
    async fn ac_18_15_9_slots_contain_the_group_name() -> anyhow::Result<()> {
        let speakers = "play radiohead on the downstairs speakers";
        assert_slots(&[
            ("play jazz downstairs", "media", "jazz"),
            ("play jazz downstairs", "area", "downstairs"),
            (speakers, "media", "radiohead"),
            (speakers, "area", "downstairs speakers"),
        ])
        .await
    }

    /// AC-18.15b-7.
    #[tokio::test]
    async fn ac_18_15b_7_slots_contain_the_group_of_a_control() -> anyhow::Result<()> {
        assert_slots(&[
            ("stop the music downstairs", "area", "downstairs"),
            (
                "pause the music on the downstairs speakers",
                "area",
                "downstairs speakers",
            ),
        ])
        .await
    }

    /// The phrases of AC-11.5-4 with their new intent and their old wrong intent.
    const OPPOSITES: [(&str, &str, &str); 10] = [
        ("turn off the lights", "lights_off", "lights_on"),
        ("turn the lights off", "lights_off", "lights_on"),
        ("lights off", "lights_off", "lights_on"),
        ("turn the fan off", "fan_off", "fan_on"),
        ("turn the air up", "climate_up", "climate_down"),
        ("make it warmer", "climate_up", "climate_down"),
        ("turn the heat up", "climate_up", "climate_down"),
        ("previous song", "music_previous", "music_next"),
        ("unpause the music", "music_resume", "volume_down"),
        ("turn off the tv", "tv_off", "volume_down"),
    ];

    /// The top label and its probability for each phrase of `OPPOSITES`, with the context of the
    /// speculative prediction.
    async fn opposite_tops() -> anyhow::Result<Vec<(String, f32)>> {
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        let mut tops = Vec::new();
        for (text, _, _) in OPPOSITES {
            let prediction = classifier.predict("area: none", text).await?;
            tops.push(prediction.ranked[0].clone());
        }
        Ok(tops)
    }

    /// AC-11.5-4.
    #[tokio::test]
    async fn ac_11_5_4_opposite_phrases_give_the_new_intent_with_confidence() -> anyhow::Result<()>
    {
        let threshold = crate::Config::load(Path::new("jarvis.toml"))?
            .model
            .commit_threshold;
        let tops = opposite_tops().await?;
        for ((text, intent, _), (top, probability)) in OPPOSITES.iter().zip(tops) {
            assert_eq!(top, *intent, "top label of {text}");
            assert!(
                probability >= threshold,
                "{text} gives {intent} {probability}, under {threshold}"
            );
        }
        Ok(())
    }

    /// AC-18.16-8.
    #[tokio::test]
    async fn ac_18_16_8_opposite_phrases_do_not_give_the_old_intent() -> anyhow::Result<()> {
        let tops = opposite_tops().await?;
        for ((text, _, old), (top, _)) in OPPOSITES.iter().zip(tops) {
            assert_ne!(top, *old, "top label of {text}");
        }
        Ok(())
    }

    /// The slot of each markup span of `example`.
    fn marked(example: &Example) -> Vec<Slot> {
        let spans = example.spans.iter().flatten();
        spans
            .map(|span| Slot {
                name: span.slot.clone(),
                value: example.text[span.start..span.end].to_owned(),
            })
            .collect()
    }

    /// Checks that the fixture model gives each seed example of an intent that starts with
    /// `prefix` its intent and the slots of its markup, and gives the names of those intents.
    async fn assert_examples(prefix: &str) -> anyhow::Result<BTreeSet<String>> {
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        let house = Path::new("src/testing/house.json");
        let set = crate::seed_examples(Path::new("jarvis.toml"), Some(house))?;
        let mut intents = BTreeSet::new();
        for example in set.examples {
            let Label::Intent(intent) = &example.label else {
                continue;
            };
            if !intent.starts_with(prefix) {
                continue;
            }
            let prediction = classifier.predict("area: none", &example.text).await?;
            let top = prediction.ranked.first().map(|pair| pair.0.as_str());
            assert_eq!(top, Some(intent.as_str()), "top label of {}", example.text);
            let expected = marked(&example);
            assert_eq!(prediction.slots, expected, "slots of {}", example.text);
            intents.insert(intent.clone());
        }
        Ok(intents)
    }

    /// AC-19.5-6.
    #[tokio::test]
    async fn ac_19_5_6_timer_examples_give_their_intent_and_slots() -> anyhow::Result<()> {
        let intents = assert_examples("timer_").await?;
        assert_eq!(intents.len(), 6, "the timer intents {intents:?}");
        Ok(())
    }

    /// AC-20.6-4.
    #[tokio::test]
    async fn ac_20_6_4_mute_examples_give_mute_and_their_slots() -> anyhow::Result<()> {
        let intents = assert_examples("mute").await?;
        assert_eq!(intents, BTreeSet::from(["mute".to_owned()]));
        Ok(())
    }

    /// Checks that the fixture model gives `intent` at `model.commit_threshold` or more for each
    /// of `texts`.
    async fn assert_confident(intent: &str, texts: &[&str]) -> anyhow::Result<()> {
        let threshold = crate::Config::load(Path::new("jarvis.toml"))?
            .model
            .commit_threshold;
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        for text in texts {
            let prediction = classifier.predict("area: none", text).await?;
            let (top, probability) = &prediction.ranked[0];
            assert_eq!(top, intent, "top label of {text}");
            assert!(
                *probability >= threshold,
                "{text} gives {probability}, under {threshold}"
            );
        }
        Ok(())
    }

    /// The light commands that a new intent must not take from `lights_on`.
    const LIGHT_COMMANDS: [&str; 3] = [
        "turn on the office lights",
        "office lights on",
        "turn the office lights on",
    ];

    /// AC-19.5-7.
    #[tokio::test]
    async fn ac_19_5_7_light_commands_stay_confident() -> anyhow::Result<()> {
        assert_confident("lights_on", &LIGHT_COMMANDS).await
    }

    /// AC-20.6-5.
    #[tokio::test]
    async fn ac_20_6_5_light_commands_stay_confident_with_mute() -> anyhow::Result<()> {
        assert_confident("lights_on", &LIGHT_COMMANDS).await
    }

    /// AC-21.1-8.
    #[tokio::test]
    async fn ac_21_1_8_tv_resume_and_rewind_examples_give_their_intent_and_slots()
    -> anyhow::Result<()> {
        let intents = assert_examples("tv_re").await?;
        let expected = BTreeSet::from(["tv_resume".to_owned(), "tv_rewind".to_owned()]);
        assert_eq!(intents, expected);
        Ok(())
    }

    /// AC-21.1-9.
    #[tokio::test]
    async fn ac_21_1_9_light_commands_stay_confident_with_tv_rewind() -> anyhow::Result<()> {
        assert_confident("lights_on", &LIGHT_COMMANDS).await
    }

    /// AC-21.2-7.
    #[tokio::test]
    async fn ac_21_2_7_resume_examples_give_resume() -> anyhow::Result<()> {
        let intents = assert_examples("resume").await?;
        assert_eq!(intents, BTreeSet::from(["resume".to_owned()]));
        assert_confident("lights_on", &LIGHT_COMMANDS).await
    }

    /// AC-22.2-5.
    #[tokio::test]
    async fn ac_22_2_5_shuffle_examples_give_their_intent() -> anyhow::Result<()> {
        let intents = assert_examples("shuffle_").await?;
        let expected = BTreeSet::from(["shuffle_off".to_owned(), "shuffle_on".to_owned()]);
        assert_eq!(intents, expected);
        assert_confident("lights_on", &LIGHT_COMMANDS).await
    }

    /// Field defect of 2026-11-25: a timer name with no duration went to System Two.
    #[tokio::test]
    async fn fix_a_timer_name_with_no_duration_sets_a_timer() -> anyhow::Result<()> {
        let texts = ["set a timer for the chicken", "timer for the chicken"];
        assert_confident("timer_set", &texts).await
    }

    /// AC-3.12-11.
    #[tokio::test]
    async fn ac_3_12_11_long_text_is_truncated() -> anyhow::Result<()> {
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        let text = "turn on the lights ".repeat(300);
        classifier.predict("area: none", text.trim_end()).await?;
        Ok(())
    }

    /// AC-3.12b-1.
    #[test]
    fn ac_3_12b_1_cpu_uses_only_the_cpu_provider() -> anyhow::Result<()> {
        let expected = BTreeSet::from(["CPUExecutionProvider".to_owned()]);
        assert_eq!(providers(Device::Cpu)?, expected);
        Ok(())
    }

    /// AC-3.12b-2.
    #[test]
    #[ignore = "GPU host"]
    fn ac_3_12b_2_cpu_p99_is_less_than_15_ms() -> anyhow::Result<()> {
        let p99 = p99(Device::Cpu)?;
        assert!(p99 < Duration::from_millis(15), "CPU p99 is {p99:?}");
        Ok(())
    }

    /// AC-3.12b-3.
    #[test]
    #[ignore = "GPU host"]
    fn ac_3_12b_3_cuda_uses_cuda_and_p99_is_less_than_5_ms() -> anyhow::Result<()> {
        let providers = providers(Device::Cuda)?;
        assert!(
            providers.contains("CUDAExecutionProvider"),
            "providers are {providers:?}"
        );
        let p99 = p99(Device::Cuda)?;
        assert!(p99 < Duration::from_millis(5), "CUDA p99 is {p99:?}");
        Ok(())
    }

    /// AC-3.12b-4.
    #[test]
    fn ac_3_12b_4_bad_output_is_an_error() -> anyhow::Result<()> {
        let model = fixture(Device::Cpu)?;
        let encoding = encoding(&model)?;
        let intent = vec![0.0; model.labels.labels.len()];
        let slots = vec![0.0; encoding.len() * model.labels.tags.len()];
        let bad = [
            vec![],
            vec![f32::NAN; slots.len()],
            vec![f32::INFINITY; slots.len()],
        ];
        for logits in &bad {
            for (intent, slots) in [(logits, &slots), (&intent, logits)] {
                let error = model.prediction(&encoding, TEXT, intent, slots);
                let error = error.err().map(|error| error.to_string());
                let expected = "the session output is empty or not finite";
                assert_eq!(error.as_deref(), Some(expected), "{intent:?} and {slots:?}");
            }
        }
        Ok(())
    }

    /// The `libonnxruntime` that `ORT_DYLIB_PATH` names.
    ///
    /// # Panics
    ///
    /// `ORT_DYLIB_PATH` is not set or does not name a `libonnxruntime` in `models/`.
    fn runtime() -> anyhow::Result<PathBuf> {
        let library = PathBuf::from(std::env::var("ORT_DYLIB_PATH")?);
        assert!(
            library.file_stem() == Some("libonnxruntime".as_ref())
                && fs::canonicalize(&library)?.starts_with(fs::canonicalize("models")?),
            "ORT_DYLIB_PATH is {}",
            library.display()
        );
        Ok(library)
    }

    /// AC-6.1-2.
    #[tokio::test]
    async fn ac_6_1_2_tests_load_the_library_folder() -> anyhow::Result<()> {
        runtime()?;
        let classifier = OnnxLoader.load(Path::new(FIXTURE), Device::Cpu).await?;
        classifier.predict(CONTEXT, TEXT).await?;
        Ok(())
    }

    /// AC-6.1-3.
    #[test]
    #[ignore = "GPU host"]
    fn ac_6_1_3_cuda_runs_on_the_shared_library() -> anyhow::Result<()> {
        let provider = runtime()?.with_file_name("libonnxruntime_providers_cuda.so");
        assert!(provider.is_file(), "{} is missing", provider.display());
        let providers = providers(Device::Cuda)?;
        assert!(
            providers.contains("CUDAExecutionProvider"),
            "providers are {providers:?}"
        );
        Ok(())
    }

    /// The first session of a process opens the fixture model on CUDA.
    ///
    /// The test runs itself again in a child process, so that no earlier session exists.
    #[test]
    #[ignore = "GPU host"]
    fn fix_first_cuda_session_creates_the_environment() -> anyhow::Result<()> {
        if std::env::var_os("JARVIS_FRESH_PROCESS").is_some() {
            fixture(Device::Cuda)?;
            return Ok(());
        }
        let name = "adapters::onnx::tests::fix_first_cuda_session_creates_the_environment";
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([name, "--exact", "--ignored"])
            .env("JARVIS_FRESH_PROCESS", "1")
            .status()?;
        assert!(status.success(), "the child process exits with {status}");
        Ok(())
    }

    /// The `load` error for a folder with links to the fixture model and tokenizer and `labels`.
    ///
    /// The folder has no `labels.json` when `labels` is `None`.
    async fn load_error(labels: Option<serde_json::Value>) -> anyhow::Result<String> {
        let folder = tempfile::tempdir()?;
        for file in ["model.onnx", "tokenizer.json"] {
            let target = fs::canonicalize(Path::new(FIXTURE).join(file))?;
            std::os::unix::fs::symlink(target, folder.path().join(file))?;
        }
        if let Some(labels) = labels {
            fs::write(folder.path().join("labels.json"), labels.to_string())?;
        }
        let result = OnnxLoader.load(folder.path(), Device::Cpu).await;
        Ok(result
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default())
    }

    /// The fixture labels and tags.
    fn fixture_labels() -> anyhow::Result<(Vec<String>, Vec<String>)> {
        let labels = fixture(Device::Cpu)?.labels;
        Ok((labels.labels, labels.tags))
    }

    /// AC-3.12c-1.
    #[tokio::test]
    async fn ac_3_12c_1_missing_labels_file_is_an_error() -> anyhow::Result<()> {
        let error = load_error(None).await?;
        assert!(error.contains("labels.json"), "error is {error:?}");
        Ok(())
    }

    /// AC-3.12c-2.
    #[tokio::test]
    async fn ac_3_12c_2_count_mismatch_is_an_error() -> anyhow::Result<()> {
        let (labels, tags) = fixture_labels()?;
        let cases = [
            (&labels[1..], &tags[..], labels.len()),
            (&labels[..], &tags[1..], tags.len()),
        ];
        for (labels, tags, expected) in cases {
            let json = serde_json::json!({ "labels": labels, "tags": tags });
            let error = load_error(Some(json)).await?;
            for count in [expected - 1, expected] {
                assert!(
                    error.contains(&count.to_string()),
                    "{count} is not in {error:?}"
                );
            }
        }
        Ok(())
    }

    /// AC-3.12c-3.
    #[tokio::test]
    async fn ac_3_12c_3_duplicate_is_an_error() -> anyhow::Result<()> {
        let (labels, tags) = fixture_labels()?;
        let mut duplicate_label = labels.clone();
        duplicate_label[2] = labels[1].clone();
        let mut duplicate_tag = tags.clone();
        duplicate_tag[2] = tags[1].clone();
        let cases = [
            (&duplicate_label, &tags, &labels[1]),
            (&labels, &duplicate_tag, &tags[1]),
        ];
        for (labels, tags, duplicate) in cases {
            let json = serde_json::json!({ "labels": labels, "tags": tags });
            let error = load_error(Some(json)).await?;
            assert!(
                error.contains(duplicate.as_str()),
                "{duplicate} is not in {error:?}"
            );
        }
        Ok(())
    }
}
