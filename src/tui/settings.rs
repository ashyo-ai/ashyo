use std::borrow::Cow;

use ashyo::chat::{Chat, Setting};
use ashyo::config::registry::Field as ConfigField;
use ashyo::config::{Kind, ProviderKey};
use ashyo::runtime::{self, Runtime};
use ashyo::transport::{EndpointReport, Status, TransportStatus};
use ashyo::view::{
    AppearanceField, ChatSettings, ChatValue, Control, CredentialRow, ItemValue, LibraryField, LoreField,
    SamplerChatValue, SamplerField, appearance_values, setting_value,
};
use ratatui::style::Color;
use ratatui::text::Line;
use serde_json::{Value, json};
use strum::IntoStaticStr;

use super::app::Action;
use super::board::{
    Act, Answer, Ask, Board, Content, Mode, Reread, Run, account_actions, account_deletion, account_named, account_run,
    removal, removals,
};
use super::field::{self, Field, Row, Section, Target, limits, notes, truncate};
use super::popup::Popup;
use super::theme::{P, fg};

pub const UNSAVED_CHANGES: &str = "Unsaved changes";

pub const LOGIN: &str = "Login";

pub const LOGGED_IN: &str = "Logged in";

pub const NOT_LOGGED_IN: &str = "Not logged in";

pub const LOGGING_IN: &str = "Logging in…";

pub const LOGIN_PENDING: &str = "pending";
pub const LOGIN_DONE: &str = "logged_in";
pub const LOGIN_NONE: &str = "logged_out";
pub const LOGIN_BLOCKED: &str = "blocked";

pub fn login_under_way(account: &str) -> String {
    format!("A login for {account} is under way; it must finish or be cancelled first.")
}

pub const API_KEY: &str = "API key";

pub const SAVED_KEY: &str = "Saved key";

pub const NO_KEY: &str = "No key";

pub const KEY_NOTE: &str = "Saved to the account in auth.json; a blank key removes it.";

pub const CREDENTIAL: &str = "Credential";

pub const NO_ACCOUNT: &str = "No account is chosen; choose or add one to hold a credential.";

pub const FIRST_RUN: &str = "Set up a connection to start chatting.";

pub const CARD_INSERTS_SYSTEM_PROMPT: &str =
    "The character's card supplies the system prompt; this one is used only where the card writes {{original}}.";

pub const CARD_REPLACES_SYSTEM_PROMPT: &str = "The character's card supplies the system prompt; this one is not used.";

const PARTICIPANT_FIELDS: [(Kind, &str); 4] = [
    (Kind::Persona, "description"),
    (Kind::Character, "description"),
    (Kind::Character, "prefer_system_prompt"),
    (Kind::Character, "prefer_post_history_instructions"),
];

fn participant_field(kind: Kind, key: &str) -> &'static ConfigField {
    kind.fields().iter().find(|field| field.key == key).expect("a participant field is declared")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
pub enum Category {
    Appearance,
    Connection,
    Samplers,
    Prompt,
    Participants,
    Lore,
}

pub const CATEGORIES: [Category; 6] = [
    Category::Appearance,
    Category::Connection,
    Category::Samplers,
    Category::Prompt,
    Category::Participants,
    Category::Lore,
];

impl Category {
    pub fn name(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone)]
pub struct Login {
    pub request: u64,
    pub provider: ProviderKey,
    pub account: String,
    pub note: Option<String>,
}

pub struct Settings {
    pub chat_id: Option<String>,
    pub settings: ChatSettings,
    pub participants: Vec<ChatValue>,
    pub transport: TransportStatus,
    pub ui: Vec<(AppearanceField, ItemValue)>,
    pub endpoint: Option<String>,
    pub verdict: Option<Result<(), String>>,
    pub judged: Option<Status>,
    pub testing: Option<u64>,
    pub login: Option<Login>,
    pub logging_out: Option<u64>,
}

type Read = (ChatSettings, Vec<ChatValue>, Vec<(AppearanceField, ItemValue)>, Option<String>);

