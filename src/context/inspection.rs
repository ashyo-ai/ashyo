
use serde_json::{Map, Value, json};

use crate::chat::{Chat, Message, Result};
use crate::config::Protocol;
use crate::prompt::{Candidate, CandidateKind};

use super::{
    Category, Collector, Estimate, Estimator, Eviction, EvictionStrategy, Method, Origin, Overhead,
    OverviewKey, PromptEstimate, Provenance, RejectionKind, RequestType, Snapshot, Store, Tier,
    TreeNode, TreeNodeKind, Trigger, build_prompt_budget, build_prompt_overview, build_prompt_tree,
    decode_context_record,
};

/// Where an itemization's snapshot came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// Read back from the message's record.
    Recorded,
    /// Held in memory for the session, no record reading back.
    InMemory,
    /// Neither.
    Unavailable,
}

impl Status {
    fn key(self) -> &'static str {
        match self {
            Status::Recorded => "recorded",
            Status::InMemory => "in_memory",
            Status::Unavailable => "unavailable",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Status::Recorded => "Recorded",
            Status::InMemory => "This session only",
            Status::Unavailable => "Not recorded",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Status::Recorded => "Frozen when this message was generated and read back from disk.",
            Status::InMemory => {
                "Held in memory. No record was written, so it is lost when the app restarts."
            }
            Status::Unavailable => "No itemization was recorded for this message.",
        }
    }
}

fn request_type_label(request_type: RequestType) -> &'static str {
    match request_type {
        RequestType::Completion => "Send",
        RequestType::CompletionSwipe => "Swipe",
        RequestType::CompletionContinue => "Completion Continue",
    }
}

fn method_label(method: Method) -> &'static str {
    match method {
        Method::Unknown => "Unknown",
        Method::ByteClasses => "Byte classes",
        Method::FixedOverhead => "Fixed template overhead",
        Method::TokenCount => "Backend token count",
        Method::Tokenizer => "Ashyo tokenizer",
        Method::Calibrated => "Calibrated envelope",
        Method::Remainder => "Remainder",
        Method::Mixed => "Mixed",
    }
}

fn tier_label(tier: Tier) -> &'static str {
    match tier {
        Tier::Measured => "Measured",
        Tier::Counted => "Counted",
        Tier::Estimated => "Estimated",
    }
}

fn tier_description(tier: Tier) -> &'static str {
    match tier {
        Tier::Measured => "The backend reported this count for the exact bytes sent.",
        Tier::Counted => {
            "Ashyo tokenized this content; the provider's chat template is approximated."
        }
        Tier::Estimated => "Approximated from content statistics; the true count varies by model.",
    }
}

fn overhead_label(overhead: Overhead) -> &'static str {
    match overhead {
        Overhead::StoryString => "Story string",
        Overhead::FillerMessage => "Filler message",
        Overhead::GenerationPrefix => "Generation prefix",
        Overhead::MessageEnvelope => "Message envelope",
        Overhead::RequestOverhead => "Request overhead",
    }
}

fn overview_label(key: OverviewKey) -> &'static str {
    match key {
        OverviewKey::TemplateScaffolding => "Envelope overhead",
        OverviewKey::Category(Category::SystemPrompt) => "System prompt",
        OverviewKey::Category(Category::Injections) => "Injections",
        OverviewKey::Category(Category::ChatHistory) => "Chat history",
    }
}

/// The label of `kind` as an overview breaks the injections down.
fn injection_label(kind: CandidateKind) -> &'static str {
    match kind {
        CandidateKind::CharacterDescription => "Character description",
        CandidateKind::CharacterPersonality => "Character personality",
        CandidateKind::CharacterExampleMessages => "Example messages",
        CandidateKind::Scenario => "Scenario",
        CandidateKind::Persona => "Persona description",
        CandidateKind::SystemPrompt => "System Prompt",
        CandidateKind::ChatMessage => "Chat Message",
        CandidateKind::UserFillerMessage => "User Filler Message",
    }
}

fn collector_label(collector: Collector) -> &'static str {
    match collector {
        Collector::SystemPrompt => "System prompt",
        Collector::Persona => "Persona",
        Collector::CharacterDescription => "Character description",
        Collector::CharacterPersonality => "Character personality",
        Collector::CharacterExampleMessages => "Example messages",
        Collector::Scenario => "Scenario",
        Collector::Transcript => "Chat history",
        Collector::ConnectionTest => "Connection test",
    }
}

fn trigger_label(trigger: &Trigger) -> &'static str {
    match trigger {
        Trigger::Always => "Always included",
    }
}

