//! Authenticated, conversation-bound operations used by native CLI extensions.
use crate::actions::{
    ContentAction, PatchRequest, PublishRequest, ReorderRequest, validate_records,
};
use crate::adapters::{AgentAdapter, NativeEvent, claude::ClaudeAdapter};
use crate::applink::{AppLink, LinkConfig};
use crate::model::{
    AgentKind, DeliveryMode, DeliveryOutcome, Document, Id, Intent, MAX_PAYLOAD_BYTES,
};
use crate::session::{LiveBinding, read_binding, verify_binding, write_binding};
use crate::store::Store;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub const PROTOCOL_VERSION: u16 = 1;
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(200);
const BINDING_VERIFY_RETRIES: u32 = 5;
const RESPONSE_LIMIT: usize = 4 * MAX_PAYLOAD_BYTES;
const LIST_LIMIT: usize = 100;
const QUESTION_PREVIEW_CHARS: usize = 512;
const HEADER_LIMIT: usize = 16 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_millis(200);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_LIFECYCLE_REASON_BYTES: usize = 64;
const LIFECYCLE_IS_NATIVE: &str = "lifecycle events are native for this agent";
const DISCONNECTED: &str = "bridge disconnected";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeCall {
    pub version: u16,
    pub generation: u64,
    pub thread_id: String,
    pub operation: Operation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Operation {
    Publish(PublishRequest),
    /// Changes only the given fields of existing elements; a publish resends whole records.
    Patch(PatchRequest),
    /// Moves elements within the positions they hold; nothing else of the document changes.
    Reorder(ReorderRequest),
    Inspect(InspectParams),
    Action(ActionParams),
    Questions(QuestionParams),
    /// Records the agent's explanation on an explain request; an ordinary ask is refused.
    Answer(AnswerParams),
    /// Shared questions not yet placed in the CLI prompt box, each with its `intent`: the mod
    /// submits an explain request and fills the prompt box with an ordinary ask. The native
    /// mod polls this every second, so it only reads.
    Pending(PendingParams),
    /// The link to the desktop app, for the mod's `/prism` command; read-only like `pending`.
    Status(StatusParams),
    Lifecycle(LifecycleEvent),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingParams {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusParams {}

const PENDING_LIMIT: usize = 16;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerParams {
    pub request_id: Id,
    pub text: String,
}

/// The read options `outline`, `only` and `ids` are valid only with `document_id` (see
/// `document_view`). Each is left out when not given, so a call without them keeps its wire
/// form and an older bridge still accepts it.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectParams {
    pub document_id: Option<Id>,
    pub cursor: Option<Id>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<InspectOnly>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<Id>>,
}

/// The one collection an inspect call with `only` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectOnly {
    Groups,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionParams {
    pub document_id: Id,
    pub expected_revision: u64,
    pub action: ContentAction,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionParams {
    pub request_id: Option<Id>,
    pub cursor: Option<Id>,
}

/// Native lifecycle observations reported by a CLI extension that has no server to poll.
#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum LifecycleEvent {
    SessionEnd {
        reason: String,
    },
    /// The mod placed a shared question in the CLI prompt box, where the user sends it: the
    /// question becomes `submitted`.
    PromptFilled {
        request_id: Id,
    },
    /// The mod submitted an explain request as a prompt of its own: the question becomes
    /// `queued`, as the prompt may wait behind a turn and its start is not confirmed.
    PromptSubmitted {
        request_id: Id,
    },
}

pub fn socket_path(binding_path: &Path) -> Result<PathBuf> {
    Ok(crate::session::socket_directory(binding_path)?.join("bridge.sock"))
}

pub fn store_path(binding: &LiveBinding) -> PathBuf {
    binding.project.join(".prism/state.db")
}

pub fn wait_for_binding(path: &Path) -> Result<LiveBinding> {
    let deadline = Instant::now() + IO_TIMEOUT;
    loop {
        match read_binding(path) {
            Ok(binding) => return Ok(binding),
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => {
                return Err(error).context(
                    "no verified Prism binding; call a Prism tool from the conversation to attach it",
                );
            }
        }
    }
}

/// Authentication precedes identity changes: an invalid credential cannot retire a binding.
pub fn authorize(binding: &mut LiveBinding, token: &str, call: &BridgeCall) -> Result<()> {
    ensure!(
        !binding.retired,
        "binding retired; explicitly resume the conversation"
    );
    authenticate(binding, token)?;
    ensure!(
        call.version == PROTOCOL_VERSION,
        "unsupported bridge protocol version"
    );
    ensure!(
        call.generation == binding.generation,
        "stale binding generation"
    );
    let thread = Id::parse_str(&call.thread_id).context("native thread ID is invalid")?;
    ensure!(
        !thread.is_nil() && thread.to_string() == call.thread_id,
        "native thread ID must be canonical"
    );
    binding.bind_conversation(&call.thread_id)?;
    Ok(())
}

fn authenticate(binding: &LiveBinding, token: &str) -> Result<()> {
    let difference = binding
        .token
        .as_bytes()
        .iter()
        .zip(token.as_bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    ensure!(
        !binding.retired && binding.token.len() == 64 && token.len() == 64 && difference == 0,
        "invalid or retired binding credential"
    );
    Ok(())
}

/// Only explicit public content and shared questions are exposed; never private view state.
pub fn apply_operation(
    store: &mut Store,
    binding: &LiveBinding,
    operation: Operation,
) -> Result<Value> {
    let workspace = store.workspace(&binding.workspace_key()?)?;
    match operation {
        Operation::Publish(request) => Ok(serde_json::to_value(
            store.publish(workspace.id, &request)?,
        )?),
        Operation::Patch(request) => {
            Ok(serde_json::to_value(store.patch(workspace.id, &request)?)?)
        }
        Operation::Reorder(request) => Ok(serde_json::to_value(
            store.reorder(workspace.id, &request)?,
        )?),
        Operation::Inspect(InspectParams {
            document_id: Some(id),
            cursor: None,
            outline: false,
            only: None,
            ids: None,
        }) => {
            let mut document = serde_json::to_value(store.document(workspace.id, id)?)?;
            document["closed"] = json!(store.is_closed(workspace.id, id)?);
            Ok(document)
        }
        Operation::Inspect(InspectParams {
            document_id: Some(id),
            cursor: None,
            outline,
            only,
            ids,
        }) => {
            let document = store.document(workspace.id, id)?;
            let closed = store.is_closed(workspace.id, id)?;
            document_view(&document, closed, outline, only, ids.as_deref())
        }
        Operation::Inspect(InspectParams {
            document_id: None,
            cursor,
            outline: false,
            only: None,
            ids: None,
        }) => {
            let documents = store.documents(workspace.id)?;
            let closed = store.closed_documents(workspace.id)?;
            let total = documents.len();
            let mut page = documents
                .into_iter()
                .filter(|document| cursor.is_none_or(|cursor| document.id > cursor))
                .take(LIST_LIMIT + 1)
                .collect::<Vec<_>>();
            let next_cursor = if page.len() > LIST_LIMIT {
                page.pop();
                page.last().map(|document| document.id)
            } else {
                None
            };
            Ok(
                json!({"documents":page.into_iter().map(|d| json!({"id":d.id,"title":d.title,"revision":d.revision,"closed":closed.contains(&d.id),"bookmarks":d.bookmarks.len()})).collect::<Vec<_>>(), "total": total, "next_cursor":next_cursor}),
            )
        }
        Operation::Action(params) => Ok(serde_json::to_value(store.apply(
            workspace.id,
            params.document_id,
            params.expected_revision,
            &params.action,
        )?)?),
        Operation::Questions(QuestionParams {
            request_id: Some(id),
            cursor: None,
        }) => {
            let question = store.question(workspace.id, id)?;
            ensure!(
                question.mode == DeliveryMode::Share,
                "question was not explicitly shared for CLI retrieval"
            );
            Ok(serde_json::to_value(question)?)
        }
        Operation::Questions(QuestionParams {
            request_id: None,
            cursor,
        }) => {
            let questions = store.shared_questions(workspace.id)?;
            let total = questions.len();
            let mut page = questions
                .into_iter()
                .filter(|question| cursor.is_none_or(|cursor| question.request_id > cursor))
                .take(LIST_LIMIT + 1)
                .collect::<Vec<_>>();
            let mut next_cursor = if page.len() > LIST_LIMIT {
                page.pop();
                page.last().map(|question| question.request_id)
            } else {
                None
            };
            let mut summaries = Vec::new();
            let mut encoded_bytes = HEADER_LIMIT;
            let mut last_id = None;
            for question in page {
                let preview: String = question.text.chars().take(QUESTION_PREVIEW_CHARS).collect();
                let summary = json!({"request_id":question.request_id,"document_id":question.snapshot.selection.document_id,"revision":question.snapshot.selection.revision,"text_truncated":preview.len() < question.text.len(),"text":preview,"outcome":question.outcome,"intent":question.intent});
                let summary_bytes = serde_json::to_vec(&summary)?.len() + 1;
                if encoded_bytes + summary_bytes > RESPONSE_LIMIT {
                    ensure!(
                        last_id.is_some(),
                        "question summary exceeds response limit; retrieve the question by ID"
                    );
                    next_cursor = last_id;
                    break;
                }
                encoded_bytes += summary_bytes;
                last_id = Some(question.request_id);
                summaries.push(summary);
            }
            Ok(json!({"questions":summaries, "total":total, "next_cursor":next_cursor}))
        }
        Operation::Inspect(InspectParams {
            document_id: None, ..
        }) => {
            bail!("outline, only and ids are only valid with document_id")
        }
        Operation::Inspect(_) | Operation::Questions(_) => {
            bail!("cursor is only valid when listing summaries")
        }
        Operation::Pending(_) => {
            let questions = store
                .shared_questions(workspace.id)?
                .into_iter()
                .filter(|question| question.outcome == DeliveryOutcome::Pending)
                .take(PENDING_LIMIT)
                .map(|question| json!({"request_id":question.request_id,"text":question.text,"intent":question.intent}))
                .collect::<Vec<_>>();
            Ok(json!({"questions":questions}))
        }
        Operation::Answer(params) => {
            let question = store.question(workspace.id, params.request_id)?;
            ensure!(
                question.mode == DeliveryMode::Share,
                "question was not explicitly shared for CLI retrieval"
            );
            // Only explanations are recorded; the answer to an ordinary ask stays in the chat.
            ensure!(
                question.intent == Some(Intent::Explain),
                "only explain requests record an answer; answer this question in the conversation"
            );
            Ok(serde_json::to_value(store.answer_question(
                workspace.id,
                params.request_id,
                &params.text,
            )?)?)
        }
        Operation::Status(_) => bail!("the app link status is not a content operation"),
        Operation::Lifecycle(_) => bail!("lifecycle events are not content operations"),
    }
}

/// What an inspect call with read options returns of `document`: always its `id`, `title`,
/// `revision` and `closed` flag, never its `lanes` or `bookmarks`, and of the collections
/// `only` leaves the records `ids` names. With `outline` a record is reduced to its `id`,
/// `title` (a relationship's `label`), `order` (its position from `Document::positions`) and
/// `archived` flag, and each collection is an array in list order instead of a map by ID.
fn document_view(
    document: &Document,
    closed: bool,
    outline: bool,
    only: Option<InspectOnly>,
    ids: Option<&[Id]>,
) -> Result<Value> {
    if let Some(ids) = ids {
        validate_records(document, ids)?;
    }
    let ids: Option<BTreeSet<&Id>> = ids.map(|ids| ids.iter().collect());
    let listed = |id: &Id| ids.as_ref().is_none_or(|ids| ids.contains(id));

    let elements = document.elements.iter().filter(|(id, _)| listed(id));
    let relationships = document.relationships.iter().filter(|(id, _)| listed(id));
    let groups = document.groups.iter().filter(|(id, _)| listed(id));
    let (elements, relationships, groups) = if outline {
        let positions = document.positions();
        let entry = |id: Id, text_key: &str, text: &str, archived: bool| {
            let order = positions[&id];
            let entry = json!({"id": id, text_key: text, "order": order, "archived": archived});
            (order, id, entry)
        };
        (
            in_list_order(elements.map(|(_, e)| entry(e.id, "title", &e.title, e.archived))),
            in_list_order(relationships.map(|(_, r)| entry(r.id, "label", &r.label, r.archived))),
            in_list_order(groups.map(|(_, g)| entry(g.id, "title", &g.title, g.archived))),
        )
    } else {
        (by_id(elements)?, by_id(relationships)?, by_id(groups)?)
    };

    let mut view = json!({"id": document.id, "title": document.title, "revision": document.revision, "closed": closed, "groups": groups});
    if only.is_none() {
        view["elements"] = elements;
        view["relationships"] = relationships;
    }
    Ok(view)
}

/// Outline entries as a JSON array in list order: by position, then by ID.
fn in_list_order(entries: impl Iterator<Item = (u64, Id, Value)>) -> Value {
    let mut entries: Vec<_> = entries.collect();
    entries.sort_by_key(|(position, id, _)| (*position, *id));
    entries.into_iter().map(|(.., entry)| entry).collect()
}

/// Whole records as a JSON object keyed by ID, as an inspect call without read options has them.
fn by_id<'a, T: Serialize + 'a>(records: impl Iterator<Item = (&'a Id, &'a T)>) -> Result<Value> {
    Ok(serde_json::to_value(records.collect::<BTreeMap<_, _>>())?)
}

pub struct BridgeClient {
    binding_path: PathBuf,
    client: reqwest::blocking::Client,
}

impl BridgeClient {
    pub fn new(binding_path: &Path) -> Result<Self> {
        wait_for_binding(binding_path)?;
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .unix_socket(socket_path(binding_path)?)
            .timeout(IO_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            binding_path: binding_path.to_owned(),
            client,
        })
    }

    pub fn call(&self, thread_id: &str, operation: Operation) -> Result<Value> {
        let binding = read_binding(&self.binding_path)?;
        ensure!(
            !binding.retired,
            "binding retired; explicitly resume the conversation"
        );
        let call = BridgeCall {
            version: PROTOCOL_VERSION,
            generation: binding.generation,
            thread_id: thread_id.to_owned(),
            operation,
        };
        let body = serde_json::to_vec(&call)?;
        ensure!(
            body.len() <= MAX_PAYLOAD_BYTES,
            "request exceeds payload limit"
        );
        let response = self
            .client
            .post("http://localhost/call")
            .bearer_auth(&binding.token)
            .header("Content-Type", "application/json")
            .body(body)
            .send()?;
        let status = response.status();
        let mut bytes = Vec::new();
        response
            .take(RESPONSE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= RESPONSE_LIMIT,
            "bridge response exceeds limit"
        );
        let value: Value = serde_json::from_slice(&bytes)?;
        if !status.is_success() {
            bail!(
                "{}",
                value
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("bridge request failed")
            );
        }
        Ok(value)
    }
}

struct Service {
    binding_path: PathBuf,
    store: Store,
    /// Claude's session observer; Codex lifecycle is the lifetime of its MCP process.
    observer: Option<ClaudeAdapter>,
    /// The native reason for retirement, kept even when the CLI exits before the next poll.
    native_retirement: Option<String>,
    /// `None` when the link thread could not start; `status` then reports no app link.
    link: Option<AppLink>,
}

impl Service {
    fn handle(&mut self, token: &str, call: BridgeCall) -> Result<Value> {
        let mut binding = read_binding(&self.binding_path)?;
        // The MCP precheck can race the first caller that binds this serialized service.
        if binding.agent == AgentKind::Codex {
            authenticate(&binding, token)?;
            ensure!(
                binding
                    .conversation
                    .as_deref()
                    .is_none_or(|thread| thread == call.thread_id),
                "Only the bound Codex thread may use this Prism binding"
            );
        }
        let previous_generation = binding.generation;
        let previous_workspace = binding.workspace_key().ok();
        if let Err(error) = authorize(&mut binding, token, &call) {
            if binding.retired {
                write_binding(&self.binding_path, &binding)?;
                if let Some(key) = previous_workspace {
                    let workspace = self.store.workspace(&key)?;
                    self.store.invalidate_generation(
                        workspace.id,
                        previous_generation,
                        "native conversation changed",
                    )?;
                }
            }
            return Err(error);
        }
        // Lifecycle reports are Claude-only; refuse before any binding state is persisted.
        if matches!(call.operation, Operation::Lifecycle(_)) {
            ensure!(binding.agent == AgentKind::Claude, LIFECYCLE_IS_NATIVE);
        }
        if matches!(call.operation, Operation::Pending(_)) {
            // The mod polls every second: answer from the store without the CLI process
            // check or the binding rewrite that the tools bring along.
            let data = apply_operation(&mut self.store, &binding, call.operation)?;
            return Ok(json!({"data":data}));
        }
        if matches!(call.operation, Operation::Status(_)) {
            let app = self.link.as_ref().map(AppLink::status);
            return Ok(json!({"data":{"app":app}}));
        }
        verify_binding(&binding)?;
        write_binding(&self.binding_path, &binding)?;
        binding = read_binding(&self.binding_path)?;
        authorize(&mut binding, token, &call)?;
        if let Operation::Lifecycle(LifecycleEvent::PromptFilled { request_id }) = &call.operation {
            let workspace = self.store.workspace(&binding.workspace_key()?)?;
            self.store.update_delivery(
                workspace.id,
                *request_id,
                binding.generation,
                &DeliveryOutcome::Pending,
                DeliveryOutcome::Submitted,
            )?;
            return Ok(json!({"data":{"filled":true}}));
        }
        if let Operation::Lifecycle(LifecycleEvent::PromptSubmitted { request_id }) =
            &call.operation
        {
            let workspace = self.store.workspace(&binding.workspace_key()?)?;
            self.store
                .submit_as_prompt(workspace.id, *request_id, binding.generation)?;
            return Ok(json!({"data":{"submitted":true}}));
        }
        if let Operation::Lifecycle(event) = &call.operation {
            // The bridge loop retires the binding once the observer reports the event.
            self.observe_lifecycle(event)?;
            return Ok(json!({"data":{"retiring":true}}));
        }
        // The tools bookmark whole items; a quote is text the user selected in the app.
        if let Operation::Action(ActionParams {
            action: ContentAction::Bookmark { quote: Some(_), .. },
            ..
        }) = &call.operation
        {
            bail!("the tool bookmarks whole items; bookmarks of selected text are made in the app");
        }
        let data = apply_operation(&mut self.store, &binding, call.operation)?;
        Ok(json!({"data":data}))
    }

    /// Only Claude reports lifecycle over the bridge; Codex lifecycle is its MCP process lifetime.
    fn observe_lifecycle(&mut self, event: &LifecycleEvent) -> Result<()> {
        let LifecycleEvent::SessionEnd { reason } = event else {
            bail!("only session end is a native lifecycle observation");
        };
        // The reason is rendered and persisted verbatim, so only identifier characters pass.
        ensure!(
            reason.len() <= MAX_LIFECYCLE_REASON_BYTES
                && reason
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_'),
            "lifecycle reason must be a short lowercase identifier"
        );
        // The bridge loop creates the pre-bound Claude observer before it accepts any call.
        let Some(adapter) = &mut self.observer else {
            bail!(LIFECYCLE_IS_NATIVE);
        };
        adapter.observe_session_end(reason);
        self.native_retirement = adapter.retired().map(str::to_owned);
        Ok(())
    }
}

/// Retires the binding and invalidates its generation's in-flight work in the store.
pub(crate) fn retire(path: &Path, store: &mut Store, reason: &str) -> Result<()> {
    let mut binding = read_binding(path)?;
    if binding.retired {
        return Ok(());
    }
    let generation = binding.generation;
    if let Ok(key) = binding.workspace_key() {
        let workspace = store.workspace(&key)?;
        store.invalidate_generation(workspace.id, generation, reason)?;
    }
    binding.retire()?;
    write_binding(path, &binding)?;
    Ok(())
}

fn healthy_binding(path: &Path) -> Result<()> {
    let binding = read_binding(path)?;
    ensure!(!binding.retired, "Binding retired; explicitly resume");
    verify_binding(&binding)?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .unix_socket(socket_path(path)?)
        .timeout(HEALTH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()?;
    let response = client
        .get("http://localhost/health")
        .bearer_auth(&binding.token)
        .send()?;
    ensure!(
        response.status().is_success(),
        "Prism bridge is disconnected"
    );
    let mut bytes = Vec::new();
    response
        .take(HEADER_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= HEADER_LIMIT,
        "invalid bridge health response"
    );
    let response: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        response["binding_id"] == binding.binding_id.to_string()
            && response["generation"] == binding.generation
            && response["version"] == PROTOCOL_VERSION,
        "bridge identity changed"
    );
    Ok(())
}

/// The bridge of this binding answers health checks for its live CLI.
pub fn is_ready(path: &Path) -> bool {
    healthy_binding(path).is_ok()
}

struct DeadlineReader<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "bridge request deadline exceeded")
            })?;
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(bytes)
    }
}

