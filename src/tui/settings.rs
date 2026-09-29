
use ashyo::chat::Setting;
use ashyo::config::Kind;
use ashyo::runtime::Runtime;
use ashyo::transport::Status;
use ashyo::view::{
    ChatSettings, Control, Direction, LibraryField, SamplerChatValue, SamplerField, TransportView,
    appearance_fields,
};
use ratatui::text::Line;
use serde_json::{Map, Value, json};

use super::app::Action;
use super::board::{Act, Answer, Ask, Board, Content, Mode, Run, removal, removals};
use super::field::{self, Field, Row, Target, limits, notes, show, truncate};
use super::theme::{P, fg};

/// What the Test row reads while a connection test runs.
pub const TESTING: &str = "Testing…";

/// The categories, in the order they are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Appearance,
    Connection,
    Samplers,
    Prompt,
    Participants,
}

pub const CATEGORIES: [Category; 5] = [
    Category::Appearance,
    Category::Connection,
    Category::Samplers,
    Category::Prompt,
    Category::Participants,
];

impl Category {
    pub fn name(self) -> &'static str {
        match self {
            Category::Appearance => "Appearance",
            Category::Connection => "Connection",
            Category::Samplers => "Samplers",
            Category::Prompt => "Prompt",
            Category::Participants => "Participants",
        }
    }
}

/// The settings the box edits: a chat's, or the chat defaults, and the appearance preferences.
pub struct Settings {
    /// The open chat whose settings the box edits; none edits the chat defaults.
    pub chat_id: Option<String>,
    pub settings: ChatSettings,
    /// The persona's and the character's description as the chat, or the defaults, read it.
    pub descriptions: [Setting; 2],
    pub transport: TransportView,
    /// Each appearance preference's value.
    pub ui: Map<String, Value>,
    /// Whether the last connection test passed since the settings last changed.
    pub connected: bool,
    /// The number of the connection test running, whose answer the Test row waits for.
    pub testing: Option<u64>,
}

/// What the box reads: the settings, the persona's and the character's description, and the
/// appearance preferences.
type Read = (ChatSettings, [Setting; 2], Map<String, Value>);

/// What the box reads of the chat with `chat_id`, or of the chat defaults with none.
fn read(runtime: &Runtime, chat_id: Option<&str>) -> Result<Read, String> {
    let config = runtime.config();
    let settings = match chat_id {
        Some(id) => runtime.chat_settings(id),
        None => runtime.default_settings(),
    }
    .map_err(|e| e.to_string())?;
    let description = |kind: Kind| -> Result<Setting, String> {
        match chat_id {
            Some(id) => runtime
                .with_chat(id, |chat| chat.setting(&config, kind, "description"))
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string()),
            None => (config.defaults)
                .setting(&config, kind, "description")
                .map_err(|e| e.to_string()),
        }
    };
    let descriptions = [description(Kind::Persona)?, description(Kind::Character)?];
    Ok((settings, descriptions, config.ui.values()))
}

fn status_line(changes: usize) -> Line<'static> {
    match changes {
        0 => Line::styled("No unsaved changes.", fg(P.muted)),
        1 => Line::styled("1 unsaved change.", fg(P.warning)),
        n => Line::styled(format!("{n} unsaved changes."), fg(P.warning)),
    }
}

impl Board<Settings> {
    /// The settings of the chat with `chat_id`, or of the chat defaults with none, as the box
    /// opens on them: Appearance highlighted, its first row too, the categories focused.
    pub fn settings(runtime: &Runtime, chat_id: Option<String>) -> Result<Self, String> {
        let (settings, descriptions, ui) = read(runtime, chat_id.as_deref())?;
        Ok(Board::new(Settings {
            chat_id,
            settings,
            descriptions,
            transport: runtime.transport_view(),
            ui,
            connected: false,
            testing: None,
        }))
    }

    pub fn refresh(&mut self, runtime: &Runtime) -> Result<(), String> {
        let (settings, descriptions, ui) = read(runtime, self.content.chat_id.as_deref())?;
        let content = &mut self.content;
        if settings != content.settings {
            content.connected = false;
        }
        content.settings = settings;
        content.descriptions = descriptions;
        content.ui = ui;
        content.transport = runtime.transport_view();
        if !content.offered(self.category) {
            self.highlight(1);
        } else {
            self.rebuild();
        }
        Ok(())
    }