/// `provenance` as the itemization writes it: its collector and label, tier, trigger with its
/// kind and label beside the kind's own fields, and dependencies.
fn encode_provenance(provenance: &Provenance) -> Value {
    let mut trigger = Map::new();
    if let Value::Object(fields) = json!(provenance.trigger) {
        trigger.insert("kind".to_owned(), fields["kind"].clone());
        trigger.insert(
            "kind_label".to_owned(),
            json!(trigger_label(&provenance.trigger)),
        );
        trigger.extend(fields.into_iter().filter(|(key, _)| key != "kind"));
    }
    json!({
        "collector": provenance.collector,
        "collector_label": collector_label(provenance.collector),
        "tier": provenance.tier,
        "trigger": trigger,
        "dependencies": provenance.dependencies,
    })
}

fn origin_label(origin: Origin) -> &'static str {
    match origin {
        Origin::ContextTemplate => "Context Template",
        Origin::ChatHistory => "Chat history",
    }
}

fn eviction_label(eviction: Eviction) -> &'static str {
    match eviction {
        Eviction::Never => "Eviction: Never",
        Eviction::Overflow => "Eviction: On overflow",
    }
}

fn rejection_kind_label(kind: RejectionKind) -> &'static str {
    match kind {
        RejectionKind::EvictedRange => "Evicted messages",
    }
}

fn strategy_label(strategy: EvictionStrategy) -> &'static str {
    match strategy {
        EvictionStrategy::OldestFirst => "Evicted oldest-first to fit the context budget.",
        EvictionStrategy::Priority => "Evicted by priority to fit the context budget.",
    }
}

/// The prompt of the snapshot as the wire carries it, and what it is: the text-completions
/// prompt, or the chat-completions messages as an indented JSON array.
fn build_prompt_artifact(snapshot: &Snapshot) -> (String, &'static str) {
    match snapshot.inputs.protocol {
        Protocol::TextCompletions => (
            crate::provider::render_text_completions_prompt(snapshot),
            "text_completions_prompt",
        ),
        Protocol::ChatCompletions => {
            let messages: Vec<Value> = snapshot
                .inputs
                .build_chat_completions_messages(&snapshot.plan.selected_items())
                .into_iter()
                .map(|message| json!({"role": message.role, "content": message.content}))
                .collect();
            let artifact =
                serde_json::to_string_pretty(&messages).expect("messages encode as JSON");
            (artifact, "chat_completions_messages")
        }
    }
}

/// A node of the token tree with its children.
fn encode_tree_node(node: &TreeNode) -> Value {
    let (kind, label) = match &node.kind {
        TreeNodeKind::Root { .. } => ("root", "Prompt"),
        TreeNodeKind::Items => ("group", "Items"),
        TreeNodeKind::Item { label, .. } => ("item", label.as_str()),
        TreeNodeKind::Overhead(overhead) => ("overhead", overhead_label(*overhead)),
        TreeNodeKind::Remainder => ("remainder", "Envelope overhead"),
    };
    let mut fields = Map::new();
    fields.extend([
        ("kind".to_owned(), json!(kind)),
        ("label".to_owned(), json!(label)),
        ("total".to_owned(), json!(node.total)),
        ("method".to_owned(), json!(node.method)),
        ("method_label".to_owned(), json!(method_label(node.method))),
        ("tier".to_owned(), json!(node.tier)),
        ("tier_label".to_owned(), json!(tier_label(node.tier))),
        (
            "tier_description".to_owned(),
            json!(tier_description(node.tier)),
        ),
        ("confidence".to_owned(), json!(node.confidence)),
    ]);
    match &node.kind {
        TreeNodeKind::Root { description } => {
            fields.insert("unit".to_owned(), json!("tokens"));
            if let Some(description) = description {
                fields.insert("description".to_owned(), json!(description));
            }
        }
        TreeNodeKind::Items => {
            fields.insert("name".to_owned(), json!("items"));
        }
        TreeNodeKind::Item { index, .. } => {
            fields.insert("item_index".to_owned(), json!(index));
        }
        TreeNodeKind::Overhead(overhead) => {
            fields.insert("name".to_owned(), json!(overhead));
        }
        TreeNodeKind::Remainder => {
            fields.insert("name".to_owned(), json!("encoding_remainder"));
        }
    }
    let children: Vec<Value> = node.children.iter().map(encode_tree_node).collect();
    fields.insert("children".to_owned(), Value::Array(children));
    Value::Object(fields)
}