struct DeadlineWriter<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
}

impl DeadlineWriter<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "bridge response deadline exceeded")
            })
    }
}

impl Write for DeadlineWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        crate::io::write_with_deadline(self.stream, bytes, self.deadline)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.flush()
    }
}

struct HttpRequest {
    health: bool,
    token: String,
    body: Vec<u8>,
}

fn read_request(stream: &UnixStream, timeout: Duration) -> Result<HttpRequest> {
    let mut input = BufReader::new(DeadlineReader {
        stream,
        deadline: Instant::now() + timeout.min(HEADER_TIMEOUT),
    });
    let mut header = Vec::new();
    loop {
        let available = HEADER_LIMIT
            .checked_sub(header.len())
            .context("HTTP headers exceed limit")?;
        ensure!(available > 0, "HTTP headers exceed limit");
        let mut line = Vec::new();
        let count = (&mut input)
            .take(available as u64)
            .read_until(b'\n', &mut line)?;
        ensure!(count > 0 && line.ends_with(b"\r\n"), "invalid HTTP header");
        header.extend_from_slice(&line);
        if line == b"\r\n" {
            break;
        }
    }
    let header = std::str::from_utf8(&header)?;
    let mut lines = header.split("\r\n");
    let health = match lines.next() {
        Some("GET /health HTTP/1.1") => true,
        Some("POST /call HTTP/1.1") => false,
        _ => bail!("unsupported endpoint"),
    };
    let mut token = None;
    let mut length = None;
    for line in lines.filter(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':').context("invalid HTTP header")?;
        let value = value.trim();
        ensure!(
            !name.eq_ignore_ascii_case("transfer-encoding"),
            "transfer encoding is unsupported"
        );
        if name.eq_ignore_ascii_case("authorization") {
            ensure!(token.is_none(), "duplicate authorization header");
            token = Some(
                value
                    .strip_prefix("Bearer ")
                    .context("invalid binding credential")?
                    .to_owned(),
            );
        }
        if name.eq_ignore_ascii_case("content-length") {
            ensure!(length.is_none(), "duplicate content length");
            length = Some(value.parse::<usize>()?);
        }
    }
    let length = if health {
        length.unwrap_or(0)
    } else {
        length.context("content length required")?
    };
    ensure!(
        length <= MAX_PAYLOAD_BYTES && (!health || length == 0),
        "request exceeds payload limit"
    );
    let mut body = vec![0; length];
    input.get_mut().deadline = Instant::now() + timeout;
    input.read_exact(&mut body)?;
    Ok(HttpRequest {
        health,
        token: token.context("binding credential missing")?,
        body,
    })
}