    /// Re-read the transport status, which changes on its own.
    pub fn tick(&mut self, runtime: &Runtime) {
        let transport = runtime.transport_view();
        if transport != self.content.transport {
            self.content.transport = transport;
            self.rebuild();
        }
    }

    /// Ask what to do with the unsaved changes of `kind` before switching to `name`.
    pub fn ask_switch(&mut self, kind: Kind, name: Option<String>) {
        self.mode = Mode::Switch {
            kind,
            name,
            answers: self.content.answers(kind),
            answer: 0,
        };
    }
}

impl Content for Settings {
    const NAME: &'static str = "settings";

    fn categories(&self) -> Vec<&'static str> {
        CATEGORIES.iter().map(|category| category.name()).collect()
    }

    fn offered(&self, index: usize) -> bool {
        CATEGORIES[index] != Category::Samplers || self.settings.connection_protocol.is_some()
    }

    fn rows(&self, index: usize) -> Vec<Row> {
        match CATEGORIES[index] {
            Category::Appearance => self.appearance_rows(),
            Category::Connection => self.connection_rows(),
            Category::Samplers => self.sampler_rows(),
            Category::Prompt => self.prompt_rows(),
            Category::Participants => self.participant_rows(),
        }
    }

    fn status(&self, index: usize) -> Option<Line<'static>> {
        self.changes_in(CATEGORIES[index]).map(status_line)
    }

    fn actions(&self, row: &Row) -> Vec<Act> {
        let Some(field) = &row.field else {
            return Vec::new();
        };
        match &field.target {
            Target::Select(kind) => self.preset_actions(*kind),
            Target::Ui(_) | Target::Item(..) | Target::HiddenGroup(_) | Target::GlobalBans => {
                Vec::new()
            }
            _ => {
                let mut acts = Vec::new();
                if row.overridden {
                    acts.push(Act::Reset);
                }
                acts.extend(removals(field));
                acts
            }
        }
    }

    fn run(&self, row: &Row, act: Act) -> Option<Run> {
        let field = row.field.as_ref()?;
        let kind = selecting(row);
        Some(Run::Do(match (act, kind) {
            (Act::Save, Some(kind)) => Action::SavePreset(kind),
            (Act::SaveAs, Some(_)) => {
                return Some(Run::Ask(Mode::Name {
                    ask: Ask::SaveAs,
                    text: "Untitled".to_owned(),
                }));
            }
            (Act::Rename, Some(kind)) => {
                return Some(Run::Ask(Mode::Name {
                    ask: Ask::Rename,
                    text: self.selected(kind).unwrap_or_default(),
                }));
            }
            (Act::Delete, Some(_)) => return Some(Run::Ask(Mode::Delete)),
            (Act::ResetAll, _) => Action::ResetSamplers,
            (Act::Neutralize, _) => Action::Neutralize,
            (Act::Test, _) => Action::TestConnection,
            (Act::Reset, _) => Action::Reset(field.target.clone()),
            (Act::Remove(id), _) => removal(field, &id),
            _ => return None,
        }))
    }

    /// Save the selection as the name, or rename the selection to it.
    fn named(&self, row: &Row, ask: Ask, text: String) -> Option<Action> {
        let kind = selecting(row)?;
        Some(match self.selected(kind) {
            Some(old) if ask == Ask::Rename => Action::RenamePreset(kind, old, text),
            _ => Action::SavePresetAs(kind, text),
        })
    }

    fn deletion(&self, row: &Row) -> Option<(String, Option<String>, Action)> {
        let kind = selecting(row)?;
        let name = self.selected(kind)?;
        let noun = match kind {
            Kind::Persona => Some("persona"),
            Kind::Character => Some("character"),
            _ => None,
        };
        let (question, line) = match (noun, kind.default_name()) {
            (Some(noun), Some(default)) => (
                format!("Delete {name}?"),
                Some(format!("Chats using this {noun} will switch to {default}.")),
            ),
            _ => ("Delete preset?".to_owned(), None),
        };
        Some((question, line, Action::DeletePreset(kind, name)))
    }
}

