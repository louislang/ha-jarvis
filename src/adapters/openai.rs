//! `Reasoner` with the `OpenAI` Responses API.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::mem;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context as _;
use async_openai::Client;
use async_openai::config::OpenAIConfig;
use async_openai::types::embeddings::CreateEmbeddingRequestArgs;
use async_openai::types::responses::CreateResponse;
use async_openai::types::responses::CreateResponseArgs;
use async_openai::types::responses::FunctionTool;
use async_openai::types::responses::FunctionToolCall;
use async_openai::types::responses::InputItem;
use async_openai::types::responses::InputParam;
use async_openai::types::responses::OutputItem;
use async_openai::types::responses::Response;
use async_openai::types::responses::ResponseCompletedEvent;
use async_openai::types::responses::ResponseFailedEvent;
use async_openai::types::responses::ResponseFormatJsonSchema;
use async_openai::types::responses::ResponseIncompleteEvent;
use async_openai::types::responses::ResponseOutputItemDoneEvent;
use async_openai::types::responses::ResponseRefusalDeltaEvent;
use async_openai::types::responses::ResponseStreamEvent;
use async_openai::types::responses::ResponseTextDeltaEvent;
use async_openai::types::responses::Status;
use async_openai::types::responses::Tool;
use async_trait::async_trait;
use futures::StreamExt;
use futures::channel::mpsc;
use futures::channel::oneshot;
use futures::future;
use futures::stream;
use futures::stream::BoxStream;
use jiff::Timestamp;
use serde::Deserialize;
use serde::Deserializer;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use tokio::time::Instant;

use crate::OpenAiConfig;
use crate::domain::catalog::Filter;
use crate::domain::catalog::Target;
use crate::domain::decide::EntityState;
use crate::domain::decide::PluginCall;
use crate::domain::decide::Question;
use crate::domain::learn::LearnedIntent;
use crate::domain::learn::LearnedKind;
use crate::domain::learn::LearnedStatus;
use crate::domain::speech;
use crate::domain::state::ServiceCall;
use crate::ports;
use crate::ports::CHECK_TIMEOUT;
use crate::ports::CheckFailure;
use crate::ports::Reasoner;
use crate::ports::Step;

/// The TCP keepalive interval of the pooled connections.
const KEEPALIVE: Duration = Duration::from_secs(30);

/// The input of the warm request.
const WARM_INPUT: &str = "Reply with OK.";

/// The system message of each answer. It has no date or other changing text, so `OpenAI` prompt
/// caching can reuse it.
#[must_use]
pub fn system_prompt() -> &'static str {
    "You are Jarvis, the voice assistant of a house. Answer the request with plain text to speak \
     aloud: short sentences, with no Markdown, lists or emoji. Ask the user a question only with \
     the ask_user tool, never in the text. Do not say again text that you already said in this \
     answer. Say that an action happened only after its tool call succeeded. If the request asks \
     for an action that no tool can do, say that you cannot do it. Answer a question of fact from \
     your own knowledge."
}

/// The system prompt, with the line `Address the user as <address>.` after it when `address` is
/// not empty. The line comes last, so the prompt cache still reuses [`system_prompt`].
fn instructions(address: Option<&str>) -> String {
    match address {
        Some(address) if !address.is_empty() => {
            format!("{}\nAddress the user as {address}.", system_prompt())
        }
        _ => system_prompt().to_owned(),
    }
}

/// The user message of `question`: the local time, the HA location name, the area names, the
/// area, the entities of the area, the entities with no area and the text.
#[must_use]
pub fn user_message(question: &Question) -> String {
    let area = question
        .area
        .as_ref()
        .map_or("none", |area| area.0.as_str());
    format!(
        "Time: {}\nLocation: {}\nAreas: {}\nArea: {area}\nEntities:\n{}Other entities:\n{}Request: {}",
        question.now.strftime("%A %Y-%m-%d %H:%M"),
        question.location,
        question.areas.join(", "),
        entity_list(&question.entities),
        entity_list(&question.unassigned),
        question.text
    )
}

/// One line "- name (entity ID): state" for each of `entities`.
fn entity_list(entities: &[EntityState]) -> String {
    let lines: Vec<String> = entities
        .iter()
        .map(|item| format!("- {} ({}): {}\n", item.name, item.entity_id, item.state))
        .collect();
    lines.concat()
}

/// The `generate` input: `n` new responses for the pool `pool`, unlike each of `existing`, with
/// only the template variables `variables`.
fn generate_prompt(
    pool: &str,
    existing: &[String],
    variables: &BTreeSet<String>,
    n: usize,
) -> String {
    let existing: Vec<String> = existing.iter().map(|text| format!("- {text}\n")).collect();
    let variables: Vec<&str> = variables.iter().map(String::as_str).collect();
    format!(
        "Write {n} new responses of the voice assistant Jarvis for the response pool {pool}. Each \
         response is plain text to speak aloud and differs from each existing response. A \
         response can use only these template variables, as {{{{ name }}}}: {}.\nExisting \
         responses:\n{}",
        variables.join(", "),
        existing.concat()
    )
}

/// The `paraphrase` input: `n` new examples of `target` with only the slots `slots`, or for
/// `unknown`, `n` requests that match none of the intents, with the seed examples of each intent
/// in `seeds`.
fn paraphrase_prompt(
    target: &str,
    seeds: &BTreeMap<String, Vec<String>>,
    slots: &BTreeSet<String>,
    n: usize,
) -> String {
    let task = if target == "unknown" {
        format!(
            "Write {n} requests to the voice assistant Jarvis that match none of these intents, \
             with no [value](slot) markup."
        )
    } else {
        let slots: Vec<&str> = slots.iter().map(String::as_str).collect();
        format!(
            "Write {n} new requests to the voice assistant Jarvis for the intent {target}, in \
             other words than its examples. Mark each slot value as [value](slot), with only \
             these slots: {}.",
            slots.join(", ")
        )
    };
    let mut lines = Vec::new();
    for (name, examples) in seeds {
        lines.push(format!("{name}:\n"));
        lines.extend(examples.iter().map(|example| format!("- {example}\n")));
    }
    format!(
        "{task} Use only lowercase letters, digits, apostrophes and single spaces.\nIntents and \
         examples:\n{}",
        lines.concat()
    )
}

/// The rule of the `propose` input for requests that no plugin tool can answer.
const NEW_PLUGIN_RULE: &str = "If the requests need remote data that no plugin tool gives, kind \
     is new_plugin, needs states that data in one line, and name is the name of the future fetch \
     intent, for example get_traffic.";

/// The `propose` input: one new intent with `n` responses for `texts`, unlike `intents`.
fn propose_prompt(texts: &[String], intents: &[String], tools: &[ports::Tool], n: usize) -> String {
    let texts: Vec<String> = texts.iter().map(|text| format!("- {text}\n")).collect();
    let line = |tool: &ports::Tool| format!("- {}: {}\n", tool.name, tool.description);
    let tools: Vec<String> = tools.iter().map(line).collect();
    format!(
        "Propose one new intent of the voice assistant Jarvis for these requests. The name is \
         snake case and differs from these intent names: {}. kind is command (reply and call the \
         HA service), query (reply with the states of the selected entities), fetch (call the \
         plugin tool plugin with the arguments data), prefetch (ask question before the usual \
         time and reply with its answer), new_plugin, or none when the requests are not suitable \
         for an intent. fresh_min is the minutes that the answer of a fetch or prefetch stays \
         fresh. Write the examples in [value](slot) markup, with only lowercase letters, digits, \
         apostrophes and single spaces, and write {n} responses to speak aloud. \
         {NEW_PLUGIN_RULE}\nRequests:\n{}Plugin tools:\n{}",
        intents.join(", "),
        texts.concat(),
        tools.concat()
    )
}