fn read(runtime: &Runtime, chat_id: Option<&str>) -> runtime::Result<Read> {
    let config = runtime.config();
    let settings = match chat_id {
        Some(id) => runtime.chat_settings(id),
        None => runtime.default_settings(),
    }?;
    let participant = |&(kind, key): &(Kind, &str)| -> runtime::Result<ChatValue> {
        let setting: Setting = match chat_id {
            Some(id) => runtime.with_chat(id, |chat| chat.setting(&config, kind, key))??,
            None => (config.defaults).setting(&config, kind, key)?,
        };
        Ok(setting_value(setting, participant_field(kind, key).control))
    };
    let participants = PARTICIPANT_FIELDS.iter().map(participant).collect::<runtime::Result<_>>()?;
    let endpoint = match chat_id {
        Some(id) => runtime.with_chat(id, |chat| runtime::endpoint_label(chat, &config)).ok().flatten(),
        None => {
            let mut chat = Chat::new(None);
            chat.state = config.defaults.clone();
            runtime::endpoint_label(&chat, &config)
        }
    };
    Ok((settings, participants, appearance_values(&config.ui.values()), endpoint))
}

fn without_learned(settings: &ChatSettings) -> ChatSettings {
    let mut settings = settings.clone();
    settings.connection.connection_fields.retain(|field| field.key != "context_size");
    settings
}

fn status_line(changes: usize) -> Line<'static> {
    match changes {
        0 => Line::styled("No unsaved changes.", fg(P.muted)),
        1 => Line::styled("1 unsaved change.", fg(P.warning)),
        n => Line::styled(format!("{n} unsaved changes."), fg(P.warning)),
    }
}

impl Board {
    pub fn settings(runtime: &Runtime, chat_id: Option<String>) -> runtime::Result<Self> {
        let (settings, participants, ui, endpoint) = read(runtime, chat_id.as_deref())?;
        Ok(Board::new(Settings {
            chat_id,
            settings,
            participants,
            transport: runtime.transport_status(),
            ui,
            endpoint,
            verdict: None,
            judged: None,
            testing: None,
            login: None,
            logging_out: None,
        }))
    }

    pub fn first_run(runtime: &Runtime) -> runtime::Result<Self> {
        let mut board = Board::settings(runtime, None)?;
        let connection = CATEGORIES.iter().position(|&category| category == Category::Connection);
        board.highlight(connection.expect("Settings has a Connection tab"));
        board.notice = Some(FIRST_RUN);
        Ok(board)
    }
}