/// The kind whose selection `row` chooses.
fn selecting(row: &Row) -> Option<Kind> {
    match row.field.as_ref()?.target {
        Target::Select(kind) => Some(kind),
        _ => None,
    }
}

impl Settings {
    /// How many values the chat category `category`'s selections differ by, as its status row
    /// counts them; none for Appearance.
    pub fn changes_in(&self, category: Category) -> Option<usize> {
        let s = &self.settings;
        Some(match category {
            Category::Appearance => return None,
            Category::Connection => self.changes(Kind::Connection),
            Category::Samplers => {
                (s.connection_protocol).map_or(0, |protocol| self.changes(Kind::samplers(protocol)))
            }
            Category::Prompt => self.changes(Kind::SystemPrompt),
            Category::Participants => self.changes(Kind::Persona) + self.changes(Kind::Character),
        })
    }

    /// The Appearance rows: each preference its label and its value, described.
    fn appearance_rows(&self) -> Vec<Row> {
        (appearance_fields().iter())
            .map(|spec| {
                let value = self.ui.get(spec.key).cloned().unwrap_or(Value::Null);
                let options: Vec<(Value, String)> = (spec.options.iter())
                    .map(|option| (json!(option.value), option.label.to_owned()))
                    .collect();
                let shown = (options.iter())
                    .find(|(option, _)| *option == value)
                    .map_or_else(|| show(&value), |(_, label)| label.clone());
                let edit = Field {
                    options,
                    ..Field::new(Target::Ui(spec.key), spec.control, value)
                };
                Row::field(spec.label, shown, edit).note(spec.description)
            })
            .collect()
    }

    fn preset_actions(&self, kind: Kind) -> Vec<Act> {
        let selected = self.selected(kind);
        let templates = matches!(kind, Kind::ContextTemplate | Kind::InstructTemplate);
        let mut acts = Vec::new();
        if !templates && selected.is_some() && self.dirty(kind) {
            acts.push(Act::Save);
        }
        acts.push(Act::SaveAs);
        if selected.is_some() {
            acts.push(Act::Rename);
        }
        let default = matches!(kind, Kind::Persona | Kind::Character)
            && selected.as_deref() == kind.default_name();
        if selected.is_some() && !default {
            acts.push(Act::Delete);
        }
        match kind {
            Kind::ChatCompletions | Kind::TextCompletions => {
                if self.dirty(kind) {
                    acts.push(Act::ResetAll);
                }
                if !self.settings.samplers.sampler_fields.is_empty() {
                    acts.push(Act::Neutralize);
                }
            }
            Kind::Connection if self.testing.is_none() => acts.push(Act::Test),
            _ => {}
        }
        acts
    }

    fn savable(&self, kind: Kind) -> bool {
        kind == Kind::Connection || self.selected(kind).is_some()
    }

    /// The answers switching the selection of `kind` with unsaved changes offers.
    fn answers(&self, kind: Kind) -> Vec<Answer> {
        if self.savable(kind) {
            vec![Answer::Discard, Answer::SaveThen, Answer::Cancel]
        } else {
            vec![Answer::Discard, Answer::Cancel]
        }
    }

    /// The name of the item of `kind` the chat selects.
    pub fn selected(&self, kind: Kind) -> Option<String> {
        let s = &self.settings;
        match kind {
            Kind::Connection => s.connection_preset.clone(),
            Kind::ChatCompletions | Kind::TextCompletions => s.sampler_preset.clone(),
            Kind::SystemPrompt => s.system_prompt_preset.clone(),
            Kind::ContextTemplate => Some(s.context_template.clone()),
            Kind::InstructTemplate => Some(s.instruct_template.clone()),
            Kind::Persona => Some(s.persona.clone()),
            Kind::Character => Some(s.character.clone()),
        }
    }