/// The snapshot's use of its budget as rows, null without a budget.
fn encode_budget(snapshot: &Snapshot, estimate: &PromptEstimate) -> Value {
    let Some(budget) = build_prompt_budget(snapshot, estimate) else {
        return Value::Null;
    };
    let row = |key: &str, label: &str, description: &str, value: i64| json!({"key": key, "label": label, "description": description, "value": value});
    let limits = budget.budget;
    json!({
        "over": budget.over,
        "used": budget.used,
        "rows": [
            row(
                "context_size",
                "Context size",
                "The context window the connection is configured for.",
                limits.context_size,
            ),
            row(
                "generation_reserve",
                "Generation reserve",
                "Tokens withheld for the reply, taken from the max tokens sampler.",
                limits.generation_reserve,
            ),
            row(
                "margin",
                "Estimator margin",
                "Headroom withheld to absorb estimation error. Zero when the count is exact.",
                limits.margin,
            ),
            row(
                "effective",
                "Effective budget",
                "Context size less the generation reserve and the estimator margin.",
                limits.effective,
            ),
            row(
                "remaining",
                "Remaining",
                "Effective budget less the prompt total.",
                budget.remaining,
            ),
        ],
    })
}

/// The snapshot's eviction runs, each labeled by its kind and, as `policy_label`, its strategy.
fn encode_rejections(snapshot: &Snapshot) -> Value {
    snapshot
        .plan
        .rejected
        .iter()
        .map(|run| {
            let kind = RejectionKind::EvictedRange;
            json!({
                "kind": kind,
                "kind_label": rejection_kind_label(kind),
                "first_source_id": run.first_source_id,
                "last_source_id": run.last_source_id,
                "count": run.count,
                "estimate_sum": run.estimate_sum,
                "policy": run.policy,
                "policy_label": strategy_label(run.strategy),
                "strategy": run.strategy,
            })
        })
        .collect()
}

/// The inspection of the prompt of `snapshot` priced as `estimate`: its provider, protocol, and
/// model, the prompt as the wire carries it, its measured count, token tree, budget, planner
/// passes, and evictions, as indented JSON.
pub fn encode_prompt_inspection(snapshot: &Snapshot, estimate: &PromptEstimate) -> String {
    let inputs = &snapshot.inputs;
    let (artifact, kind) = build_prompt_artifact(snapshot);
    let count = snapshot.measured_count.map(|count| {
        json!({
            "unit": count.unit,
            "value": count.value,
            "method": count.method,
            "confidence": count.confidence,
        })
    });
    let inspection = json!({
        "provider": inputs.provider,
        "protocol": inputs.protocol,
        "model": inputs.model,
        "kind": kind,
        "artifact": artifact,
        "count": count,
        "tree": encode_tree_node(&build_prompt_tree(snapshot, estimate)),
        "budget": encode_budget(snapshot, estimate),
        "preflight_passes": snapshot.preflight_passes,
        "rejected": encode_rejections(snapshot),
    });
    serde_json::to_string_pretty(&inspection).expect("an inspection encodes as JSON")
}

/// An estimate with its method's label and tier.
fn encode_estimate(estimate: &Estimate) -> Value {
    json!({
        "unit": estimate.unit,
        "value": estimate.value,
        "method": estimate.method,
        "method_label": method_label(estimate.method),
        "tier": estimate.tier(),
        "confidence": estimate.confidence,
    })
}

/// The snapshot's tokens by category.
fn encode_overview(snapshot: &Snapshot, estimate: &PromptEstimate) -> Value {
    let overview = build_prompt_overview(snapshot, estimate);
    let categories: Vec<Value> = overview
        .categories
        .iter()
        .map(|category| {
            let key = match category.key {
                OverviewKey::TemplateScaffolding => json!("template_scaffolding"),
                OverviewKey::Category(category) => json!(category),
            };
            let children: Vec<Value> = category
                .children
                .iter()
                .map(|child| {
                    json!({
                        "key": child.kind,
                        "label": injection_label(child.kind),
                        "total": child.total,
                    })
                })
                .collect();
            json!({
                "key": key,
                "label": overview_label(category.key),
                "total": category.total,
                "tier": category.tier,
                "count": category.count,
                "children": children,
            })
        })
        .collect();
    json!({
        "label": "Total tokens in prompt",
        "total": overview.total,
        "unit": "tokens",
        "tier": overview.tier,
        "tier_label": tier_label(overview.tier),
        "categories": categories,
    })
}

/// A selected item as it presents, its turn ordinal read from `chat`.
fn encode_item(item: &Candidate, chat: &Chat) -> Value {
    let presentation = item.presentation(Some(chat));
    json!({
        "kind": item.kind,
        "kind_label": item.kind.label(),
        "category": presentation.category,
        "header": presentation.header,
        "origin": presentation.origin,
        "origin_label": origin_label(presentation.origin),
        "role": item.role,
        "source_id": item.source_id,
        "participant_name": item.participant,
        "priority": item.priority,
        "eviction": presentation.eviction,
        "eviction_label": eviction_label(presentation.eviction),
        "content": item.content,
        "provenance": encode_provenance(&item.provenance),
        "estimate": encode_estimate(&item.estimate),
    })
}