impl Content for Settings {
    fn name(&self, _: usize) -> Cow<'static, str> {
        Cow::Borrowed(concat!("Settings — ", env!("ASHYO_VERSION")))
    }

    fn categories(&self) -> Vec<&'static str> {
        CATEGORIES.iter().map(|category| category.name()).collect()
    }

    fn offered(&self, index: usize) -> bool {
        CATEGORIES[index] != Category::Samplers || self.settings.connection_protocol.is_some()
    }

    fn sections(&self, index: usize) -> Vec<Section> {
        match CATEGORIES[index] {
            Category::Appearance => vec![Section::top(self.appearance_rows())],
            Category::Connection => self.connection_sections(),
            Category::Samplers => self.sampler_sections(),
            Category::Prompt => self.prompt_sections(),
            Category::Participants => self.participant_sections(),
            Category::Lore => self.lore_sections(),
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
            Target::Ui(_) | Target::Item(..) | Target::GlobalBans => Vec::new(),
            _ => {
                let mut acts = account_actions(row);
                if row.overridden {
                    acts.push(Act::Reset);
                }
                acts.extend(removals(field));
                acts
            }
        }
    }

    fn run(&self, row: &Row, act: Act) -> Option<Run> {
        if matches!(act, Act::RenameAccount | Act::DeleteAccount) {
            return account_run(row, &act);
        }
        let field = row.field.as_ref()?;
        let kind = selecting(row);
        Some(Run::Do(match (act, kind) {
            (Act::Save, Some(kind)) => Action::SavePreset(kind),
            (Act::SaveAs, Some(_)) => return Some(Run::Name(Ask::SaveAs, "Untitled".to_owned())),
            (Act::Rename, Some(kind)) => return Some(Run::Name(Ask::Rename, self.selected(kind).unwrap_or_default())),
            (Act::Delete, Some(_)) => return Some(Run::Delete),
            (Act::ResetAll, _) => Action::ResetSamplers,
            (Act::Neutralize, _) => Action::Neutralize,
            (Act::Reset, _) => Action::Reset(field.target.clone()),
            (Act::Remove(id), _) => removal(field, &id),
            _ => return None,
        }))
    }

    fn named(&self, row: &Row, ask: Ask, text: String) -> Option<Action> {
        if let Some(action) = account_named(row, self.provider(), ask, text.clone()) {
            return Some(action);
        }
        let kind = selecting(row)?;
        Some(match self.selected(kind) {
            Some(old) if ask == Ask::Rename => Action::RenamePreset(kind, old, text),
            _ => Action::SavePresetAs(kind, text),
        })
    }

    fn deletion(&self, row: &Row) -> Option<(String, Option<String>, Action)> {
        if let Some(deletion) = account_deletion(row, self.provider()) {
            return Some(deletion);
        }
        let kind = selecting(row)?;
        let name = self.selected(kind)?;
        let noun = match kind {
            Kind::Persona => Some("persona"),
            Kind::Character => Some("character"),
            _ => None,
        };
        let (question, line) = match (noun, kind.default_name()) {
            (Some(noun), Some(default)) => {
                (format!("Delete {name}?"), Some(format!("Chats using this {noun} will switch to {default}.")))
            }
            _ => ("Delete preset?".to_owned(), None),
        };
        Some((question, line, Action::DeletePreset(kind, name)))
    }

    fn provider(&self) -> Option<ProviderKey> {
        self.settings.connection_provider
    }

    fn chat_id(&self) -> Option<&str> {
        self.chat_id.as_deref()
    }

    fn refresh(&mut self, runtime: &Runtime) -> Reread {
        let (settings, participants, ui, endpoint) = match read(runtime, self.chat_id.as_deref()) {
            Ok(read) => read,
            Err(error) => return Reread::Nothing(error),
        };
        if settings != self.settings {
            self.verdict = None;
            if self.testing.is_some() && without_learned(&settings) != without_learned(&self.settings) {
                self.testing = None;
            }
        }
        self.settings = settings;
        self.participants = participants;
        self.ui = ui;
        self.endpoint = endpoint;
        self.observe(runtime.transport_status());
        Reread::Cleanly
    }

    fn tick(&mut self, runtime: &Runtime) -> bool {
        self.observe(runtime.transport_status())
    }

    fn dirty(&self, kind: Kind) -> bool {
        self.changes(kind) > 0
    }

    fn ask_switch(&self, kind: Kind, name: Option<String>) -> Option<Mode> {
        let answers = self.answers(kind);
        let shown = name.as_deref().unwrap_or("None");
        let detail = if answers.contains(&Answer::SaveThen) {
            format!("Switching to {shown} will discard the current changes unless you save them first.")
        } else {
            format!("Switching to {shown} will discard the current changes. No selected item to save into.")
        };
        let labels = answers.iter().map(|answer| answer.label().to_owned()).collect();
        let popup = Popup::choice(UNSAVED_CHANGES, Some(detail), labels);
        Some(Mode::Switch { kind, name, answers, popup })
    }

    fn show_login(&mut self, login: Option<&Login>) -> bool {
        self.login = login.cloned();
        true
    }

    fn testing(&mut self) -> Option<&mut Option<u64>> {
        Some(&mut self.testing)
    }

    fn logging_out(&mut self) -> Option<&mut Option<u64>> {
        Some(&mut self.logging_out)
    }

    fn judge(&mut self, verdict: Result<(), String>) {
        self.judged = self.status();
        self.verdict = Some(verdict);
    }
}

fn selecting(row: &Row) -> Option<Kind> {
    match row.field.as_ref()?.target {
        Target::Select(kind) => Some(kind),
        _ => None,
    }
}

impl Settings {
    pub fn changes_in(&self, category: Category) -> Option<usize> {
        let s = &self.settings;
        Some(match category {
            Category::Appearance | Category::Lore => return None,
            Category::Connection => self.changes(Kind::Connection),
            Category::Samplers => (s.connection_protocol).map_or(0, |protocol| self.changes(Kind::samplers(protocol))),
            Category::Prompt => self.changes(Kind::SystemPrompt),
            Category::Participants => self.changes(Kind::Persona) + self.changes(Kind::Character),
        })
    }