    /// How many values of `kind` the chat changes from its selection.
    fn changes(&self, kind: Kind) -> usize {
        let s = &self.settings;
        match kind {
            Kind::Connection => {
                let fields = s.connection.connection_fields.iter();
                let (provider, protocol) = self.route_overridden();
                fields.filter(|field| field.value.overridden).count()
                    + usize::from(provider)
                    + usize::from(protocol)
            }
            Kind::ChatCompletions | Kind::TextCompletions => (s.samplers.sampler_fields.iter())
                .filter(|field| field.value.overridden)
                .count(),
            Kind::SystemPrompt => usize::from(s.system_prompt.is_some()),
            Kind::ContextTemplate | Kind::InstructTemplate => 0,
            Kind::Persona => usize::from(self.descriptions[0].value != self.descriptions[0].base),
            Kind::Character => usize::from(self.descriptions[1].value != self.descriptions[1].base),
        }
    }

    /// Whether the chat changes values of `kind` from its selection.
    pub fn dirty(&self, kind: Kind) -> bool {
        self.changes(kind) > 0
    }

    /// Whether the chat's provider and protocol differ from its preset's.
    fn route_overridden(&self) -> (bool, bool) {
        let s = &self.settings;
        let preset = (s.connection_presets.iter())
            .find(|preset| Some(&preset.name) == s.connection_preset.as_ref());
        match preset {
            Some(preset) => (
                s.connection_provider != Some(preset.provider),
                s.connection_protocol.is_some() && s.connection_protocol != Some(preset.protocol),
            ),
            None => (s.connection_provider.is_some(), false),
        }
    }

    /// The row choosing the item of `kind`, from `names`, with none offered as `none`.
    fn selector(&self, kind: Kind, names: Vec<(String, String)>, none: Option<&str>) -> Row {
        let selected = self.selected(kind);
        let mut options: Vec<(Value, String)> = none
            .map(|none| (Value::Null, none.to_owned()))
            .into_iter()
            .collect();
        options.extend(
            names
                .into_iter()
                .map(|(name, label)| (Value::String(name), label)),
        );
        let value = selected.clone().map_or(Value::Null, Value::String);
        let shown = selected.unwrap_or_else(|| none.unwrap_or("None").to_owned());
        let empty = options.iter().all(|(value, _)| value.is_null());
        let row = Row::field(
            "Preset",
            shown,
            Field {
                options,
                ..Field::new(Target::Select(kind), Control::Enum, value)
            },
        )
        .kind(kind);
        if empty {
            row.note("No saved presets.")
        } else {
            row
        }
    }