/// The strict JSON schema of an object with the properties `properties`, each required.
fn object(properties: &Value) -> Value {
    let keys = properties.as_object().into_iter().flat_map(Map::keys);
    let required: Vec<String> = keys.cloned().collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// The JSON schema type of `value`.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// True when `schema` allows the type and, with an `enum`, the value of `value`.
fn allowed(schema: &Value, value: &Value) -> bool {
    let name = Value::from(type_name(value));
    let (types, values) = (&schema["type"], &schema["enum"]);
    let of_type = *types == name || types.as_array().is_some_and(|list| list.contains(&name));
    of_type && values.as_array().is_none_or(|list| list.contains(value))
}

/// True when `value` and its nested values have the types, enums and required keys of `schema`.
fn fits(schema: &Value, value: &Value) -> bool {
    match value {
        _ if !allowed(schema, value) => false,
        Value::Object(object) => {
            let required = schema["required"].as_array().into_iter().flatten();
            let schemas = &schema["properties"];
            let has = |key| matches!(object.get(key), Some(item) if fits(&schemas[key], item));
            required.filter_map(Value::as_str).all(has)
        }
        Value::Array(list) => list.iter().all(|item| fits(&schema["items"], item)),
        _ => true,
    }
}

/// The structured output format `{ "<key>": [string] }`.
fn strings_format(key: &str) -> ResponseFormatJsonSchema {
    ResponseFormatJsonSchema {
        description: None,
        name: key.to_owned(),
        schema: json!({
            "type": "object",
            "properties": {key: {"type": "array", "items": {"type": "string"}}},
            "required": [key],
            "additionalProperties": false,
        }),
        strict: Some(true),
    }
}

/// The proposal format. `data` is a list of `{ key, value }` pairs: a strict schema names each key.
fn proposal_format() -> ResponseFormatJsonSchema {
    let text = json!({"type": "string"});
    let optional = json!({"type": ["string", "null"]});
    let schema = object(&json!({
        "name": text,
        "kind": {"type": "string", "enum": ["command", "query", "fetch", "prefetch", "new_plugin", "none"]},
        "examples": {"type": "array", "items": text},
        "responses": {"type": "array", "items": text},
        "service": optional,
        "plugin": optional,
        "target": {"type": ["string", "null"], "enum": ["entity", "entities", "house", null]},
        "select": {"type": "array", "items": object(&json!({"domain": text, "name": optional, "device_class": optional}))},
        "data": {"type": "array", "items": object(&json!({"key": text, "value": text}))},
        "question": optional,
        "fresh_min": {"type": ["integer", "null"]},
        "needs": optional,
    }));
    ResponseFormatJsonSchema {
        description: None,
        name: "proposal".to_owned(),
        schema,
        strict: Some(true),
    }
}

/// The `LearnedKind` of the proposal kind name of `deserializer`. `fits` refuses other names.
fn kind<'de, D: Deserializer<'de>>(deserializer: D) -> Result<LearnedKind, D::Error> {
    Ok(match String::deserialize(deserializer)?.as_str() {
        "command" => LearnedKind::Command,
        "query" => LearnedKind::Query,
        "fetch" => LearnedKind::Fetch,
        "prefetch" => LearnedKind::Prefetch,
        "new_plugin" => LearnedKind::NewPlugin,
        _ => LearnedKind::None,
    })
}

/// The proposal fields of `LearnedIntent`.
#[derive(Deserialize)]
#[serde(remote = "LearnedIntent", deny_unknown_fields)]
struct ProposalFields {
    /// The intent name.
    name: String,
    /// Not in a proposal: the caller adds the cluster centroid.
    #[serde(skip)]
    centroid: Vec<f32>,
    /// The HA service.
    service: Option<String>,
    /// How Jarvis replies and acts.
    #[serde(deserialize_with = "kind")]
    kind: LearnedKind,
    /// The examples in `[value](slot)` markup.
    examples: Vec<String>,
    /// The response templates.
    responses: Vec<String>,
    /// The tool name of the plugin of a fetch.
    plugin: Option<String>,
    /// The entities that the service gets.
    target: Option<Target>,
    /// Not in a proposal: a proposal uses `select`.
    #[serde(skip)]
    entity: Option<String>,
    /// The entity filters.
    select: Vec<Filter>,
    /// The service data or plugin argument templates.
    #[serde(deserialize_with = "pairs")]
    data: BTreeMap<String, String>,
    /// The question that a prefetch asks System Two.
    question: Option<String>,
    /// How long the answer of a fetch or prefetch stays fresh, in minutes.
    fresh_min: Option<u32>,
    /// The remote data that a new plugin must give.
    needs: Option<String>,
    /// Not in a proposal: the check sets the status.
    #[serde(skip)]
    status: LearnedStatus,
    /// Not in a proposal: the caller adds the cluster texts.
    #[serde(skip)]
    texts: Vec<String>,
    /// Not in a proposal: the plugin request adds it.
    #[serde(skip)]
    request_file: Option<String>,
    /// Not in a proposal: the activation sets it.
    #[serde(skip)]
    activated: Option<Timestamp>,
}

/// One `data` entry of a proposal.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    /// The data key.
    key: String,
    /// The template.
    value: String,
}

/// The map of the `{ key, value }` pairs of `deserializer`.
fn pairs<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error> {
    let pairs: Vec<Pair> = Vec::deserialize(deserializer)?;
    let entries = pairs.into_iter().map(|pair| (pair.key, pair.value));
    Ok(entries.collect())
}

/// The `call_service` tool: one HA service call, with a description that names the
/// `read_services`.
fn call_service(read_services: &[String]) -> Tool {
    let mut description = format!(
        "Calls a Home Assistant service on entities of the house. These services return their \
         data: {}.",
        read_services.join(", ")
    );
    if read_services
        .iter()
        .any(|service| service == "calendar.get_events")
    {
        description.push_str(
            " The data of calendar.get_events has start_date_time (default now), and \
             end_date_time or duration, not both.",
        );
    }
    Tool::Function(FunctionTool {
        name: "call_service".to_owned(),
        description: Some(description),
        parameters: Some(json!({
            "type": "object",
            "properties": {
                "domain": {"type": "string", "description": "For example light."},
                "service": {"type": "string", "description": "For example turn_on."},
                "target": {"type": "array", "items": {"type": "string"}, "description": "Entity IDs."},
                "data": {"type": "object", "description": "The service data."},
            },
            "required": ["domain", "service", "target", "data"],
        })),
        // Strict mode does not permit the free-form `data` object.
        strict: Some(false),
        ..FunctionTool::default()
    })
}

/// The `get_states` tool: the entity states of one area.
fn get_states() -> Tool {
    Tool::Function(FunctionTool {
        name: "get_states".to_owned(),
        description: Some("Gives the entity states of one area of the house.".to_owned()),
        parameters: Some(json!({
            "type": "object",
            "properties": {
                "area": {"type": "string", "description": "An area name or alias."},
            },
            "required": ["area"],
            "additionalProperties": false,
        })),
        strict: Some(true),
        ..FunctionTool::default()
    })
}

/// The `ask_user` tool: one question to the user. Its output is the answer.
fn ask_user() -> Tool {
    strict(&ports::Tool {
        name: "ask_user".to_owned(),
        description: "Asks the user one short question when the request needs more data. The \
                      output is the answer of the user."
            .to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {"question": {"type": "string", "description": "The question to speak."}},
            "required": ["question"],
            "additionalProperties": false,
        }),
    })
}

/// The strict function tool of `tool`.
fn strict(tool: &ports::Tool) -> Tool {
    Tool::Function(FunctionTool {
        name: tool.name.clone(),
        description: Some(tool.description.clone()),
        parameters: Some(tool.parameters.clone()),
        strict: Some(true),
        ..FunctionTool::default()
    })
}

/// The arguments of an `ask_user` tool call.
#[derive(Deserialize)]
struct AskArguments {
    /// The question to speak.
    question: String,
}

/// The `function_call_output` item with the output `output` of the call `call_id`.
///
/// # Errors
///
/// The item does not parse.
fn output(call_id: &str, output: &str) -> anyhow::Result<InputItem> {
    let item = json!({"type": "function_call_output", "call_id": call_id, "output": output});
    Ok(serde_json::from_value(item)?)
}

/// The arguments of a `get_states` tool call.
#[derive(Deserialize)]
struct StatesArguments {
    /// An area name or alias.
    area: String,
}

/// The arguments of a `call_service` tool call.
#[derive(Deserialize)]
struct Arguments {
    /// For example `light`.
    domain: String,
    /// For example `turn_on`.
    service: String,
    /// The target entity IDs.
    target: Vec<String>,
    /// The service data.
    data: Map<String, Value>,
}

/// The text in `buffer` as the last sentence, or `None` when it is empty.
fn rest(buffer: &mut String) -> Option<Step> {
    let rest = mem::take(buffer);
    (!rest.is_empty()).then_some(Step::Sentence(rest))
}

/// The steps of the answer stream `event`. A refusal is spoken as the answer. `buffer` keeps the
/// text after the last complete sentence.
///
/// # Errors
///
/// The response failed or is incomplete, or the stream gives an error.
fn steps(buffer: &mut String, event: ResponseStreamEvent) -> anyhow::Result<Vec<Step>> {
    match event {
        ResponseStreamEvent::ResponseOutputTextDelta(ResponseTextDeltaEvent { delta, .. })
        | ResponseStreamEvent::ResponseRefusalDelta(ResponseRefusalDeltaEvent { delta, .. }) => {
            let (complete, rest) = speech::sentences(buffer, &delta);
            *buffer = rest;
            Ok(complete.into_iter().map(Step::Sentence).collect())
        }
        ResponseStreamEvent::ResponseCompleted(_) => {
            Ok(rest(buffer).into_iter().chain([Step::Done]).collect())
        }
        ResponseStreamEvent::ResponseFailed(ResponseFailedEvent { response, .. })
        | ResponseStreamEvent::ResponseIncomplete(ResponseIncompleteEvent { response, .. }) => {
            anyhow::bail!("the response is {:?}", response.status)
        }
        ResponseStreamEvent::ResponseError(error) => {
            anyhow::bail!("the response stream failed: {}", error.message)
        }
        _ => Ok(Vec::new()),
    }
}