    fn appearance_rows(&self) -> Vec<Row> {
        (self.ui.iter())
            .map(|(spec, value)| {
                let edit = Field::new(Target::Ui(spec.key), spec.control, value.value.clone())
                    .options(field::choices(&spec.options));
                Row::field(spec.label.clone(), value.display.clone(), edit).note(spec.description)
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
        let default = matches!(kind, Kind::Persona | Kind::Character) && selected.as_deref() == kind.default_name();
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
            _ => {}
        }
        acts
    }

    fn savable(&self, kind: Kind) -> bool {
        kind == Kind::Connection || self.selected(kind).is_some()
    }

    fn answers(&self, kind: Kind) -> Vec<Answer> {
        if self.savable(kind) {
            vec![Answer::Discard, Answer::SaveThen, Answer::Cancel]
        } else {
            vec![Answer::Discard, Answer::Cancel]
        }
    }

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
            Kind::LoreBook | Kind::RegexScript => None,
        }
    }

    fn changes(&self, kind: Kind) -> usize {
        let s = &self.settings;
        match kind {
            Kind::Connection => {
                let fields = s.connection.connection_fields.iter();
                let (provider, protocol) = self.route_overridden();
                fields.filter(|field| field.value.overridden).count() + usize::from(provider) + usize::from(protocol)
            }
            Kind::ChatCompletions | Kind::TextCompletions => {
                (s.samplers.sampler_fields.iter()).filter(|field| field.value.overridden).count()
            }
            Kind::SystemPrompt => usize::from(s.system_prompt.is_some()),
            Kind::ContextTemplate | Kind::InstructTemplate | Kind::LoreBook | Kind::RegexScript => 0,
            Kind::Persona | Kind::Character => (PARTICIPANT_FIELDS.iter().zip(&self.participants))
                .filter(|((owner, _), value)| *owner == kind && value.overridden)
                .count(),
        }
    }

    pub fn observe(&mut self, transport: TransportStatus) -> bool {
        let changed = transport != self.transport;
        self.transport = transport;
        let status = self.status();
        if status == Some(Status::Probing) {
            return changed;
        }
        if self.judged == Some(Status::Probing) {
            self.judged = status;
        }
        if self.verdict.is_some() && status != self.judged {
            self.verdict = None;
            return true;
        }
        changed
    }

    fn status(&self) -> Option<Status> {
        self.report().map(|endpoint| endpoint.status)
    }

    fn report(&self) -> Option<&EndpointReport> {
        (self.transport.endpoints.iter()).find(|endpoint| Some(&endpoint.label) == self.endpoint.as_ref())
    }

    fn route_overridden(&self) -> (bool, bool) {
        let s = &self.settings;
        let preset = (s.connection_presets.iter()).find(|preset| Some(&preset.name) == s.connection_preset.as_ref());
        match preset {
            Some(preset) => (
                s.connection_provider != Some(preset.provider),
                s.connection_protocol.is_some() && s.connection_protocol != Some(preset.protocol),
            ),
            None => (s.connection_provider.is_some(), false),
        }
    }

    fn selector(&self, kind: Kind, names: Vec<(String, String)>, none: Option<&str>) -> Row {
        let selected = self.selected(kind);
        let mut options: Vec<(Value, String)> = none.map(|none| (Value::Null, none.to_owned())).into_iter().collect();
        options.extend(names.into_iter().map(|(name, label)| (Value::String(name), label)));
        let value = selected.clone().map_or(Value::Null, Value::String);
        let shown = selected.unwrap_or_else(|| none.unwrap_or("None").to_owned());
        let empty = options.iter().all(|(value, _)| value.is_null());
        let edit = Field::new(Target::Select(kind), Control::Enum, value).options(options);
        let row = Row::field("Preset", shown, edit).kind(kind);
        row.note_if(empty.then(|| "No saved presets.".to_owned()))
    }

    fn connection_sections(&self) -> Vec<Section> {
        let s = &self.settings;
        let presets = (s.connection_presets.iter())
            .map(|p| {
                let label = format!("{} · {} · {}", p.name, p.provider_label, p.protocol_label);
                (p.name.clone(), label)
            })
            .collect();
        let mut sections = vec![Section::new("Preset", vec![self.selector(Kind::Connection, presets, Some("None"))])];
        let (provider_overridden, protocol_overridden) = self.route_overridden();
        let preset = (s.connection_presets.iter()).find(|preset| Some(&preset.name) == s.connection_preset.as_ref());
        let mut providers = vec![(Value::Null, "No provider selected".to_owned())];
        providers.extend(field::choices(&s.connection_providers));
        let provider_label = s.connection_provider.map_or("No provider selected", |p| p.label());
        let mut provider = Row::field(
            "Provider",
            provider_label,
            Field::new(Target::Provider, Control::Enum, json!(s.connection_provider)).options(providers),
        )
        .kind(Kind::Connection)
        .overridden(provider_overridden);
        if let Some(preset) = preset.filter(|_| provider_overridden) {
            provider = provider.note(format!("Inherits: {}", preset.provider_label));
        }
        let mut route = vec![provider];
        if let Some(protocol) = s.connection_protocol {
            let edit = Field::new(Target::Protocol, Control::Enum, json!(protocol))
                .options(field::choices(&s.connection_protocols));
            let mut row =
                Row::field("Protocol", protocol.label(), edit).kind(Kind::Connection).overridden(protocol_overridden);
            if let Some(preset) = preset.filter(|_| protocol_overridden) {
                row = row.note(format!("Inherits: {}", preset.protocol_label));
            }
            route.push(row);
        }
        sections.push(Section::new("Route", route));
        let fields = &s.connection.connection_fields;
        for group in &s.connection.connection_groups {
            let mut rows = Vec::new();
            for field in fields.iter().filter(|field| group.keys.contains(&field.key)) {
                let value = &field.value;
                let inherited = value.overridden.then(|| format!("Inherits: {}", truncate(&value.inherited_display)));
                let options = field::choices(&field.options);
                let hint = (field.control == Control::MultiSelect).then(|| {
                    let labels: Vec<&str> = options.iter().map(|(_, label)| label.as_str()).collect();
                    format!("one per line, of: {}", labels.join(", "))
                });
                let edit = Field::new(Target::Connection(field.key), field.control, value.value.clone())
                    .integer(field.integer, field.min, field.max, field.step)
                    .options(options);
                let row = Row::field(field.label.clone(), value.display.clone(), edit)
                    .kind(Kind::Connection)
                    .overridden(value.overridden);
                rows.push(row.note_if(notes([inherited, limits(field.min, field.max, field.step), hint])));
                if field.control == Control::Account {
                    rows.extend(self.credential_row());
                }
            }
            sections.push(Section::new(group.title, rows));
        }
        let (connected, color) = match (&self.verdict, self.testing) {
            (_, Some(_)) => ("Connecting".to_owned(), P.warning),
            (Some(Ok(())), None) => ("Connected".to_owned(), P.success),
            (Some(Err(reason)), None) => (format!("Disconnected — {reason}"), P.error),
            (None, None) => reading(self.report()),
        };
        let runs = self.testing.is_none().then_some(Action::TestConnection);
        sections.push(Section::new("Test", vec![Row::info("Connection", connected).color(color).runs(runs)]));
        sections
    }

    fn credential_row(&self) -> Option<Row> {
        let s = &self.settings;
        let provider = s.connection_provider?;
        Some(match s.connection_credential.as_ref()? {
            CredentialRow::Key { account, present } => {
                let target = Target::Credential(provider, account.clone());
                let shown = if *present { SAVED_KEY } else { NO_KEY };
                let edit = Field::new(target, Control::Secret, Value::Null);
                Row::field(API_KEY, shown, edit).note(KEY_NOTE)
            }
            CredentialRow::Login { account, logged_in } => {
                let login = self.login.as_ref();
                let pending = login.is_some_and(|login| login.provider == provider && login.account == *account);
                let (shown, state) = match (login, pending, logged_in) {
                    (_, true, _) => (LOGGING_IN, LOGIN_PENDING),
                    (_, false, true) => (LOGGED_IN, LOGIN_DONE),
                    (Some(_), false, false) => (NOT_LOGGED_IN, LOGIN_BLOCKED),
                    (None, false, false) => (NOT_LOGGED_IN, LOGIN_NONE),
                };
                let target = Target::Login(provider, account.clone());
                let edit = Field::new(target, Control::Login, json!(state));
                let row = Row::field(LOGIN, shown, edit);
                match login {
                    Some(login) if pending => row.note_if(login.note.clone()).color(P.muted),
                    Some(login) => row.note(login_under_way(&login.account)),
                    None => row,
                }
            }
            CredentialRow::NoAccount => Row::info(CREDENTIAL, "None").note(NO_ACCOUNT),
            CredentialRow::UnknownAccount(account) => Row::info(CREDENTIAL, "Unknown account")
                .note(format!("{} has no account named {account}; choose another or add it.", provider.label())),
        })
    }

    fn sampler_sections(&self) -> Vec<Section> {
        let s = &self.settings;
        let Some(protocol) = s.connection_protocol else {
            return vec![Section::new("Select a provider to set its samplers.", Vec::new())];
        };
        let kind = Kind::samplers(protocol);
        let presets = (s.sampler_presets.iter()).map(|name| (name.clone(), name.clone())).collect();
        let preset = self.selector(kind, presets, Some("None"));
        let mut sections = vec![Section::new(format!("Preset ({})", protocol.label()), vec![preset])];
        let fields = &s.samplers.sampler_fields;
        for group in &s.samplers.sampler_groups {
            let mut rows = Vec::new();
            for field in fields.iter().filter(|field| group.keys.contains(&field.key)) {
                rows.push(sampler_row(kind, field));
                for related in &field.value.related {
                    let bans = &s.global_banned_tokens;
                    let edit = Field::new(Target::GlobalBans, related.control, bans.value.clone());
                    rows.push(
                        Row::field(related.label, bans.display.clone(), edit)
                            .note("applied under every text-completions sampler preset"),
                    );
                }
            }
            sections.push(Section::new(group.title, rows));
        }
        sections
    }

    fn prompt_sections(&self) -> Vec<Section> {
        let s = &self.settings;
        let prompts = (s.system_prompts.iter()).map(|p| (p.name.clone(), p.name.clone())).collect();
        let selector = self.selector(Kind::SystemPrompt, prompts, Some("None"));
        let content = s.system_prompt.as_deref().unwrap_or(&s.system_prompt_default);
        let preview = if content.is_empty() {
            "No system prompt.".to_owned()
        } else {
            content.lines().take(6).collect::<Vec<_>>().join("\n")
        };
        let mut row =
            Row::field("System prompt", preview, Field::new(Target::SystemPrompt, Control::TextArea, json!(content)))
                .kind(Kind::SystemPrompt)
                .overridden(s.system_prompt.is_some());
        let preset = s.system_prompt.is_some().then(|| match s.system_prompt_default.chars().count() {
            0 => "Preset: None".to_owned(),
            count => format!("Preset: {count} characters"),
        });
        let card = (s.card_system_prompt_inserts_own)
            .map(|inserts| if inserts { CARD_INSERTS_SYSTEM_PROMPT } else { CARD_REPLACES_SYSTEM_PROMPT }.to_owned());
        row = row.note_if(notes([preset, card]));
        let mut sections = vec![Section::new("System prompt", vec![selector, row])];
        let templates = (s.context_templates.iter()).map(|name| (name.clone(), name.clone())).collect();
        let mut rows = vec![self.selector(Kind::ContextTemplate, templates, None)];
        for field in &s.context_template_fields {
            rows.extend(
                template_row(Kind::ContextTemplate, &s.context_template, field).with_entries(&field.value.entries),
            );
        }
        sections.push(Section::new("Context template", rows));
        if s.prompt_serialized {
            let templates = (s.instruct_templates.iter()).map(|name| (name.clone(), name.clone())).collect();
            let mut rows = vec![self.selector(Kind::InstructTemplate, templates, None)];
            for field in &s.instruct_template_fields {
                rows.push(template_row(Kind::InstructTemplate, &s.instruct_template, field));
            }
            sections.push(Section::new("Instruct template", rows));
        }
        sections
    }

    fn lore_sections(&self) -> Vec<Section> {
        let s = &self.settings;
        let books = &s.lore_books;
        let options = books.choices.iter().flatten().map(|name| (Value::String(name.clone()), name.clone())).collect();
        let edit = Field::new(Target::LoreBooks, Control::LoreBooks, books.value.clone()).options(options);
        let mut sections =
            vec![Section::top(Row::field("Lore books", books.display.clone(), edit).with_entries(&books.entries))];
        for group in &s.lore_groups {
            let rows = (s.lore_fields.iter()).filter(|field| group.keys.contains(&field.key)).map(lore_row).collect();
            sections.push(Section::new(group.title, rows));
        }
        sections
    }

    fn participant_sections(&self) -> Vec<Section> {
        let s = &self.settings;
        let mut sections = Vec::new();
        for (kind, title, options) in
            [(Kind::Persona, "Persona", &s.personas), (Kind::Character, "Character", &s.characters)]
        {
            let names = options.iter().map(|o| (o.name.clone(), o.name.clone())).collect();
            let mut rows = vec![self.selector(kind, names, None)];
            let owned = (PARTICIPANT_FIELDS.iter().zip(&self.participants)).filter(|((owner, _), _)| *owner == kind);
            for (&(_, key), setting) in owned {
                let field = participant_field(kind, key);
                let preset = setting.overridden.then(|| format!("Preset: {}", truncate(&setting.inherited_display)));
                let edit = Field::new(Target::Participant(kind, key), field.control, setting.value.clone());
                let row =
                    Row::field(field.label(), setting.display.clone(), edit).kind(kind).overridden(setting.overridden);
                rows.push(row.note_if(notes([field.description.map(str::to_owned), preset])));
            }
            sections.push(Section::new(title, rows));
        }
        sections
    }
}