    fn connection_rows(&self) -> Vec<Row> {
        let s = &self.settings;
        let mut rows = vec![Row::heading("Preset")];
        let presets = (s.connection_presets.iter())
            .map(|p| {
                let label = format!("{} · {} · {}", p.name, p.provider_label, p.protocol_label);
                (p.name.clone(), label)
            })
            .collect();
        rows.push(self.selector(Kind::Connection, presets, Some("None")));
        rows.push(Row::heading("Route"));
        let (provider_overridden, protocol_overridden) = self.route_overridden();
        let preset = (s.connection_presets.iter())
            .find(|preset| Some(&preset.name) == s.connection_preset.as_ref());
        let mut providers = vec![(Value::Null, "No provider selected".to_owned())];
        providers.extend(
            (s.connection_providers.iter())
                .map(|option| (json!(option.value), option.name.to_owned())),
        );
        let provider_label = s
            .connection_provider
            .map_or("No provider selected", |p| p.label());
        let mut provider = Row::field(
            "Provider",
            provider_label,
            Field {
                options: providers,
                ..Field::new(
                    Target::Provider,
                    Control::Enum,
                    json!(s.connection_provider),
                )
            },
        )
        .kind(Kind::Connection)
        .overridden(provider_overridden);
        if let Some(preset) = preset.filter(|_| provider_overridden) {
            provider = provider.note(format!("Inherits: {}", preset.provider_label));
        }
        rows.push(provider);
        if let Some(protocol) = s.connection_protocol {
            let protocols = (s.connection_protocols.iter())
                .map(|option| (json!(option.value), option.name.to_owned()))
                .collect();
            let mut row = Row::field(
                "Protocol",
                protocol.label(),
                Field {
                    options: protocols,
                    ..Field::new(Target::Protocol, Control::Enum, json!(protocol))
                },
            )
            .kind(Kind::Connection)
            .overridden(protocol_overridden);
            if let Some(preset) = preset.filter(|_| protocol_overridden) {
                row = row.note(format!("Inherits: {}", preset.protocol_label));
            }
            rows.push(row);
        }
        let fields = &s.connection.connection_fields;
        for group in &s.connection.connection_groups {
            rows.push(Row::heading(group.title));
            for field in fields
                .iter()
                .filter(|field| group.keys.contains(&field.key))
            {
                let value = &field.value;
                let secret = field.control == Control::Secret;
                let key_text = |present: bool| if present { "Saved key" } else { "No key" };
                let shown = if secret {
                    key_text(value.secret_present).to_owned()
                } else {
                    field::show_field(field.control, &value.value)
                };
                let inherited = value.overridden.then(|| {
                    let inherited = if secret {
                        key_text(value.inherited_secret_present).to_owned()
                    } else {
                        truncate(&field::show_field(field.control, &value.inherited_value))
                    };
                    format!("Inherits: {inherited}")
                });
                let options: Vec<(Value, String)> = (field.options.iter())
                    .map(|option| (json!(option.value), option.name.to_owned()))
                    .collect();
                let hint = (field.control == Control::MultiSelect).then(|| {
                    let labels: Vec<&str> =
                        options.iter().map(|(_, label)| label.as_str()).collect();
                    format!("one per line, of: {}", labels.join(", "))
                });
                let edit = Field {
                    integer: field.integer,
                    options,
                    ..Field::new(
                        Target::Connection(field.key),
                        field.control,
                        if secret {
                            Value::Null
                        } else {
                            value.value.clone()
                        },
                    )
                };
                let mut row = Row::field(field.label, shown, edit)
                    .kind(Kind::Connection)
                    .overridden(value.overridden);
                if let Some(note) =
                    notes([inherited, limits(field.min, field.max, field.step), hint])
                {
                    row = row.note(note);
                }
                rows.push(row);
            }
        }
        rows.push(Row::heading("Test"));
        let (connected, color) = if self.testing.is_some() {
            (TESTING, P.muted)
        } else if self.connected {
            ("Connected", P.success)
        } else {
            ("Disconnected", P.error)
        };
        rows.push(Row::info("Connection", connected).color(color));
        if !self.transport.endpoints.is_empty() {
            rows.push(Row::heading("Endpoints"));
        }
        for endpoint in &self.transport.endpoints {
            let detail = match (
                endpoint.detail_template,
                endpoint.detail_anchor,
                endpoint.detail_direction,
            ) {
                (Some(template), Some(anchor), Some(direction)) => {
                    let now = self.transport.now as i64;
                    let anchor = anchor as i64;
                    let millis = match direction {
                        Direction::Since => now - anchor,
                        Direction::Until => anchor - now,
                    };
                    let seconds = (millis as f64 / 1000.0).round().max(0.0);
                    format!(" — {}", template.replace("{seconds}", &seconds.to_string()))
                }
                _ => String::new(),
            };
            let color = match endpoint.status {
                Status::Connected => P.success,
                Status::Probing | Status::Unverified => P.warning,
                Status::Refused | Status::NoAnswer => P.error,
            };
            let status = format!("{}{detail}", endpoint.status_label);
            rows.push(Row::info(endpoint.label.clone(), status).color(color));
        }
        for endpoint in &self.transport.endpoints {
            if let Some(cause) = &endpoint.cause {
                let row = Row::info(endpoint.label.clone(), cause.clone());
                rows.push(row.color(P.warning));
            }
        }
        rows
    }