/// One answer in progress: one response request for each round of tool calls.
struct Answer {
    /// The API client.
    client: Client<OpenAIConfig>,
    /// The request of the next response.
    request: CreateResponse,
    /// The tool outputs of the current response.
    outputs: Vec<InputItem>,
    /// The `ask_user` call of the current response.
    asked: Option<FunctionToolCall>,
    /// The number of tool calls that the answer can still make.
    calls_left: u32,
    /// The tool names of the plugins.
    plugins: Vec<String>,
    /// The channel of the steps to the consumer.
    steps: mpsc::UnboundedSender<anyhow::Result<Step>>,
}

impl Answer {
    /// Sends the steps of one response and runs its tool calls. True when the response
    /// completes with a tool call, so the answer continues.
    async fn round(&mut self) -> anyhow::Result<bool> {
        let request = self.request.clone();
        let mut events = self.client.responses().create_stream(request).await?;
        let mut buffer = String::new();
        let mut next = false;
        while let Some(event) = events.next().await {
            next |= self.event(&mut buffer, event?).await?;
        }
        Ok(next)
    }

    /// Sends the steps of `event` or runs its tool call. `buffer` keeps the text after the last
    /// complete sentence. True when the response completes with a tool call.
    async fn event(
        &mut self,
        buffer: &mut String,
        event: ResponseStreamEvent,
    ) -> anyhow::Result<bool> {
        match event {
            ResponseStreamEvent::ResponseOutputItemDone(ResponseOutputItemDoneEvent {
                item: OutputItem::FunctionCall(call),
                ..
            }) => self.call(call).await?,
            ResponseStreamEvent::ResponseCompleted(ResponseCompletedEvent { response, .. })
                if self.asked.is_some() || !self.outputs.is_empty() =>
            {
                return self.completed(buffer, response.id);
            }
            event => self.send(steps(buffer, event)?)?,
        }
        Ok(false)
    }

    /// Sends the text in `buffer` at the end of the response `response_id` with a tool call. Then
    /// sends the question of its `ask_user` call, or makes the next request with the tool outputs.
    /// True when the answer continues.
    ///
    /// # Errors
    ///
    /// The arguments of the `ask_user` call are not valid.
    fn completed(&mut self, buffer: &mut String, response_id: String) -> anyhow::Result<bool> {
        let Some(call) = self.asked.take() else {
            self.request.previous_response_id = Some(response_id);
            self.request.input = InputParam::Items(mem::take(&mut self.outputs));
            self.send(rest(buffer))?;
            return Ok(true);
        };
        let arguments: AskArguments = serde_json::from_str(&call.arguments)?;
        let ask = Step::Ask {
            question: arguments.question,
            response_id,
            call_id: call.call_id,
        };
        self.send(rest(buffer).into_iter().chain([ask]))?;
        Ok(false)
    }

    /// Runs the tool call `call` through the consumer and keeps its output. Keeps an `ask_user`
    /// call for the end of the response.
    async fn call(&mut self, call: FunctionToolCall) -> anyhow::Result<()> {
        if call.name == "ask_user" {
            self.asked = Some(call);
            return Ok(());
        }
        let (reply, result) = oneshot::channel();
        let result = match self.step(&call, reply) {
            Ok(step) => {
                self.send([step])?;
                result.await?
            }
            Err(error) => Err(error),
        };
        let text = match result {
            Ok(Some(response)) => response.to_string(),
            Ok(None) => "done".to_owned(),
            Err(error) => format!("error: {error:#}"),
        };
        self.outputs.push(output(&call.call_id, &text)?);
        Ok(())
    }

    /// The step of the tool call `call` with its result sender `reply`. An error when the
    /// answer has `max_tool_calls` calls or the arguments are not valid.
    fn step(
        &mut self,
        call: &FunctionToolCall,
        reply: oneshot::Sender<anyhow::Result<Option<Value>>>,
    ) -> anyhow::Result<Step> {
        self.calls_left = self.calls_left.checked_sub(1).context("limit reached")?;
        if call.name == "get_states" {
            let arguments: StatesArguments = serde_json::from_str(&call.arguments)?;
            return Ok(Step::States(arguments.area, reply));
        }
        if self.plugins.contains(&call.name) {
            let arguments: Map<String, Value> = serde_json::from_str(&call.arguments)?;
            let plugin = call.name.clone();
            return Ok(Step::Plugin(PluginCall { plugin, arguments }, reply));
        }
        let arguments: Arguments = serde_json::from_str(&call.arguments)?;
        let service_call = ServiceCall {
            domain: arguments.domain,
            service: arguments.service,
            target: arguments.target,
            data: arguments.data,
            return_response: false,
        };
        Ok(Step::Call(service_call, reply))
    }

    /// Sends `steps` to the consumer.
    fn send(&self, steps: impl IntoIterator<Item = Step>) -> anyhow::Result<()> {
        for step in steps {
            self.steps.unbounded_send(Ok(step))?;
        }
        Ok(())
    }
}

/// A `Reasoner` on one HTTP client for the process life. Its pooled connections have no idle
/// timeout and TCP keepalive.
pub struct OpenAiReasoner {
    /// The API client on the pooled HTTP client.
    client: Client<OpenAIConfig>,
    /// The model of each request.
    model: String,
    /// The output token limit of an answer.
    max_output_tokens: u32,
    /// The output token limit of a structured output.
    bulk_max_output_tokens: u32,
    /// The model of each embeddings request.
    embedding_model: String,
    /// The number of responses of a proposal.
    responses: usize,
    /// The most tool calls of one answer.
    max_tool_calls: u32,
    /// The services that a call runs with `return_response`.
    read_services: Vec<String>,
    /// The tools of the plugins.
    plugins: Vec<ports::Tool>,
    /// The time since the last request after which `warm` sends a request.
    warm_idle: Duration,
    /// The time of the last request, or `None` before the first request.
    last_request: Mutex<Option<Instant>>,
}

impl OpenAiReasoner {
    /// A reasoner of `config` with the API key `key`, the tools `plugins` and proposal `responses`.
    ///
    /// # Errors
    ///
    /// The HTTP client cannot be built.
    pub fn try_new(
        config: &OpenAiConfig,
        key: &str,
        plugins: Vec<ports::Tool>,
        responses: usize,
    ) -> anyhow::Result<Self> {
        let api = OpenAIConfig::new().with_api_key(key);
        Self::try_with_api(config, api, plugins, responses)
    }