fn reading(endpoint: Option<&EndpointReport>) -> (String, Color) {
    let Some(endpoint) = endpoint else {
        return ("Disconnected — not yet checked".to_owned(), P.error);
    };
    match endpoint.status {
        Status::Connected => ("Connected".to_owned(), P.success),
        Status::Probing => ("Connecting".to_owned(), P.warning),
        _ => (format!("Disconnected — {}", endpoint.cause_message.as_deref().unwrap_or("not yet checked")), P.error),
    }
}

fn sampler_row(kind: Kind, field: &SamplerField<SamplerChatValue>) -> Row {
    let value = &field.value;
    let order = (!field.order.is_empty()).then(|| {
        let entries: Vec<String> =
            (field.order.iter().enumerate()).map(|(index, label)| format!("{index} {label}")).collect();
        format!("a JSON list of: {}", entries.join(", "))
    });
    let default = value.overridden.then(|| format!("Default: {}", truncate(&value.default_display)));
    let edit = Field::new(Target::Sampler(field.key), field.control, value.value.clone())
        .integer(field.integer, field.min, field.max, field.step)
        .options(field::sampler_options(field));
    let row = Row::field(field.label.clone(), value.display.clone(), edit).kind(kind).overridden(value.overridden);
    row.note_if(notes([default, limits(field.min, field.max, field.step), order]))
}

fn lore_row(field: &LoreField<ItemValue>) -> Row {
    let edit = Field::new(Target::LoreSetting(field.key), field.control, field.value.value.clone())
        .integer(field.integer, field.min, field.max, field.step)
        .options(field::choices(&field.options));
    Row::field(field.label.clone(), field.value.display.clone(), edit).note_if(limits(field.min, field.max, field.step))
}

fn template_row(kind: Kind, name: &str, spec: &LibraryField<ItemValue>) -> Row {
    let applies = if spec.text_only {
        Some("Text completions only".to_owned())
    } else if spec.chat_only {
        Some("Chat completions only".to_owned())
    } else {
        None
    };
    let target = Target::Item(kind, name.to_owned(), spec.key.to_owned());
    let edit = Field::new(target, spec.control, spec.value.value.clone()).options(field::choices(&spec.options));
    Row::field(spec.label.clone(), spec.value.display.clone(), edit).kind(kind).note_if(applies)
}