fn respond(stream: &UnixStream, result: Result<Value>, timeout: Duration) -> Result<()> {
    let (status, value) = match result {
        Ok(value) => ("200 OK", value),
        Err(error) => ("400 Bad Request", json!({"error":error.to_string()})),
    };
    let mut encoded = serde_json::to_vec(&value)?;
    let status = if encoded.len() > RESPONSE_LIMIT {
        encoded = serde_json::to_vec(
            &json!({"error":"response exceeds limit; request one document or question"}),
        )?;
        "413 Payload Too Large"
    } else {
        status
    };
    let mut output = DeadlineWriter {
        stream,
        deadline: Instant::now() + timeout,
    };
    write!(
        output,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        encoded.len()
    )?;
    output.write_all(&encoded)?;
    Ok(())
}

struct Cleanup {
    socket: PathBuf,
    signals: Vec<signal_hook::SigId>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for signal in self.signals.drain(..) {
            signal_hook::low_level::unregister(signal);
        }
        let _ = fs::remove_file(&self.socket);
    }
}

/// A transient failure to verify the CLI process must not retire a live binding and tear down
/// the session; only consecutive failures count as a lost binding.
pub fn binding_still_live(verified: bool, consecutive_failures: &mut u32) -> bool {
    if verified {
        *consecutive_failures = 0;
        return true;
    }
    *consecutive_failures += 1;
    *consecutive_failures < BINDING_VERIFY_RETRIES
}