    /// A reasoner of `config` on the API `api`, the tools `plugins` and proposal `responses`.
    ///
    /// # Errors
    ///
    /// The HTTP client cannot be built.
    fn try_with_api(
        config: &OpenAiConfig,
        api: OpenAIConfig,
        plugins: Vec<ports::Tool>,
        responses: usize,
    ) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .pool_idle_timeout(None)
            .tcp_keepalive(KEEPALIVE)
            .build()?;
        Ok(Self {
            client: Client::build(http, api),
            model: config.model.clone(),
            max_output_tokens: config.max_output_tokens,
            bulk_max_output_tokens: config.bulk_max_output_tokens,
            embedding_model: config.embedding_model.clone(),
            responses,
            max_tool_calls: config.max_tool_calls,
            read_services: config.read_services.clone(),
            plugins,
            warm_idle: Duration::from_secs(config.warm_idle_s),
            last_request: Mutex::new(None),
        })
    }

    /// The response to `request`.
    ///
    /// # Errors
    ///
    /// The request fails, or the response is incomplete.
    async fn create(&self, request: CreateResponse) -> anyhow::Result<Response> {
        let response = self.client.responses().create(request).await?;
        anyhow::ensure!(
            response.status != Status::Incomplete,
            "the response is incomplete: {:?}",
            response.incomplete_details
        );
        Ok(response)
    }

    /// Records a request now when the last request is `idle` or more ago, or when there is no
    /// last request. True when it records.
    ///
    /// # Errors
    ///
    /// An earlier record panicked.
    fn record_when_idle(&self, idle: Duration) -> anyhow::Result<bool> {
        let mut last_request = self
            .last_request
            .lock()
            .map_err(|_poisoned| anyhow::anyhow!("an earlier record panicked"))?;
        let now = Instant::now();
        if last_request.is_some_and(|last| now.duration_since(last) < idle) {
            return Ok(false);
        }
        *last_request = Some(now);
        Ok(true)
    }

    /// The structured output `format` of the input `prompt`.
    ///
    /// # Errors
    ///
    /// The request fails, or the output is not JSON or does not fit the schema.
    async fn structured(
        &self,
        format: ResponseFormatJsonSchema,
        prompt: String,
    ) -> anyhow::Result<Value> {
        let schema = format.schema.clone();
        let request = CreateResponseArgs::default()
            .model(&self.model)
            .input(prompt)
            .text(format)
            .max_output_tokens(self.bulk_max_output_tokens)
            .build()?;
        self.record_when_idle(Duration::ZERO)?;
        let response = self.create(request).await?;
        let text = response.output_text().context("the response has no text")?;
        let value: Value = serde_json::from_str(&text)?;
        anyhow::ensure!(fits(&schema, &value), "the output does not fit the schema");
        Ok(value)
    }

    /// The strings of the structured output `{ "<key>": [string] }` of the input `prompt`.
    ///
    /// # Errors
    ///
    /// The request fails, or the output does not fit the format.
    async fn strings(&self, key: &str, prompt: String) -> anyhow::Result<Vec<String>> {
        let output = self.structured(strings_format(key), prompt).await?;
        let mut object: Map<String, Value> = serde_json::from_value(output)?;
        let strings = object.remove(key).context("the output has no strings")?;
        anyhow::ensure!(object.is_empty(), "the output has other fields: {object:?}");
        Ok(serde_json::from_value(strings)?)
    }

    /// The first response request of the answer to `question`, with `call_service`, `get_states`,
    /// `ask_user` and the plugin tools, and one tool call at a time. When `question` answers an
    /// `ask_user` call, only its text as the output of the call, after the response of the call.
    ///
    /// # Errors
    ///
    /// The request cannot be built.
    fn request(&self, question: &Question) -> anyhow::Result<CreateResponse> {
        let mut tools = vec![call_service(&self.read_services), get_states(), ask_user()];
        tools.extend(self.plugins.iter().map(strict));
        let mut request = CreateResponseArgs::default();
        request
            .model(&self.model)
            .instructions(instructions(question.address.as_deref()))
            .tools(tools)
            .max_output_tokens(self.max_output_tokens)
            .parallel_tool_calls(false);
        match &question.answers {
            Some(call) => request
                .previous_response_id(&call.response_id)
                .input(InputParam::Items(vec![output(
                    &call.call_id,
                    &question.text,
                )?])),
            None => request.input(user_message(question)),
        };
        Ok(request.build()?)
    }
}

#[async_trait]
impl Reasoner for OpenAiReasoner {
    async fn warm(&self) -> anyhow::Result<()> {
        if !self.record_when_idle(self.warm_idle)? {
            return Ok(());
        }
        let request = CreateResponseArgs::default()
            .model(&self.model)
            .input(WARM_INPUT)
            .max_output_tokens(self.max_output_tokens)
            .store(false)
            .build()?;
        self.create(request).await?;
        Ok(())
    }

    fn answer(&self, question: &Question) -> BoxStream<'static, anyhow::Result<Step>> {
        let request = self.request(question);
        let recorded = self.record_when_idle(Duration::ZERO);
        let client = self.client.clone();
        let calls_left = self.max_tool_calls;
        let plugins = self.plugins.iter().map(|tool| tool.name.clone()).collect();
        let (steps, receiver) = mpsc::unbounded();
        let errors = steps.clone();
        let run = async move {
            recorded?;
            let mut answer = Answer {
                client,
                request: request?,
                outputs: Vec::new(),
                asked: None,
                calls_left,
                plugins,
                steps,
            };
            while answer.round().await? {}
            Ok(())
        };
        let run =
            stream::once(
                async move { run.await.or_else(|error| errors.unbounded_send(Err(error))) },
            );
        // The steps and the error go through one channel, so the error comes after the steps.
        stream::select(receiver, run.filter_map(|_sent| future::ready(None))).boxed()
    }

    async fn generate(
        &self,
        pool: &str,
        existing: &[String],
        variables: &BTreeSet<String>,
        n: usize,
    ) -> anyhow::Result<Vec<String>> {
        let prompt = generate_prompt(pool, existing, variables, n);
        self.strings("responses", prompt).await
    }

    async fn paraphrase(
        &self,
        target: &str,
        seeds: &BTreeMap<String, Vec<String>>,
        slots: &BTreeSet<String>,
        n: usize,
    ) -> anyhow::Result<Vec<String>> {
        let prompt = paraphrase_prompt(target, seeds, slots, n);
        self.strings("examples", prompt).await
    }

    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        let request = CreateEmbeddingRequestArgs::default()
            .model(&self.embedding_model)
            .input(texts.to_vec())
            .build()?;
        self.record_when_idle(Duration::ZERO)?;
        let response = self.client.embeddings().create(request).await?;
        let vectors = response.data.into_iter().map(|item| item.embedding);
        Ok(vectors.collect())
    }

    async fn propose(
        &self,
        texts: &[String],
        intents: &[String],
        tools: &[ports::Tool],
    ) -> anyhow::Result<LearnedIntent> {
        let prompt = propose_prompt(texts, intents, tools, self.responses);
        let output = self.structured(proposal_format(), prompt).await?;
        Ok(ProposalFields::deserialize(output)?)
    }
}