    fn sampler_rows(&self) -> Vec<Row> {
        let s = &self.settings;
        let Some(protocol) = s.connection_protocol else {
            return vec![Row::heading("Select a provider to set its samplers.")];
        };
        let kind = Kind::samplers(protocol);
        let mut rows = vec![Row::heading(format!("Preset ({})", protocol.label()))];
        let presets = (s.sampler_presets.iter())
            .map(|name| (name.clone(), name.clone()))
            .collect();
        rows.push(self.selector(kind, presets, Some("None")));
        let fields = &s.samplers.sampler_fields;
        for group in &s.samplers.sampler_groups {
            let hidden = s
                .sampler_hidden_groups
                .iter()
                .any(|title| title == group.title);
            let count = group.keys.len();
            rows.push(Row::heading(group.title));
            rows.push(Row::field(
                format!("{count} fields"),
                if hidden { "Hidden" } else { "Shown" },
                Field::new(
                    Target::HiddenGroup(group.title),
                    Control::Boolean,
                    Value::Bool(hidden),
                ),
            ));
            if hidden {
                continue;
            }
            for field in fields
                .iter()
                .filter(|field| group.keys.contains(&field.key))
            {
                rows.push(sampler_row(kind, field));
                for related in &field.value.related {
                    let value = json!(s.global_banned_tokens);
                    rows.push(
                        Row::field(
                            related.label,
                            show(&value),
                            Field::new(Target::GlobalBans, related.control, value),
                        )
                        .note("applied under every text-completions sampler preset"),
                    );
                }
            }
        }
        rows
    }

    fn prompt_rows(&self) -> Vec<Row> {
        let s = &self.settings;
        let mut rows = vec![Row::heading("System prompt")];
        let prompts = (s.system_prompts.iter())
            .map(|p| (p.name.clone(), p.name.clone()))
            .collect();
        rows.push(self.selector(Kind::SystemPrompt, prompts, Some("None")));
        let content = s
            .system_prompt
            .as_deref()
            .unwrap_or(&s.system_prompt_default);
        let preview = if content.is_empty() {
            "No system prompt.".to_owned()
        } else {
            content.lines().take(6).collect::<Vec<_>>().join("\n")
        };
        let mut row = Row::field(
            "System prompt",
            preview,
            Field::new(Target::SystemPrompt, Control::TextArea, json!(content)),
        )
        .kind(Kind::SystemPrompt)
        .overridden(s.system_prompt.is_some());
        if s.system_prompt.is_some() {
            let count = s.system_prompt_default.chars().count();
            let preset = if count == 0 {
                "None".to_owned()
            } else {
                format!("{count} characters")
            };
            row = row.note(format!("Preset: {preset}"));
        }
        rows.push(row);
        rows.push(Row::heading("Context template"));
        let templates = (s.context_templates.iter())
            .filter_map(|t| t.fields.get("name").and_then(Value::as_str))
            .map(|name| (name.to_owned(), name.to_owned()))
            .collect();
        rows.push(self.selector(Kind::ContextTemplate, templates, None));
        if let Some(template) = (s.context_templates.iter())
            .find(|t| t.fields.get("name").and_then(Value::as_str) == Some(&s.context_template))
        {
            let mut fields = template.fields.clone();
            let config_rows: Vec<Value> = (template.rows.iter())
                .map(|row| json!({"section": row.section, "prefix": row.prefix, "enabled": row.enabled}))
                .collect();
            fields.insert("rows".to_owned(), Value::Array(config_rows));
            let context_rows = (template.rows.iter())
                .map(|row| {
                    let state = if row.enabled { "enabled" } else { "disabled" };
                    let locked = if row.locked { ", locked" } else { "" };
                    format!("{}: {:?} ({state}{locked})", row.section_label, row.prefix)
                })
                .collect::<Vec<_>>()
                .join("\n");
            for spec in &s.context_template_fields {
                let mut row =
                    template_row(Kind::ContextTemplate, &s.context_template, spec, &fields);
                if spec.control == Control::ContextRows {
                    row.value = Some(context_rows.clone());
                }
                rows.push(row);
            }
        }
        if s.prompt_serialized {
            rows.push(Row::heading("Instruct template"));
            let templates = (s.instruct_templates.iter())
                .filter_map(|t| t.get("name").and_then(Value::as_str))
                .map(|name| (name.to_owned(), name.to_owned()))
                .collect();
            rows.push(self.selector(Kind::InstructTemplate, templates, None));
            if let Some(fields) = (s.instruct_templates.iter())
                .find(|t| t.get("name").and_then(Value::as_str) == Some(&s.instruct_template))
            {
                for spec in &s.instruct_template_fields {
                    rows.push(template_row(
                        Kind::InstructTemplate,
                        &s.instruct_template,
                        spec,
                        fields,
                    ));
                }
            }
        }
        rows
    }