/// The itemization of the message with `message_id` of `status` in the turn with `turn_id`,
/// with its prompt when it has a snapshot, priced as `estimator` prices it.
fn encode_itemization(
    status: Status,
    message_id: &str,
    turn_id: Option<&str>,
    snapshot: Option<&Snapshot>,
    chat: &Chat,
    estimator: &Estimator<'_>,
) -> String {
    let mut fields = Map::new();
    fields.extend([
        ("status".to_owned(), json!(status.key())),
        ("status_label".to_owned(), json!(status.label())),
        ("status_description".to_owned(), json!(status.description())),
        ("message_id".to_owned(), json!(message_id)),
        ("turn_id".to_owned(), json!(turn_id)),
    ]);
    if let Some(snapshot) = snapshot {
        let inputs = &snapshot.inputs;
        let estimate = estimator.build_prompt_estimate(snapshot);
        let (artifact, kind) = build_prompt_artifact(snapshot);
        let items: Vec<Value> = snapshot
            .plan
            .selected_items()
            .iter()
            .map(|item| encode_item(item, chat))
            .collect();
        let samplers: Map<String, Value> = inputs.samplers.iter().cloned().collect();
        let routing: Map<String, Value> = inputs.routing.iter().cloned().collect();
        let prompt = json!({
            "snapshot_id": snapshot.id,
            "time_created": snapshot.time_created,
            "request_type": snapshot.request_type,
            "request_type_label": request_type_label(snapshot.request_type),
            "skipped_turn_id": snapshot.skipped_turn_id,
            "overflow_retry": snapshot.overflow_retry,
            "backend_count": snapshot.backend_count,
            "served_model": snapshot.served_model,
            "served_provider": snapshot.served_provider,
            "provider": inputs.provider,
            "provider_label": inputs.provider.label(),
            "protocol": inputs.protocol,
            "protocol_label": inputs.protocol.label(),
            "model": inputs.model,
            "instruct_template_name": inputs.instruct_template,
            "persona_name": inputs.persona,
            "character_name": inputs.character,
            "kind": kind,
            "artifact": artifact,
            "count": snapshot.measured_count.as_ref().map(encode_estimate),
            "tree": encode_tree_node(&build_prompt_tree(snapshot, &estimate)),
            "overview": encode_overview(snapshot, &estimate),
            "budget": encode_budget(snapshot, &estimate),
            "preflight_passes": snapshot.preflight_passes,
            "rejected": encode_rejections(snapshot),
            "items": items,
            "samplers": samplers,
            "routing": routing,
        });
        if let Value::Object(prompt) = prompt {
            fields.extend(prompt);
        }
    }
    Value::Object(fields).to_string()
}

/// The itemization of the message with `message_id` in `chat`, whose context store is `store`,
/// priced as `estimator` prices it: its record read back when one reads back, else the snapshot
/// the chat holds in memory for the model message this session, else neither. Each shows the
/// prompt as the wire carried it, with its count, token tree, overview, budget, evictions,
/// items, samplers, and routing; an item whose content blob is gone holds a placeholder in its
/// place.
pub fn read_message_itemization(
    store: &Store,
    chat: &Chat,
    message_id: &str,
    estimator: &Estimator<'_>,
) -> Result<String> {
    if let Some(record) = store.read_record(message_id)?
        && let Some(snapshot) = decode_context_record(store, chat, &record)?
    {
        let turn_id = record.get("turn_id").and_then(Value::as_str);
        return Ok(encode_itemization(
            Status::Recorded,
            message_id,
            turn_id,
            Some(&snapshot),
            chat,
            estimator,
        ));
    }
    let held = match chat.find_message(message_id) {
        Ok(Message::Model(_)) => chat.prompt_snapshots.get(message_id),
        _ => None,
    };
    if let Some(snapshot) = held {
        let turn_id = chat
            .turns
            .iter()
            .find(|turn| turn.find_message(message_id).is_some())
            .map(|turn| turn.id.as_str());
        return Ok(encode_itemization(
            Status::InMemory,
            message_id,
            turn_id,
            Some(snapshot),
            chat,
            estimator,
        ));
    }
    Ok(encode_itemization(
        Status::Unavailable,
        message_id,
        None,
        None,
        chat,
        estimator,
    ))
}