/// Checks `key` with `GET <base>/v1/models`.
///
/// # Errors
///
/// `OpenAI` refuses the key, or gives no answer within [`CHECK_TIMEOUT`].
pub async fn check(base: &str, key: &str) -> Result<(), CheckFailure> {
    let Ok(client) = reqwest::Client::builder().timeout(CHECK_TIMEOUT).build() else {
        return Err(CheckFailure::Unreachable);
    };
    let reply = client.get(format!("{base}/v1/models")).bearer_auth(key);
    CheckFailure::http(reply.send().await.ok().map(|reply| reply.status().as_u16()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use futures::TryStreamExt;
    use serde_json::Value;
    use serde_json::json;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers;

    use crate::Config;
    use crate::domain::catalog::Catalog;
    use crate::domain::decide;
    use crate::domain::decide::AskCall;
    use crate::domain::intent;
    use crate::domain::state::AreaId;
    use crate::domain::state_cache::StateCache;
    use crate::domain::training;
    use crate::testing::fakes::FakePlugin;
    use crate::testing::fakes::house;

    /// A response object with `status`.
    fn response(status: &str) -> Value {
        json!({
            "id": "resp_1",
            "object": "response",
            "created_at": 0,
            "model": "gpt-4.1-nano",
            "output": [],
            "status": status,
        })
    }

    /// A mock `OpenAI` server that answers each response request with `status`, and a reasoner of
    /// `jarvis.toml` on it.
    async fn mock(status: &str) -> anyhow::Result<(MockServer, OpenAiReasoner)> {
        serve(ResponseTemplate::new(200).set_body_json(response(status))).await
    }

    /// The tool name of the test plugin.
    const PLUGIN: &str = "get_test";

    /// A mock `OpenAI` server that answers each response request with `template`, and a reasoner
    /// of `jarvis.toml` with the tool of the test plugin on it.
    async fn serve(template: ResponseTemplate) -> anyhow::Result<(MockServer, OpenAiReasoner)> {
        use crate::ports::Plugin;
        let server = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .and(matchers::path("/responses"))
            .respond_with(template)
            .mount(&server)
            .await;
        let config = Config::parse(include_str!("../../jarvis.toml"))?;
        let api = OpenAIConfig::new()
            .with_api_key("key")
            .with_api_base(server.uri());
        let tools = vec![FakePlugin::new(PLUGIN).tool()];
        let responses = config.learn.responses;
        let reasoner = OpenAiReasoner::try_with_api(&config.openai, api, tools, responses)?;
        Ok((server, reasoner))
    }

    /// The number of requests that `server` received.
    async fn requests(server: &MockServer) -> anyhow::Result<usize> {
        let requests = server.received_requests().await;
        Ok(requests.context("the server records no requests")?.len())
    }

    /// The number of requests of a first `warm` and of a second `warm` `idle_s` seconds later.
    async fn warm_twice(idle_s: u64) -> anyhow::Result<(usize, usize)> {
        let (server, reasoner) = mock("completed").await?;
        reasoner.warm().await?;
        let first = requests(&server).await?;
        tokio::time::advance(Duration::from_secs(idle_s)).await;
        reasoner.warm().await?;
        Ok((first, requests(&server).await? - first))
    }

    /// AC-7.1-1.
    #[tokio::test(start_paused = true)]
    async fn ac_7_1_1_first_warm_sends_one_request() -> anyhow::Result<()> {
        assert_eq!(warm_twice(0).await?.0, 1);
        Ok(())
    }

    /// AC-7.1-2.
    #[tokio::test(start_paused = true)]
    async fn ac_7_1_2_warm_within_warm_idle_s_sends_no_request() -> anyhow::Result<()> {
        assert_eq!(warm_twice(59).await?.1, 0);
        Ok(())
    }

    /// AC-7.1-3.
    #[tokio::test(start_paused = true)]
    async fn ac_7_1_3_warm_after_warm_idle_s_sends_one_request() -> anyhow::Result<()> {
        assert_eq!(warm_twice(60).await?.1, 1);
        Ok(())
    }

    /// AC-7.1-5.
    #[tokio::test(start_paused = true)]
    async fn ac_7_1_5_incomplete_response_is_an_error() -> anyhow::Result<()> {
        let (_server, reasoner) = mock("incomplete").await?;
        let error = reasoner.warm().await.err().context("warm succeeded")?;
        assert!(
            format!("{error:#}").contains("incomplete"),
            "the error is {error:#}"
        );
        Ok(())
    }

    /// The question "what is on" from `area` of the reference house on Monday 2026-10-26 08:00,
    /// the local time in `America/Chicago`.
    fn question(area: Option<&str>) -> Question {
        let house = house();
        let location = house.config.location_name.clone();
        let cache = StateCache::load(house);
        let area = area.map(|area| AreaId(area.to_owned()));
        let now = jiff::civil::date(2026, 10, 26).at(8, 0, 0, 0);
        let domains = ["calendar", "todo"];
        decide::question(
            "what is on",
            area.as_ref(),
            &location,
            now,
            &cache,
            &domains,
        )
    }

    /// The user message of `question(area)`.
    fn asked(area: Option<&str>) -> String {
        user_message(&question(area))
    }

    /// A response stream of `events` and a completed event.
    fn stream(events: impl IntoIterator<Item = Value>) -> ResponseTemplate {
        let completed = json!({
            "type": "response.completed",
            "sequence_number": 0,
            "response": response("completed"),
        });
        let events: Vec<String> = events
            .into_iter()
            .chain([completed])
            .map(|event| format!("data: {event}\n\n"))
            .collect();
        ResponseTemplate::new(200).set_body_raw(events.concat(), "text/event-stream")
    }

    /// A response stream of `deltas` of the event `kind`.
    fn spoken(kind: &str, deltas: &[&str]) -> ResponseTemplate {
        stream(deltas.iter().map(|delta| {
            json!({
                "type": kind,
                "sequence_number": 0,
                "item_id": "msg_1",
                "output_index": 0,
                "content_index": 0,
                "delta": delta,
            })
        }))
    }

    /// A step with the reply of a call left out.
    #[derive(Debug, PartialEq)]
    enum Seen {
        /// A sentence.
        Sentence(String),
        /// A service call.
        Call(ServiceCall),
        /// A read of the states of an area.
        States(String),
        /// A plugin call.
        Plugin(PluginCall),
        /// A question to the user.
        Ask {
            /// The question text.
            question: String,
            /// The ID of the response that asks.
            response_id: String,
            /// The ID of the `ask_user` call.
            call_id: String,
        },
        /// The end of the answer.
        Done,
    }

    /// Sends `{"state": "on"}` on `reply`.
    fn on(reply: oneshot::Sender<anyhow::Result<Option<Value>>>) -> anyhow::Result<()> {
        let sent = reply.send(Ok(Some(json!({"state": "on"}))));
        anyhow::ensure!(sent.is_ok(), "the answer dropped the reply");
        Ok(())
    }

    /// The steps of an answer that a mock `OpenAI` server streams as `template`, then "It is on."
    /// after a tool output, and the server. Each tool call gives `{"state": "on"}`.
    async fn served(template: ResponseTemplate) -> anyhow::Result<(MockServer, Vec<Seen>)> {
        let (server, reasoner) = serve(template).await?;
        Mock::given(matchers::body_string_contains("function_call_output"))
            .respond_with(spoken(TEXT, &["It is on."]))
            .with_priority(1)
            .mount(&server)
            .await;
        let mut steps = reasoner.answer(&question(Some("kitchen")));
        let mut seen = Vec::new();
        while let Some(step) = steps.try_next().await? {
            seen.push(observed(step)?);
        }
        Ok((server, seen))
    }

    /// `step` with its reply left out. Sends `{"state": "on"}` on the reply of a tool call.
    fn observed(step: Step) -> anyhow::Result<Seen> {
        Ok(match step {
            Step::Sentence(text) => Seen::Sentence(text),
            Step::Call(call, reply) => {
                on(reply)?;
                Seen::Call(call)
            }
            Step::States(area, reply) => {
                on(reply)?;
                Seen::States(area)
            }
            Step::Plugin(call, reply) => {
                on(reply)?;
                Seen::Plugin(call)
            }
            Step::Ask {
                question,
                response_id,
                call_id,
            } => Seen::Ask {
                question,
                response_id,
                call_id,
            },
            Step::Done => Seen::Done,
        })
    }

    /// The steps of an answer that a mock `OpenAI` server streams as `deltas` of the event `kind`.
    async fn answered(kind: &str, deltas: &[&str]) -> anyhow::Result<Vec<Seen>> {
        Ok(served(spoken(kind, deltas)).await?.1)
    }

    /// The steps of an answer whose first response has a call `call_<n>` for each tool name and
    /// arguments of `calls`, and the body of each request.
    async fn requested(calls: &[(&str, &str)]) -> anyhow::Result<(Vec<Seen>, Vec<Value>)> {
        let calls = calls.iter().zip(1..).map(|((tool, arguments), number)| {
            json!({
                "type": "response.output_item.done",
                "sequence_number": 0,
                "output_index": 0,
                "item": {
                    "type": "function_call",
                    "call_id": format!("call_{number}"),
                    "name": tool,
                    "arguments": arguments,
                },
            })
        });
        let (server, seen) = served(stream(calls)).await?;
        let requests = server.received_requests().await.context("no requests")?;
        let bodies: serde_json::Result<Vec<Value>> =
            requests.iter().map(wiremock::Request::body_json).collect();
        Ok((seen, bodies?))
    }

    /// The steps of an answer whose first response has a call `call_<n>` for each tool name and
    /// arguments of `calls`, and the tool outputs of the last request.
    async fn tool_called(calls: &[(&str, &str)]) -> anyhow::Result<(Vec<Seen>, Vec<Value>)> {
        let (seen, bodies) = requested(calls).await?;
        let input = bodies.last().context("no request")?["input"]
            .as_array()
            .context("the input is not a list")?;
        let outputs = input
            .iter()
            .filter(|item| item["type"] == "function_call_output");
        Ok((seen, outputs.cloned().collect()))
    }

    /// `tool_called` for a `call_service` call with each of `arguments`.
    async fn called(arguments: &[&str]) -> anyhow::Result<(Vec<Seen>, Vec<Value>)> {
        let calls: Vec<(&str, &str)> = arguments
            .iter()
            .map(|&arguments| ("call_service", arguments))
            .collect();
        tool_called(&calls).await
    }

    /// Valid `call_service` arguments.
    const LIGHT_ON: &str = r#"{"domain": "light", "service": "turn_on",
        "target": ["light.overhead"], "data": {"brightness_pct": 50}}"#;

    /// AC-7.4-1.
    #[tokio::test(start_paused = true)]
    async fn ac_7_4_1_tool_call_gives_call_step() -> anyhow::Result<()> {
        let (seen, _outputs) = called(&[LIGHT_ON]).await?;
        let call = ServiceCall {
            domain: "light".to_owned(),
            service: "turn_on".to_owned(),
            target: vec!["light.overhead".to_owned()],
            data: serde_json::from_value(json!({"brightness_pct": 50}))?,
            return_response: false,
        };
        assert_eq!(seen[0], Seen::Call(call));
        Ok(())
    }

    /// AC-7.4-2.
    #[tokio::test(start_paused = true)]
    async fn ac_7_4_2_result_goes_to_the_model_then_final_text() -> anyhow::Result<()> {
        let (seen, outputs) = called(&[LIGHT_ON]).await?;
        let output = json!({
            "type": "function_call_output",
            "call_id": "call_1",
            "output": r#"{"state":"on"}"#,
        });
        assert_eq!(outputs, [output]);
        assert_eq!(
            seen[1..],
            [Seen::Sentence("It is on.".to_owned()), Seen::Done]
        );
        Ok(())
    }

    /// AC-7.4-3.
    #[tokio::test(start_paused = true)]
    async fn ac_7_4_3_invalid_arguments_give_a_tool_error() -> anyhow::Result<()> {
        let (seen, outputs) = called(&[r#"{"domain": "light"}"#]).await?;
        assert_eq!(seen, [Seen::Sentence("It is on.".to_owned()), Seen::Done]);
        let output = outputs[0]["output"].as_str().context("no output")?;
        assert!(output.starts_with("error: "), "the output is {output:?}");
        Ok(())
    }

    /// AC-7.4-4.
    #[tokio::test(start_paused = true)]
    async fn ac_7_4_4_call_after_the_limit_gives_limit_reached() -> anyhow::Result<()> {
        let (seen, outputs) = called(&[LIGHT_ON; 6]).await?;
        let calls = seen.iter().filter(|step| matches!(step, Seen::Call(_)));
        assert_eq!(calls.count(), 5);
        assert_eq!(outputs[5]["call_id"], "call_6");
        assert_eq!(outputs[5]["output"], "error: limit reached");
        Ok(())
    }

    /// Valid `get_states` arguments.
    const GARAGE: &str = r#"{"area": "Garage"}"#;

    /// AC-7.6-1.
    #[tokio::test(start_paused = true)]
    async fn ac_7_6_1_each_answer_request_has_strict_get_states() -> anyhow::Result<()> {
        let (_seen, bodies) = requested(&[("get_states", GARAGE)]).await?;
        assert_eq!(bodies.len(), 2);
        for body in bodies {
            let tools = body["tools"].as_array().context("no tools")?;
            let found = tools.iter().find(|tool| tool["name"] == "get_states");
            assert_eq!(found.context("no get_states")?["strict"], true, "{body}");
        }
        Ok(())
    }

    /// AC-7.6-2.
    #[tokio::test(start_paused = true)]
    async fn ac_7_6_2_get_states_gives_states_step_then_final_text() -> anyhow::Result<()> {
        let (seen, outputs) = tool_called(&[("get_states", GARAGE)]).await?;
        let sentence = Seen::Sentence("It is on.".to_owned());
        assert_eq!(
            seen,
            [Seen::States("Garage".to_owned()), sentence, Seen::Done]
        );
        assert_eq!(outputs[0]["output"], r#"{"state":"on"}"#);
        Ok(())
    }

    /// Valid arguments of the test plugin.
    const TODAY: &str = r#"{"when": "today"}"#;

    /// AC-17.2-1.
    #[tokio::test(start_paused = true)]
    async fn ac_17_2_1_each_answer_request_has_the_strict_plugin_tool() -> anyhow::Result<()> {
        use crate::ports::Plugin;
        let (_seen, bodies) = requested(&[(PLUGIN, TODAY)]).await?;
        assert_eq!(bodies.len(), 2);
        let wanted = FakePlugin::new(PLUGIN).tool();
        for body in bodies {
            let tools = body["tools"].as_array().context("no tools")?;
            let found = tools.iter().find(|tool| tool["name"] == PLUGIN);
            let found = found.context("no plugin tool")?;
            assert_eq!(found["type"], "function", "{body}");
            assert_eq!(found["description"], wanted.description.as_str(), "{body}");
            assert_eq!(found["parameters"], wanted.parameters, "{body}");
            assert_eq!(found["strict"], true, "{body}");
        }
        Ok(())
    }

    /// AC-17.2-2.
    #[tokio::test(start_paused = true)]
    async fn ac_17_2_2_plugin_call_gives_plugin_step_then_final_text() -> anyhow::Result<()> {
        let (seen, outputs) = tool_called(&[(PLUGIN, TODAY)]).await?;
        let call = PluginCall {
            plugin: PLUGIN.to_owned(),
            arguments: serde_json::from_str(TODAY)?,
        };
        let sentence = Seen::Sentence("It is on.".to_owned());
        assert_eq!(seen, [Seen::Plugin(call), sentence, Seen::Done]);
        assert_eq!(outputs[0]["output"], r#"{"state":"on"}"#);
        Ok(())
    }

    /// AC-17.2-3.
    #[tokio::test(start_paused = true)]
    async fn ac_17_2_3_plugin_calls_count_toward_the_limit() -> anyhow::Result<()> {
        let mut calls = vec![(PLUGIN, TODAY); 5];
        calls.push(("call_service", LIGHT_ON));
        let (seen, outputs) = tool_called(&calls).await?;
        let plugins = seen.iter().filter(|step| matches!(step, Seen::Plugin(_)));
        assert_eq!(plugins.count(), 5);
        let calls = seen.iter().filter(|step| matches!(step, Seen::Call(_)));
        assert_eq!(calls.count(), 0, "{seen:?}");
        assert_eq!(outputs[5]["call_id"], "call_6");
        assert_eq!(outputs[5]["output"], "error: limit reached");
        Ok(())
    }

    /// AC-10.6b-1.
    #[tokio::test(start_paused = true)]
    async fn ac_10_6b_1_ask_user_call_gives_ask() -> anyhow::Result<()> {
        let arguments = r#"{"question": "How many people?"}"#;
        let (seen, bodies) = requested(&[("ask_user", arguments)]).await?;
        let ask = Seen::Ask {
            question: "How many people?".to_owned(),
            response_id: "resp_1".to_owned(),
            call_id: "call_1".to_owned(),
        };
        assert_eq!(seen, [ask]);
        assert_eq!(bodies.len(), 1);
        Ok(())
    }

    /// AC-10.6b-2.
    #[tokio::test(start_paused = true)]
    async fn ac_10_6b_2_answer_is_the_output_of_the_ask_user_call() -> anyhow::Result<()> {
        let (server, reasoner) = serve(spoken(TEXT, &["Done."])).await?;
        let answers = Some(AskCall {
            response_id: "resp_0".to_owned(),
            call_id: "call_0".to_owned(),
        });
        let text = "four".to_owned();
        let answer = Question {
            text,
            answers,
            ..question(Some("kitchen"))
        };
        let _steps: Vec<anyhow::Result<Step>> = reasoner.answer(&answer).collect().await;
        let requests = server.received_requests().await.context("no requests")?;
        let body: Value = requests[0].body_json()?;
        assert_eq!(body["previous_response_id"], "resp_0");
        let output = json!({"type": "function_call_output", "call_id": "call_0", "output": "four"});
        assert_eq!(body["input"], json!([output]));
        assert_eq!(body["parallel_tool_calls"], false);
        Ok(())
    }

    /// The instructions of the answer request when the speaker has the form of address
    /// `address`.
    async fn sent_instructions(address: Option<&str>) -> anyhow::Result<Value> {
        let (server, reasoner) = serve(spoken(TEXT, &["Done."])).await?;
        let question = Question {
            address: address.map(str::to_owned),
            ..question(Some("kitchen"))
        };
        let _steps: Vec<anyhow::Result<Step>> = reasoner.answer(&question).collect().await;
        let requests = server.received_requests().await.context("no requests")?;
        let body: Value = requests[0].body_json()?;
        Ok(body["instructions"].clone())
    }

    /// AC-15.9b-5.
    #[tokio::test(start_paused = true)]
    async fn ac_15_9b_5_instructions_address_the_speaker() -> anyhow::Result<()> {
        let addressed = format!("{}\nAddress the user as Lady Lang.", system_prompt());
        assert_eq!(sent_instructions(Some("Lady Lang")).await?, addressed);
        for address in [None, Some("")] {
            assert_eq!(
                sent_instructions(address).await?,
                system_prompt(),
                "{address:?}"
            );
        }
        Ok(())
    }

    /// An answer within `warm_idle_s` of the next `warm` counts as the last request.
    #[tokio::test(start_paused = true)]
    async fn answer_records_the_last_request() -> anyhow::Result<()> {
        let (server, reasoner) = mock("completed").await?;
        reasoner.warm().await?;
        tokio::time::advance(Duration::from_secs(59)).await;
        let _steps: Vec<anyhow::Result<Step>> = reasoner.answer(&question(None)).collect().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        reasoner.warm().await?;
        assert_eq!(requests(&server).await?, 2);
        Ok(())
    }

    /// A `generate` within `warm_idle_s` of the next `warm` counts as the last request.
    #[tokio::test(start_paused = true)]
    async fn generate_records_the_last_request() -> anyhow::Result<()> {
        let (server, reasoner) = mock("completed").await?;
        let _generated = reasoner.generate("lights_on", &[], &variables(), 2).await;
        reasoner.warm().await?;
        assert_eq!(requests(&server).await?, 1);
        Ok(())
    }

    /// The event type of a text delta.
    const TEXT: &str = "response.output_text.delta";

    /// A refusal is the answer text.
    #[tokio::test(start_paused = true)]
    async fn refusal_is_spoken() -> anyhow::Result<()> {
        let steps = answered("response.refusal.delta", &["I can't help."]).await?;
        assert_eq!(
            steps,
            [Seen::Sentence("I can't help.".to_owned()), Seen::Done]
        );
        Ok(())
    }

    /// AC-7.3-2.
    #[tokio::test(start_paused = true)]
    async fn ac_7_3_2_rest_is_the_last_sentence_at_the_end() -> anyhow::Result<()> {
        let steps = answered(TEXT, &["Hello there. It", " is"]).await?;
        assert_eq!(steps[1..], [Seen::Sentence("It is".to_owned()), Seen::Done]);
        Ok(())
    }

    /// AC-7.3-4.
    #[tokio::test(start_paused = true)]
    async fn ac_7_3_4_two_sentences_give_sentence_sentence_done() -> anyhow::Result<()> {
        let steps = answered(TEXT, &["Hello there.", " How are", " you?"]).await?;
        assert_eq!(
            steps,
            [
                Seen::Sentence("Hello there.".to_owned()),
                Seen::Sentence("How are you?".to_owned()),
                Seen::Done,
            ]
        );
        Ok(())
    }

    /// The entity lines of `message`.
    fn entity_lines(message: &str) -> Vec<&str> {
        message
            .lines()
            .filter(|line| line.starts_with("- "))
            .collect()
    }

    /// AC-7.2-1.
    #[test]
    fn ac_7_2_1_system_message_is_equal_for_two_areas() {
        let kitchen = (system_prompt(), asked(Some("kitchen")));
        let office = (system_prompt(), asked(Some("office")));
        assert_ne!(kitchen.1, office.1, "the user messages are equal");
        assert_eq!(kitchen.0.as_bytes(), office.0.as_bytes());
    }

    /// AC-7.2-2.
    #[test]
    fn ac_7_2_2_kitchen_user_message_has_only_kitchen_entities() {
        assert_eq!(
            entity_lines(&asked(Some("kitchen"))),
            [
                "- Carson Kitchen (media_player.carson_kitchen): idle",
                "- Carson Kitchen Media Player (media_player.carson_kitchen_media_player): idle",
                "- Thermostat (climate.thermostat): heat",
                "- Thermostat Current Temperature (sensor.thermostat_current_temperature): 63.5",
                "- Thermostat Motion (binary_sensor.thermostat_motion): on",
                "- Overhead Light (light.kitchen): off",
                "- Strawberry Lamp (light.strawberry_lamp): on",
            ]
        );
    }

    /// AC-7.2-3.
    #[test]
    fn ac_7_2_3_no_area_has_no_entities() {
        let message = asked(None);
        assert!(entity_lines(&message).is_empty(), "{message}");
    }

    /// AC-7.2-4.
    #[test]
    fn ac_7_2_4_user_message_has_local_time_and_location() {
        let message = asked(Some("kitchen"));
        assert!(message.contains("Monday 2026-10-26 08:00"), "{message}");
        assert!(message.contains(&house().config.location_name), "{message}");
    }

    /// AC-7.6-5.
    #[test]
    fn ac_7_6_5_user_message_lists_each_area() {
        let message = asked(Some("kitchen"));
        let listed = message.lines().find(|line| line.starts_with("Areas: "));
        for area in house().areas {
            let name = area.name;
            assert!(
                listed.unwrap_or_default().contains(&name),
                "{name} is not in {message}"
            );
        }
    }

    /// The entity lines under "Other entities:" of the user message of `question(area)` with the
    /// unassigned entity `calendar.family`.
    fn other_lines(area: Option<&str>) -> Vec<String> {
        let mut asked = question(area);
        asked.unassigned = vec![EntityState {
            name: "Family".to_owned(),
            entity_id: "calendar.family".to_owned(),
            state: "off".to_owned(),
        }];
        let message = user_message(&asked);
        let lines = message
            .lines()
            .skip_while(|&line| line != "Other entities:");
        let entities = lines.filter(|line| line.starts_with("- "));
        entities.map(str::to_owned).collect()
    }

    /// AC-7.7-1.
    #[test]
    fn ac_7_7_1_user_message_lists_the_calendar_under_other_entities() {
        assert_eq!(
            other_lines(Some("kitchen")),
            ["- Family (calendar.family): off"]
        );
    }

    /// AC-7.7-3.
    #[test]
    fn ac_7_7_3_user_message_without_area_lists_the_calendar() {
        assert_eq!(other_lines(None), ["- Family (calendar.family): off"]);
    }

    /// AC-7.7-5.
    #[test]
    fn ac_7_7_5_call_service_names_the_read_services_and_the_calendar_keys() -> anyhow::Result<()> {
        let Tool::Function(tool) = call_service(&["calendar.get_events".to_owned()]) else {
            anyhow::bail!("call_service is not a function tool");
        };
        let description = tool.description.context("no description")?;
        let wanted = [
            "calendar.get_events",
            "return their data",
            "start_date_time",
            "end_date_time",
            "duration",
        ];
        for wanted in wanted {
            assert!(
                description.contains(wanted),
                "{wanted:?} is not in {description:?}"
            );
        }
        Ok(())
    }

    /// AC-7.2-5.
    #[test]
    fn ac_7_2_5_system_prompt_asks_for_plain_spoken_text() {
        let prompt = system_prompt().to_lowercase();
        for wanted in ["plain text", "speak", "markdown", "lists", "emoji"] {
            assert!(prompt.contains(wanted), "{wanted:?} is not in {prompt:?}");
        }
    }

    /// Asserts that the system prompt has each of `rules`.
    fn assert_rules(rules: &[&str]) {
        let prompt = system_prompt();
        for rule in rules {
            assert!(prompt.contains(rule), "{rule:?} is not in {prompt:?}");
        }
    }

    /// AC-10.6b-6.
    #[test]
    fn ac_10_6b_6_system_prompt_asks_only_with_the_tool() {
        assert_rules(&[
            "Ask the user a question only with the ask_user tool, never in the text.",
            "Do not say again text that you already said in this answer.",
        ]);
    }

    /// AC-10.6b-7.
    #[test]
    fn ac_10_6b_7_system_prompt_claims_only_succeeded_calls() {
        assert_rules(&[
            "Say that an action happened only after its tool call succeeded.",
            "If the request asks for an action that no tool can do, say that you cannot do it.",
            "Answer a question of fact from your own knowledge.",
        ]);
    }

    /// The variables `area` and `person`.
    fn variables() -> BTreeSet<String> {
        BTreeSet::from(["area".to_owned(), "person".to_owned()])
    }

    /// AC-8.2-1.
    #[test]
    fn ac_8_2_1_prompt_has_existing_responses_and_variables() {
        let existing = ["Done.".to_owned(), "The {{ area }} is ready.".to_owned()];
        let prompt = generate_prompt("lights_on", &existing, &variables(), 5);
        for wanted in ["Done.", "The {{ area }} is ready.", "area", "person"] {
            assert!(prompt.contains(wanted), "{wanted:?} is not in {prompt:?}");
        }
    }

    /// A mock `OpenAI` server that replies with `status` and the output text `text`, and a
    /// reasoner on it.
    async fn structured(status: &str, text: &str) -> anyhow::Result<(MockServer, OpenAiReasoner)> {
        let mut body = response(status);
        body["output"] = json!([{
            "type": "message",
            "id": "msg_1",
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "annotations": [], "text": text}],
        }]);
        serve(ResponseTemplate::new(200).set_body_json(body)).await
    }

    /// The result of `generate` when a mock `OpenAI` server replies with `status` and the output
    /// text `text`, and the body of the request.
    async fn generated(
        status: &str,
        text: &str,
    ) -> anyhow::Result<(anyhow::Result<Vec<String>>, Value)> {
        let (server, reasoner) = structured(status, text).await?;
        let result = reasoner.generate("lights_on", &[], &variables(), 2).await;
        let requests = server.received_requests().await.context("no requests")?;
        Ok((result, requests[0].body_json()?))
    }

    /// AC-8.2-2.
    #[tokio::test(start_paused = true)]
    async fn ac_8_2_2_schema_reply_gives_its_responses() -> anyhow::Result<()> {
        let (result, request) = generated("completed", r#"{"responses": ["A", "B"]}"#).await?;
        assert_eq!(result?, ["A", "B"]);
        assert_eq!(request["max_output_tokens"], 8000);
        assert_eq!(request["text"]["format"]["type"], "json_schema");
        Ok(())
    }

    /// AC-8.2-3.
    #[tokio::test(start_paused = true)]
    async fn ac_8_2_3_reply_off_the_schema_is_an_error() -> anyhow::Result<()> {
        let replies = [
            ("completed", r#"{"responses": "A"}"#),
            ("completed", r#"[["A", "B"]]"#),
            ("incomplete", r#"{"responses": ["A", "B"]}"#),
        ];
        for (status, text) in replies {
            let (result, _request) = generated(status, text).await?;
            assert!(
                result.is_err(),
                "the result of {status} {text} is {result:?}"
            );
        }
        Ok(())
    }

    /// `seeds` as the examples of `lights_on`, by intent name.
    fn lights_on(seeds: Vec<String>) -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([("lights_on".to_owned(), seeds)])
    }

    /// The slots of `lights_on`.
    fn area() -> BTreeSet<String> {
        BTreeSet::from(["area".to_owned()])
    }

    /// The seed examples of `lights_on` in `intents.toml`.
    fn seeds() -> anyhow::Result<Vec<String>> {
        let catalog: Catalog = toml::from_str(include_str!("../../intents.toml"))?;
        let intents = catalog.intents.into_iter();
        let mut lights_on = intents.filter(|intent| intent.name == "lights_on");
        Ok(lights_on.next().context("no lights_on")?.examples)
    }

    /// AC-13.5-1.
    #[test]
    fn ac_13_5_1_prompt_has_seeds_and_slot_names() -> anyhow::Result<()> {
        let seeds = seeds()?;
        let prompt = paraphrase_prompt("lights_on", &lights_on(seeds.clone()), &area(), 50);
        let wanted = seeds.iter().map(String::as_str).chain(["area", "50"]);
        for wanted in wanted {
            assert!(prompt.contains(wanted), "{wanted:?} is not in {prompt:?}");
        }
        Ok(())
    }

    /// AC-13.5-2.
    #[tokio::test(start_paused = true)]
    async fn ac_13_5_2_schema_reply_gives_its_examples() -> anyhow::Result<()> {
        let text = r#"{"examples": ["turn the [den](area) lights on"]}"#;
        let (_server, reasoner) = structured("completed", text).await?;
        let seeds = lights_on(seeds()?);
        let examples = reasoner.paraphrase("lights_on", &seeds, &area(), 2).await?;
        assert_eq!(examples, ["turn the [den](area) lights on"]);
        Ok(())
    }

    /// AC-13.5-6.
    #[test]
    fn ac_13_5_6_prompt_has_no_held_out_seed() -> anyhow::Result<()> {
        let seeds = seeds()?;
        let unheld = intent::unheld(&seeds, 0.5);
        assert!(
            unheld.len() < seeds.len(),
            "no seed of {seeds:?} is held out"
        );
        let prompt = paraphrase_prompt("lights_on", &lights_on(unheld), &area(), 50);
        for seed in &seeds {
            let example = intent::parse_example(seed).expect("seed markup is valid");
            let held = training::held_out(&example.text, 0.5);
            assert_eq!(
                prompt.contains(seed.as_str()),
                !held,
                "{seed:?} in {prompt:?}"
            );
        }
        Ok(())
    }

    /// The `unknown` prompt has each intent name and its examples.
    #[test]
    fn unknown_prompt_has_intent_names_and_examples() -> anyhow::Result<()> {
        let mut seeds = lights_on(seeds()?);
        seeds.insert("fan_on".to_owned(), vec!["turn on the fan".to_owned()]);
        let prompt = paraphrase_prompt("unknown", &seeds, &BTreeSet::new(), 300);
        for wanted in ["lights_on", "fan_on", "turn on the fan", "match none"] {
            assert!(prompt.contains(wanted), "{wanted:?} is not in {prompt:?}");
        }
        Ok(())
    }

    /// A valid `command` proposal of the structured output.
    const PROPOSAL: &str = r#"{"name": "movie_mode", "kind": "command", "service": "scene.turn_on",
        "examples": ["start movie mode"], "responses": ["Enjoy."], "plugin": null, "needs": null,
        "target": "entity", "select": [{"domain": "scene", "name": "movie", "device_class": null}],
        "data": [{"key": "transition", "value": "2"}], "question": null, "fresh_min": null}"#;

    /// The result of `propose` when a mock `OpenAI` server replies with the output text `text`,
    /// and the body of the request.
    async fn proposed(text: &str) -> anyhow::Result<(anyhow::Result<LearnedIntent>, Value)> {
        let (server, reasoner) = structured("completed", text).await?;
        let result = reasoner.propose(&["movie time".to_owned()], &[], &[]).await;
        let requests = server.received_requests().await.context("no requests")?;
        Ok((result, requests[0].body_json()?))
    }

    /// AC-14.4-1.
    #[tokio::test(start_paused = true)]
    async fn ac_14_4_1_valid_proposal_is_returned() -> anyhow::Result<()> {
        let (result, request) = proposed(PROPOSAL).await?;
        let expected = LearnedIntent {
            name: "movie_mode".to_owned(),
            centroid: Vec::new(),
            service: Some("scene.turn_on".to_owned()),
            kind: LearnedKind::Command,
            examples: vec!["start movie mode".to_owned()],
            responses: vec!["Enjoy.".to_owned()],
            plugin: None,
            target: Some(Target::Entity),
            entity: None,
            select: vec![Filter {
                domain: "scene".to_owned(),
                name: Some("movie".to_owned()),
                device_class: None,
            }],
            data: BTreeMap::from([("transition".to_owned(), "2".to_owned())]),
            question: None,
            fresh_min: None,
            needs: None,
            status: LearnedStatus::None,
            texts: Vec::new(),
            request_file: None,
            activated: None,
        };
        assert_eq!(result?, expected);
        assert_eq!(request["max_output_tokens"], 8000);
        assert_eq!(request["text"]["format"]["name"], "proposal");
        Ok(())
    }

    /// AC-14.4-2.
    #[test]
    fn ac_14_4_2_prompt_has_texts_intents_tools_and_rule() {
        use crate::ports::Plugin;
        let texts = ["traffic to work".to_owned(), "commute time".to_owned()];
        let intents = ["lights_on".to_owned(), "weather".to_owned()];
        let tools = [FakePlugin::new(PLUGIN).tool()];
        let prompt = propose_prompt(&texts, &intents, &tools, 10);
        let wanted = texts.iter().chain(&intents).map(String::as_str);
        let wanted = wanted.chain([PLUGIN, &tools[0].description, NEW_PLUGIN_RULE, "10"]);
        for wanted in wanted {
            assert!(prompt.contains(wanted), "{wanted:?} is not in {prompt:?}");
        }
    }

    /// AC-14.4-3.
    #[tokio::test(start_paused = true)]
    async fn ac_14_4_3_reply_off_the_schema_is_an_error() -> anyhow::Result<()> {
        let replies = [
            PROPOSAL.replace("\"command\"", "\"dance\""),
            PROPOSAL.replace("\"name\": \"movie_mode\", ", ""),
            PROPOSAL.replace("[{\"key\": \"transition\", \"value\": \"2\"}]", "{}"),
            PROPOSAL.replace("\"needs\": null", "\"needs\": null, \"colour\": 1"),
            PROPOSAL.replace("\"question\": null, ", ""),
            PROPOSAL.replace(", \"device_class\": null", ""),
            PROPOSAL.replace("\"data\": [", "\"data\": [[\"transition\", \"2\"], "),
            PROPOSAL.replace("\"select\": [", "\"select\": [[\"x\", null, null], "),
            PROPOSAL.replace("\"command\"", "{\"command\": null}"),
            PROPOSAL.replace("\"target\": \"entity\"", "\"target\": {\"entity\": null}"),
        ];
        for text in replies {
            let (result, _request) = proposed(&text).await?;
            assert!(result.is_err(), "the result of {text} is {result:?}");
        }
        Ok(())
    }

    /// An embeddings response with two vectors.
    const EMBEDDINGS: &str = r#"{"object": "list", "model": "text-embedding-3-small", "data": [
        {"object": "embedding", "index": 0, "embedding": [0.5]}, {"object": "embedding",
        "index": 1, "embedding": [0.5]}], "usage": {"prompt_tokens": 4, "total_tokens": 4}}"#;

    /// AC-14.4-4.
    #[tokio::test(start_paused = true)]
    async fn ac_14_4_4_embed_sends_one_request_and_gives_two_vectors() -> anyhow::Result<()> {
        let (server, reasoner) = mock("completed").await?;
        Mock::given(matchers::method("POST"))
            .and(matchers::path("/embeddings"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(EMBEDDINGS, "application/json"))
            .mount(&server)
            .await;
        let vectors = reasoner.embed(&["a".to_owned(), "b".to_owned()]).await?;
        assert_eq!(vectors, [[0.5], [0.5]]);
        let requests = server.received_requests().await.context("no requests")?;
        assert_eq!(requests.len(), 1);
        let request: Value = requests[0].body_json()?;
        assert_eq!(request["model"], "text-embedding-3-small");
        Ok(())
    }

    /// The `OpenAI` check with the key `key` of a mock server that answers `status`.
    async fn checked(status: u16) -> Result<(), CheckFailure> {
        let server = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .and(matchers::path("/v1/models"))
            .and(matchers::header("Authorization", "Bearer key"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        check(&server.uri(), "key").await
    }

    /// AC-27.4-2. The clock runs, because a paused clock ends `CHECK_TIMEOUT` while the check
    /// waits for the socket.
    #[tokio::test]
    async fn ac_27_4_2_openai_check_gives_ok_refused_and_unreachable() -> anyhow::Result<()> {
        assert_eq!(checked(200).await, Ok(()));
        assert_eq!(checked(401).await, Err(CheckFailure::Refused));
        let closed = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let unreachable = check(&format!("http://{closed}"), "key").await;
        assert_eq!(unreachable, Err(CheckFailure::Unreachable));
        Ok(())
    }
}