    fn participant_rows(&self) -> Vec<Row> {
        let s = &self.settings;
        let mut rows = Vec::new();
        for (index, (kind, title, options)) in [
            (Kind::Persona, "Persona", &s.personas),
            (Kind::Character, "Character", &s.characters),
        ]
        .into_iter()
        .enumerate()
        {
            rows.push(Row::heading(title));
            let names = options
                .iter()
                .map(|o| (o.name.clone(), o.name.clone()))
                .collect();
            rows.push(self.selector(kind, names, None));
            let setting = &self.descriptions[index];
            let overridden = setting.value != setting.base;
            let mut row = Row::field(
                "Description",
                show(&setting.value),
                Field::new(
                    Target::Participant(kind, "description"),
                    Control::TextArea,
                    setting.value.clone(),
                ),
            )
            .kind(kind)
            .overridden(overridden);
            if overridden {
                row = row.note(format!("Preset: {}", truncate(&show(&setting.base))));
            }
            rows.push(row);
        }
        rows
    }
}

/// The row of a sampler `field` of the samplers of `kind`.
fn sampler_row(kind: Kind, field: &SamplerField<SamplerChatValue>) -> Row {
    let value = &field.value;
    let shown = if field.order.is_empty() {
        show(&value.value)
    } else {
        (value.value.as_array().into_iter().flatten())
            .filter_map(|index| field.order.get(index.as_u64()? as usize))
            .copied()
            .collect::<Vec<_>>()
            .join(" > ")
    };
    let mut options: Vec<(Value, String)> = Vec::new();
    if !field.options.is_empty() {
        if field.nullable {
            options.push((Value::Null, "Unset".to_owned()));
        }
        options.extend(field::named_options(field.options.iter().copied()));
    }
    let order = (!field.order.is_empty()).then(|| {
        let entries: Vec<String> = (field.order.iter().enumerate())
            .map(|(index, label)| format!("{index} {label}"))
            .collect();
        format!("a JSON list of: {}", entries.join(", "))
    });
    let default = value
        .overridden
        .then(|| format!("Default: {}", truncate(&show(&value.default_value))));
    let edit = Field {
        integer: field.integer,
        options,
        ..Field::new(
            Target::Sampler(field.key),
            field.control,
            value.value.clone(),
        )
    };
    let row = Row::field(field.label.clone(), shown, edit)
        .kind(kind)
        .overridden(value.overridden);
    match notes([default, limits(field.min, field.max, field.step), order]) {
        Some(note) => row.note(note),
        None => row,
    }
}

/// The row of the template field `spec` of the template of `kind` named `name`, whose fields are
/// `fields`, edited in the library.
fn template_row(
    kind: Kind,
    name: &str,
    spec: &LibraryField<()>,
    fields: &Map<String, Value>,
) -> Row {
    let value = fields.get(spec.key).cloned().unwrap_or(Value::Null);
    let options = (spec.options.iter())
        .map(|option| (json!(option.value), option.label.to_owned()))
        .collect();
    let shown = spec
        .options
        .iter()
        .find(|option| value.as_str() == Some(option.value))
        .map_or_else(|| show(&value), |option| option.label.to_owned());
    let applies = if spec.text_only {
        Some("Text completions only".to_owned())
    } else if spec.chat_only {
        Some("Chat completions only".to_owned())
    } else {
        None
    };
    let row = Row::field(
        spec.label,
        shown,
        Field {
            options,
            ..Field::new(
                Target::Item(kind, name.to_owned(), spec.key.to_owned()),
                spec.control,
                value,
            )
        },
    )
    .kind(kind);
    match applies {
        Some(note) => row.note(note),
        None => row,
    }
}
