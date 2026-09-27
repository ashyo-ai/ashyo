
use ashyo::chat::Setting;
use ashyo::config::Kind;
use ashyo::runtime::Runtime;
use ashyo::view::{
    ChatSettings, Control, Direction, LibraryField, SamplerChatValue, SamplerField, TransportView,
};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Block, Tabs};
use serde_json::{Map, Value, json};

use super::app::{Action, Command, Modal, Status, Submit};
use super::field::{self, Field, Row, Target, limits, notes, show, truncate};

/// The tabs, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Connection,
    Samplers,
    Prompt,
    Participants,
}

const TABS: [(Tab, &str); 4] = [
    (Tab::Connection, "Connection"),
    (Tab::Samplers, "Samplers"),
    (Tab::Prompt, "Prompt"),
    (Tab::Participants, "Participants"),
];

pub struct Settings {
    pub chat_id: String,
    pub settings: ChatSettings,
    /// The persona's and the character's description as the chat reads it.
    pub descriptions: [Setting; 2],
    pub transport: TransportView,
    pub tab: Tab,
    pub cursor: usize,
    pub rows: Vec<Row>,
    /// Whether the last connection test passed since the settings last changed.
    pub connected: bool,
}

/// The description of the participant of `kind` the chat with `id` reads.
fn description(runtime: &Runtime, id: &str, kind: Kind) -> Result<Setting, String> {
    let config = runtime.config();
    runtime
        .with_chat(id, |chat| chat.setting(&config, kind, "description"))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

impl Settings {
    pub fn new(runtime: &Runtime, chat_id: String) -> Result<Settings, String> {
        let mut settings = Settings {
            settings: runtime.chat_settings(&chat_id).map_err(|e| e.to_string())?,
            descriptions: [
                description(runtime, &chat_id, Kind::Persona)?,
                description(runtime, &chat_id, Kind::Character)?,
            ],
            transport: runtime.transport_view(),
            chat_id,
            tab: Tab::Connection,
            cursor: 0,
            rows: Vec::new(),
            connected: false,
        };
        settings.rebuild();
        settings.cursor = field::first(&settings.rows);
        Ok(settings)
    }

    pub fn refresh(&mut self, runtime: &Runtime) -> Result<(), String> {
        let settings = runtime
            .chat_settings(&self.chat_id)
            .map_err(|e| e.to_string())?;
        if settings != self.settings {
            self.connected = false;
        }
        self.settings = settings;
        self.descriptions = [
            description(runtime, &self.chat_id, Kind::Persona)?,
            description(runtime, &self.chat_id, Kind::Character)?,
        ];
        self.transport = runtime.transport_view();
        self.rebuild();
        Ok(())
    }

    /// Re-read the transport status, which changes on its own.
    pub fn tick(&mut self, runtime: &Runtime) {
        let transport = runtime.transport_view();
        if transport != self.transport {
            self.transport = transport;
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        self.rows = match self.tab {
            Tab::Connection => self.connection_rows(),
            Tab::Samplers => self.sampler_rows(),
            Tab::Prompt => self.prompt_rows(),
            Tab::Participants => self.participant_rows(),
        };
        if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
            let last = self.rows.len().saturating_sub(1);
            self.cursor = field::step(&self.rows, self.cursor.min(last), false);
            if self.rows.get(self.cursor).is_none_or(Row::is_heading) {
                self.cursor = field::first(&self.rows);
            }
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
                    show(&value.value)
                };
                let inherited = value.overridden.then(|| {
                    let inherited = if secret {
                        key_text(value.inherited_secret_present).to_owned()
                    } else {
                        truncate(&show(&value.inherited_value))
                    };
                    format!("Inherits: {inherited}")
                });
                let options: Vec<(Value, String)> = (field.options.iter())
                    .map(|option| (json!(option.value), option.name.to_owned()))
                    .collect();
                let hint = match field.control {
                    Control::ModelPicker => Some("m Select model".to_owned()),
                    Control::MultiSelect => Some(format!(
                        "one per line, of: {}",
                        options
                            .iter()
                            .map(|(_, label)| label.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                    Control::ModelProviderPicker => {
                        Some("one per line; none for any provider".to_owned())
                    }
                    _ => None,
                };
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
        let connected = if self.connected {
            "Connected"
        } else {
            "Disconnected"
        };
        rows.push(Row::info("Connection", connected).note("T Test connection"));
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
            rows.push(Row::info(
                endpoint.label.clone(),
                format!("{}{detail}", endpoint.status_label),
            ));
        }
        for endpoint in &self.transport.endpoints {
            if let Some(cause) = &endpoint.cause {
                rows.push(Row::info(endpoint.label.clone(), cause.clone()));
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

    /// The tabs offered: the samplers only with a protocol.
    fn tabs(&self) -> Vec<Tab> {
        TABS.iter()
            .map(|(tab, _)| *tab)
            .filter(|tab| *tab != Tab::Samplers || self.settings.connection_protocol.is_some())
            .collect()
    }

    fn switch_tab(&mut self, forward: bool) {
        let tabs = self.tabs();
        let index = tabs.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        let next = if forward {
            (index + 1) % tabs.len()
        } else {
            (index + tabs.len() - 1) % tabs.len()
        };
        self.tab = tabs[next];
        self.rebuild();
        self.cursor = field::first(&self.rows);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Command {
        let row = self.rows.get(self.cursor).filter(|row| !row.is_heading());
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Command::Back,
            KeyCode::Tab | KeyCode::Right => self.switch_tab(true),
            KeyCode::BackTab | KeyCode::Left => self.switch_tab(false),
            KeyCode::Up | KeyCode::Char('k') => {
                self.cursor = field::step(&self.rows, self.cursor, false);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = field::step(&self.rows, self.cursor, true);
            }
            KeyCode::Char('T') => return Command::Do(Action::TestConnection),
            KeyCode::Char('U') if self.tab == Tab::Samplers => {
                return Command::Do(Action::ResetSamplers);
            }
            KeyCode::Char('N') if self.tab == Tab::Samplers => {
                return Command::Do(Action::Neutralize);
            }
            KeyCode::Char('L') => return Command::Do(Action::OpenLibrary),
            KeyCode::Enter => {
                if let Some((row, field)) = row.and_then(|row| Some((row, row.field.as_ref()?))) {
                    return field::edit(&row.label, field);
                }
            }
            KeyCode::Char('u') => {
                if let Some(field) = row
                    .filter(|row| row.overridden)
                    .and_then(|row| row.field.as_ref())
                {
                    return Command::Do(Action::Reset(field.target.clone()));
                }
            }
            KeyCode::Char('m') => {
                if let Some(field) = row
                    .and_then(|row| row.field.as_ref())
                    .filter(|field| field.control == Control::ModelPicker)
                {
                    return Command::Do(Action::PickModel(field.target.clone()));
                }
            }
            KeyCode::Char(c @ ('s' | 'a' | 'r' | 'x')) => {
                if let Some(kind) = row.and_then(|row| row.kind) {
                    return self.preset_action(c, kind);
                }
            }
            _ => {}
        }
        Command::None
    }

    /// What preset action `c` asks of the selection of `kind`.
    fn preset_action(&self, c: char, kind: Kind) -> Command {
        let selected = self.selected(kind);
        let templates = matches!(kind, Kind::ContextTemplate | Kind::InstructTemplate);
        match (c, selected) {
            ('s', _) if templates => Command::None,
            ('s', None) => Command::Do(Action::Status(Status::Error(
                "No preset is selected.".to_owned(),
            ))),
            ('s', Some(_)) if !self.dirty(kind) => Command::Do(Action::Status(Status::Info(
                "No unsaved changes.".to_owned(),
            ))),
            ('s', Some(_)) => Command::Do(Action::SavePreset(kind)),
            ('a', _) => Command::Modal(Modal::prompt(
                "Save as",
                "Untitled",
                Submit::SavePresetAs(kind),
            )),
            ('r', Some(name)) => Command::Modal(Modal::prompt(
                "Rename",
                name.clone(),
                Submit::RenamePreset(kind, name),
            )),
            ('x', Some(name)) => {
                let participant = match kind {
                    Kind::Persona => Some("persona"),
                    Kind::Character => Some("character"),
                    _ => None,
                };
                match (participant, kind.default_name()) {
                    (Some(noun), Some(default)) if name == default => Command::Do(Action::Status(
                        Status::Error(format!("Cannot delete the default {noun}.")),
                    )),
                    (Some(noun), Some(default)) => Command::Modal(Modal::Confirm {
                        text: format!("Delete {name}?"),
                        detail: Some(format!("Chats using this {noun} will switch to {default}.")),
                        action: Action::DeletePreset(kind, name),
                    }),
                    _ => Command::Modal(Modal::Confirm {
                        text: "Delete preset?".to_owned(),
                        detail: Some(name.clone()),
                        action: Action::DeletePreset(kind, name),
                    }),
                }
            }
            _ => Command::None,
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let [tabs_area, status_area, rows_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(area);
        let offered = self.tabs();
        let titles: Vec<Line> = TABS
            .iter()
            .map(|(tab, title)| {
                if offered.contains(tab) {
                    Line::from(*title)
                } else {
                    Line::from(*title).dim()
                }
            })
            .collect();
        let selected = TABS.iter().position(|(tab, _)| *tab == self.tab);
        frame.render_widget(
            Tabs::new(titles)
                .select(selected)
                .highlight_style(Style::new().reversed()),
            tabs_area,
        );
        let changes: usize = match self.tab {
            Tab::Connection => self.changes(Kind::Connection),
            Tab::Samplers => self
                .settings
                .connection_protocol
                .map_or(0, |protocol| self.changes(Kind::samplers(protocol))),
            Tab::Prompt => self.changes(Kind::SystemPrompt),
            Tab::Participants => self.changes(Kind::Persona) + self.changes(Kind::Character),
        };
        let status = match changes {
            0 => Line::from("No unsaved changes.").dim(),
            1 => Line::from("1 unsaved change.").yellow(),
            n => Line::from(format!("{n} unsaved changes.")).yellow(),
        };
        let status = if self.tab == Tab::Samplers {
            let mut status = status;
            status.push_span(" · U Reset all · N Neutralize".dim());
            status
        } else {
            status
        };
        frame.render_widget(status, status_area);
        let title = TABS
            .iter()
            .find(|(tab, _)| *tab == self.tab)
            .map_or("", |(_, t)| t);
        field::render_rows(
            frame,
            rows_area,
            &self.rows,
            Some(self.cursor),
            Block::bordered().title(title),
        );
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