/// Returns the native retirement reason once the Claude observer reports that the
/// conversation ended. Codex has no observer: its binding ends with its MCP process.
fn poll_native(
    observer: &mut Option<ClaudeAdapter>,
    binding: &LiveBinding,
) -> Result<Option<String>> {
    if binding.agent != AgentKind::Claude {
        return Ok(None);
    }
    let Some(thread) = &binding.conversation else {
        return Ok(None);
    };
    if observer.is_none() {
        *observer = Some(ClaudeAdapter::new(thread, binding.generation)?);
    }
    let adapter = observer.as_mut().expect("observer initialized");
    for event in adapter.poll_events()? {
        if let NativeEvent::Retired { reason } = event {
            return Ok(Some(reason));
        }
    }
    Ok(None)
}

fn bind_listener(socket: &Path) -> Result<UnixListener> {
    if let Ok(metadata) = fs::symlink_metadata(socket) {
        ensure!(
            metadata.file_type().is_socket()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o7777 == 0o600,
            "invalid existing bridge socket"
        );
        match crate::io::connect_unix(socket) {
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                fs::remove_file(socket)?
            }
            _ => bail!("bridge socket is still live or cannot be verified"),
        }
    }
    Ok(UnixListener::bind(socket)?)
}

pub fn run(binding_path: &Path) -> Result<()> {
    run_with_link(binding_path, LinkConfig::from_env())
}

/// Runs the bridge with its link to the desktop app; see `applink` for how the link behaves
/// while the app is absent.
pub fn run_with_link(binding_path: &Path, link: LinkConfig) -> Result<()> {
    let binding = wait_for_binding(binding_path)?;
    let directory = binding_path.parent().context("binding directory missing")?;
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join("bridge.lock"))?;
    let metadata = lease.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.mode() & 0o7777 == 0o600
            && metadata.uid() == unsafe { libc::geteuid() },
        "invalid bridge lease permissions"
    );
    lease
        .try_lock()
        .context("a bridge already owns this binding")?;
    let socket = socket_path(binding_path)?;
    let mut service = Service {
        binding_path: binding_path.to_owned(),
        store: Store::open(store_path(&binding))?,
        observer: None,
        native_retirement: None,
        link: None,
    };
    let server = bind_listener(&socket)?;
    let mut cleanup = Cleanup {
        socket: socket.clone(),
        signals: Vec::new(),
    };
    // The link is optional: without its thread the bridge serves the tools as before.
    service.link = match AppLink::start(binding_path, link) {
        Ok(link) => Some(link),
        Err(error) => {
            eprintln!("prism: app link unavailable ({error})");
            None
        }
    };
    let result = (|| -> Result<()> {
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        server.set_nonblocking(true)?;
        let stopping = Arc::new(AtomicBool::new(false));
        for signal in [
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
            signal_hook::consts::SIGHUP,
        ] {
            cleanup
                .signals
                .push(signal_hook::flag::register(signal, stopping.clone())?);
        }
        let mut verify_failures = 0;
        while !stopping.load(Ordering::Relaxed) {
            let current = read_binding(binding_path)?;
            if current.retired {
                break;
            }
            let verified = verify_binding(&current).is_ok();
            if !binding_still_live(verified, &mut verify_failures) {
                break;
            }
            if !verified {
                std::thread::sleep(POLL_INTERVAL);
                continue;
            }
            if let Some(reason) = poll_native(&mut service.observer, &current)? {
                service.native_retirement = Some(reason.clone());
                bail!("{reason}");
            }
            let stream = match server.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(POLL_INTERVAL);
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let result = (|| -> Result<Value> {
                let request = read_request(&stream, IO_TIMEOUT)?;
                if request.health {
                    let current = read_binding(binding_path)?;
                    authenticate(&current, &request.token)?;
                    verify_binding(&current)?;
                    return Ok(
                        json!({"version":PROTOCOL_VERSION,"binding_id":current.binding_id,"generation":current.generation}),
                    );
                }
                service.handle(&request.token, serde_json::from_slice(&request.body)?)
            })();
            // A disconnected caller does not invalidate an already committed publication.
            let _ = respond(&stream, result, IO_TIMEOUT);
        }
        Ok(())
    })();
    let retirement = retire(
        binding_path,
        &mut service.store,
        service.native_retirement.as_deref().unwrap_or(DISCONNECTED),
    );
    if let Some(link) = service.link.take() {
        link.close(service.native_retirement.as_deref().unwrap_or(DISCONNECTED));
    }
    drop(server);
    drop(cleanup);
    // The lease is still held: only the bridge that owned this runtime may remove its sockets.
    // The attached CLI belongs to the user and is never signalled.
    let _ = crate::session::remove_socket_directory(binding_path);
    result.and(retirement)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_recovery_does_not_block_on_a_full_listener() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("bridge.sock");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut clients = Vec::new();
        while let Ok(client) = crate::io::connect_unix(&path) {
            clients.push(client);
        }
        let (send, receive) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            send.send(bind_listener(&path).is_err()).unwrap();
        });
        let result = receive.recv_timeout(Duration::from_millis(200));
        let _accepted = listener.accept().unwrap();
        task.join().unwrap();
        assert!(result.unwrap());
    }

    #[test]
    fn bridge_listener_recovers_only_a_refused_socket() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("bridge.sock");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(bind_listener(&path).is_err());
        drop(listener);
        assert!(bind_listener(&path).is_ok());
    }

    #[test]
    fn slow_header_has_a_short_deadline() {
        let (server, _client) = UnixStream::pair().unwrap();
        let started = Instant::now();
        assert!(read_request(&server, Duration::from_millis(500)).is_err());
        assert!(started.elapsed() < Duration::from_millis(400));
    }

    #[test]
    fn incomplete_body_has_a_total_deadline() {
        let (server, mut client) = UnixStream::pair().unwrap();
        client.write_all(b"POST /call HTTP/1.1\r\nAuthorization: Bearer secret\r\nContent-Length: 10\r\n\r\n{").unwrap();
        let start = Instant::now();
        assert!(read_request(&server, Duration::from_millis(30)).is_err());
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn headers_and_body_have_explicit_bounds() {
        for request in [
            format!("POST /call HTTP/1.1\r\nAuthorization: Bearer secret\r\nContent-Length: {}\r\n\r\n", MAX_PAYLOAD_BYTES + 1),
            "POST /call HTTP/1.1\r\nAuthorization: Bearer secret\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n".into(),
            "POST /call HTTP/1.1\r\nAuthorization: Bearer secret\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n".into(),
            format!("GET /health HTTP/1.1\r\nX-Fill: {}\r\n\r\n", "x".repeat(HEADER_LIMIT)),
        ] {
            let (server, mut client) = UnixStream::pair().unwrap();
            client.write_all(request.as_bytes()).unwrap();
            assert!(read_request(&server, Duration::from_secs(1)).is_err());
        }
    }

    #[test]
    fn request_and_response_round_trip_with_content_length() {
        let (server, mut client) = UnixStream::pair().unwrap();
        client.write_all(b"POST /call HTTP/1.1\r\nAuthorization: Bearer secret\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        let request = read_request(&server, Duration::from_secs(1)).unwrap();
        assert!(!request.health);
        assert_eq!(request.token, "secret");
        assert_eq!(request.body, b"{}");
        respond(&server, Ok(json!({"result":"done"})), IO_TIMEOUT).unwrap();
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(response.ends_with("{\"result\":\"done\"}"));
    }

    #[test]
    fn oversized_response_is_explicitly_rejected() {
        let (server, mut client) = UnixStream::pair().unwrap();
        respond(
            &server,
            Ok(json!({"large":"x".repeat(RESPONSE_LIMIT)})),
            IO_TIMEOUT,
        )
        .unwrap();
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 413 Payload Too Large\r\n"));
        assert!(response.len() < HEADER_LIMIT);
    }

    struct Fixture {
        _project: tempfile::TempDir,
        binding: LiveBinding,
        service: Service,
    }

    impl Fixture {
        /// The test process stands in for the attached Codex MCP process.
        fn new() -> Self {
            let project = tempfile::TempDir::new().unwrap();
            let runtime = crate::session::RuntimeDirectory::create(project.path()).unwrap();
            let binding = LiveBinding::new(
                project.path(),
                AgentKind::Codex,
                format!("codex-cli://{}", std::process::id()),
                std::process::id(),
            )
            .unwrap();
            runtime.write_binding(&binding).unwrap();
            let service = Service {
                binding_path: runtime.binding_path(),
                store: Store::open(store_path(&binding)).unwrap(),
                observer: None,
                native_retirement: None,
                link: None,
            };
            Self {
                _project: project,
                binding,
                service,
            }
        }
    }

    #[test]
    fn publication_survives_lost_response_retry() {
        let mut fixture = Fixture::new();
        let thread = Id::new_v4().to_string();
        let request = PublishRequest {
            request_id: Id::new_v4(),
            document_id: None,
            expected_revision: None,
            title: "Committed".into(),
            elements: vec![],
            relationships: vec![],
            groups: vec![],
            lanes: None,
        };
        let call = || BridgeCall {
            version: PROTOCOL_VERSION,
            generation: 1,
            thread_id: thread.clone(),
            operation: Operation::Publish(request.clone()),
        };
        let result = fixture
            .service
            .handle(&fixture.binding.token, call())
            .unwrap();
        assert!(result.get("pane").is_none());
        assert_eq!(result["data"]["revision"], 1);
        assert_eq!(
            fixture
                .service
                .handle(&fixture.binding.token, call())
                .unwrap()["data"],
            result["data"]
        );
        let stored = read_binding(&fixture.service.binding_path).unwrap();
        assert_eq!(stored.conversation, Some(thread));
        let workspace = fixture
            .service
            .store
            .workspace(&stored.workspace_key().unwrap())
            .unwrap();
        assert_eq!(
            fixture.service.store.documents(workspace.id).unwrap().len(),
            1
        );
    }

    #[test]
    fn foreign_codex_thread_preserves_persisted_binding_and_shared_question() {
        use crate::actions::PrepareQuestion;
        use crate::model::{DeliveryOutcome, Selection};
        let mut fixture = Fixture::new();
        let thread = Id::new_v4().to_string();
        fixture.binding.bind_conversation(&thread).unwrap();
        write_binding(&fixture.service.binding_path, &fixture.binding).unwrap();
        let workspace = fixture
            .service
            .store
            .workspace(&fixture.binding.workspace_key().unwrap())
            .unwrap();
        let element = Id::new_v4();
        let document = fixture
            .service
            .store
            .publish(
                workspace.id,
                &PublishRequest {
                    request_id: Id::new_v4(),
                    document_id: None,
                    expected_revision: None,
                    title: "Doc".into(),
                    elements: vec![crate::actions::ElementInput {
                        id: element,
                        title: "Node".into(),
                        body: String::new(),
                        kind: crate::model::ElementKind::Text,
                        source: None,
                    }],
                    relationships: vec![],
                    groups: vec![],
                    lanes: None,
                },
            )
            .unwrap();
        let question = fixture
            .service
            .store
            .prepare_question(
                workspace.id,
                &PrepareQuestion {
                    request_id: Id::new_v4(),
                    generation: 1,
                    selection: Selection {
                        document_id: document.document_id,
                        revision: 1,
                        ids: vec![element],
                    },
                    text: "Explicit question".into(),
                    mode: DeliveryMode::Share,
                    intent: None,
                    quoted: None,
                },
            )
            .unwrap();
        let call = BridgeCall {
            version: PROTOCOL_VERSION,
            generation: 1,
            thread_id: Id::new_v4().to_string(),
            operation: Operation::Inspect(InspectParams {
                document_id: None,
                cursor: None,
                ..Default::default()
            }),
        };
        assert!(
            fixture
                .service
                .handle(&fixture.binding.token, call)
                .is_err()
        );
        assert!(!read_binding(&fixture.service.binding_path).unwrap().retired);
        assert!(matches!(
            fixture
                .service
                .store
                .question(workspace.id, question.request_id)
                .unwrap()
                .outcome,
            DeliveryOutcome::Pending
        ));
    }

    #[test]
    fn prompt_filled_lifecycle_carries_the_request_id() {
        let operation: Operation = serde_json::from_value(json!({
            "method":"lifecycle",
            "params":{"event":"prompt_filled","request_id":"00000000-0000-0000-0000-000000000001"}
        }))
        .unwrap();
        assert!(matches!(
            operation,
            Operation::Lifecycle(LifecycleEvent::PromptFilled { request_id })
                if request_id == crate::model::Id::from_u128(1)
        ));
    }

    #[test]
    fn prompt_submitted_lifecycle_carries_the_request_id() {
        let operation: Operation = serde_json::from_value(json!({
            "method":"lifecycle",
            "params":{"event":"prompt_submitted","request_id":"00000000-0000-0000-0000-000000000001"}
        }))
        .unwrap();
        assert!(matches!(
            operation,
            Operation::Lifecycle(LifecycleEvent::PromptSubmitted { request_id })
                if request_id == crate::model::Id::from_u128(1)
        ));
    }

    #[test]
    fn lifecycle_wire_shape_is_flat_and_denies_unknown_fields() {
        let operation: Operation = serde_json::from_value(
            json!({"method":"lifecycle","params":{"event":"session_end","reason":"clear"}}),
        )
        .unwrap();
        assert!(matches!(
            operation,
            Operation::Lifecycle(LifecycleEvent::SessionEnd { ref reason }) if reason == "clear"
        ));
        assert!(
            serde_json::from_value::<Operation>(
                json!({"method":"lifecycle","params":{"event":"session_end","reason":"clear","pane":"%1"}}),
            )
            .is_err()
        );
    }

    #[test]
    fn codex_binding_rejects_lifecycle_events_without_retiring() {
        let mut fixture = Fixture::new();
        let thread = Id::new_v4().to_string();
        let call = BridgeCall {
            version: PROTOCOL_VERSION,
            generation: 1,
            thread_id: thread.clone(),
            operation: Operation::Lifecycle(LifecycleEvent::SessionEnd {
                reason: "clear".into(),
            }),
        };
        let error = fixture
            .service
            .handle(&fixture.binding.token, call)
            .unwrap_err();
        assert!(error.to_string().contains("native for this agent"));
        assert!(fixture.service.observer.is_none());
        // An operation invalid for the agent must not pre-bind the conversation either.
        let stored = read_binding(&fixture.service.binding_path).unwrap();
        assert!(!stored.retired);
        assert_eq!(stored.generation, 1);
        assert!(stored.conversation.is_none());
    }

    #[test]
    fn outline_gives_records_stored_without_an_order_their_list_position() {
        // The relationship stored without an order has the lower ID, yet lists after the other.
        let [element, late_arrow, early_arrow, lane] = [4, 2, 3, 1].map(Id::from_u128);
        let revisions =
            json!({"semantic_revision": 1, "accepted_revision": null, "archived": false});
        let record = |fields: Value| {
            let mut record = revisions.clone();
            record
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            record
        };
        let arrow = |id: Id| json!({"id": id, "from": element, "to": element, "label": "loops", "direction": "directed"});
        let mut ordered_arrow = arrow(early_arrow);
        ordered_arrow["order"] = json!(5);
        let (element_key, late_key, early_key, lane_key) = (
            element.to_string(),
            late_arrow.to_string(),
            early_arrow.to_string(),
            lane.to_string(),
        );
        let document: Document = serde_json::from_value(json!({
            "id": Id::new_v4(), "title": "Stored", "revision": 1,
            "elements": {element_key: record(json!({"id": element, "title": "Node", "body": "Body", "kind": "text", "source": null, "order": 0}))},
            "relationships": {late_key: record(arrow(late_arrow)), early_key: record(ordered_arrow)},
            "groups": {lane_key: record(json!({"id": lane, "title": "Lane", "members": [element]}))},
        }))
        .unwrap();

        let outline = document_view(&document, false, true, None, None).unwrap();
        let entry = |id: Id, order: u64| json!({"id": id, "label": "loops", "order": order, "archived": false});
        assert_eq!(
            outline["relationships"],
            json!([entry(early_arrow, 5), entry(late_arrow, 6)])
        );
        assert_eq!(
            outline["groups"],
            json!([{"id": lane, "title": "Lane", "order": 7, "archived": false}])
        );
        let positions = document.positions();
        assert_eq!((positions[&late_arrow], positions[&lane]), (6, 7));
    }

    #[test]
    fn slow_response_reader_cannot_extend_total_write_deadline() {
        use std::os::fd::AsRawFd;
        let (server, mut client) = UnixStream::pair().unwrap();
        let buffer_size: libc::c_int = 4096;
        // SAFETY: the descriptor and pointer to the correctly sized socket option are valid.
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    server.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&buffer_size as *const libc::c_int).cast(),
                    std::mem::size_of_val(&buffer_size) as libc::socklen_t,
                )
            },
            0
        );
        let reader = std::thread::spawn(move || {
            let mut bytes = [0; 2048];
            while matches!(client.read(&mut bytes), Ok(count) if count > 0) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let started = Instant::now();
        let result = respond(
            &server,
            Ok(json!({"text":"x".repeat(256 * 1024)})),
            Duration::from_millis(60),
        );
        let elapsed = started.elapsed();
        drop(server);
        reader.join().unwrap();
        assert!(
            elapsed < Duration::from_millis(250),
            "response escaped absolute deadline: {elapsed:?}"
        );
        assert!(result.is_err());
    }
}
