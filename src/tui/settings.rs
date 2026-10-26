use std::borrow::Cow;

use ashyo::chat::Setting;
use ashyo::config::{Kind, Protocol, ProviderKey};
use ashyo::runtime::{self, Runtime};
use ashyo::view::{
    ChatSettings, ChatValue, Control, CredentialRow, ItemValue, LibraryField, ViewField, setting_value, ui_values,
    ungrouped,
};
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

pub const API_KEY: &str = "API key";

pub const SAVED_KEY: &str = "Saved key";

pub const NO_KEY: &str = "No key";

pub const KEY_NOTE: &str = "Saved to the account in auth.json; a blank key removes it.";

pub const CREDENTIAL: &str = "Credential";

pub const NO_ACCOUNT: &str = "No account is chosen; choose or add one to hold a credential.";

pub const FIRST_RUN: &str = "Set up a connection to start chatting.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
pub enum Category {
    General,
    Appearance,
    Connection,
    Samplers,
    Prompt,
    Participants,
    Lore,
}

pub const CATEGORIES: [Category; 7] = [
    Category::General,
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

pub struct Settings {
    pub chat_id: Option<String>,
    pub view: ChatSettings,
    pub descriptions: [ChatValue; 2],
    pub ui: Vec<ViewField<ItemValue>>,
    pub verdict: Option<Result<(), String>>,
    pub testing: Option<u64>,
}

type Read = (ChatSettings, [ChatValue; 2], Vec<ViewField<ItemValue>>);

fn read(runtime: &Runtime, chat_id: Option<&str>) -> runtime::Result<Read> {
    let config = runtime.config();
    let settings = match chat_id {
        Some(id) => runtime.chat_settings(id),
        None => runtime.default_settings(),
    }?;
    let description = |kind: Kind| -> runtime::Result<ChatValue> {
        let setting: Setting = match chat_id {
            Some(id) => runtime.with_chat(id, |chat| chat.state.setting(&config, kind, "description"))??,
            None => (config.defaults).setting(&config, kind, "description")?,
        };
        Ok(setting_value(setting, Control::TextArea))
    };
    let descriptions = [description(Kind::Persona)?, description(Kind::Character)?];
    Ok((settings, descriptions, ui_values(&config.ui.values())))
}

fn without_learned(settings: &ChatSettings) -> ChatSettings {
    let mut settings = settings.clone();
    settings.connection.iter_mut().for_each(|group| group.fields.retain(|field| field.key != "context_size"));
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
        let (settings, descriptions, ui) = read(runtime, chat_id.as_deref())?;
        Ok(Board::new(Settings { chat_id, view: settings, descriptions, ui, verdict: None, testing: None }))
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
        CATEGORIES[index] != Category::Samplers || self.view.connection_protocol.is_some()
    }

    fn sections(&self, index: usize) -> Vec<Section> {
        match CATEGORIES[index] {
            category @ (Category::General | Category::Appearance) => vec![Section::top(self.ui_rows(category))],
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
        self.view.connection_provider
    }

    fn chat_id(&self) -> Option<&str> {
        self.chat_id.as_deref()
    }

    fn refresh(&mut self, runtime: &Runtime) -> Reread {
        let (settings, descriptions, ui) = match read(runtime, self.chat_id.as_deref()) {
            Ok(read) => read,
            Err(error) => return Reread::Nothing(error),
        };
        if settings != self.view {
            self.verdict = None;
            if self.testing.is_some() && without_learned(&settings) != without_learned(&self.view) {
                self.testing = None;
            }
        }
        self.view = settings;
        self.descriptions = descriptions;
        self.ui = ui;
        Reread::Cleanly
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

    fn testing(&mut self) -> Option<&mut Option<u64>> {
        Some(&mut self.testing)
    }

    fn judge(&mut self, verdict: Result<(), String>) {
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
        let s = &self.view;
        Some(match category {
            Category::General | Category::Appearance | Category::Lore => return None,
            Category::Connection => self.changes(Kind::Connection),
            Category::Samplers => (s.connection_protocol).map_or(0, |protocol| self.changes(Kind::samplers(protocol))),
            Category::Prompt => self.changes(Kind::SystemPrompt),
            Category::Participants => self.changes(Kind::Persona) + self.changes(Kind::Character),
        })
    }

    fn ui_rows(&self, category: Category) -> Vec<Row> {
        (self.ui.iter())
            .filter(|spec| spec.category == Some(category.name()))
            .map(|spec| {
                let options = field::choices(&spec.options);
                let row = Row::of(Target::Ui(spec.key), spec, &spec.value.value, &spec.value.display, options);
                row.note(spec.description.unwrap_or_default())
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
                if !self.view.samplers.is_empty() {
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
        let s = &self.view;
        match kind {
            Kind::Connection => s.connection_preset.clone(),
            Kind::ChatCompletions | Kind::TextCompletions => s.sampler_preset.clone(),
            Kind::SystemPrompt => s.system_prompt_preset.clone(),
            Kind::ContextTemplate => Some(s.context_template.clone()),
            Kind::InstructTemplate => Some(s.instruct_template.clone()),
            Kind::Persona => Some(s.persona.clone()),
            Kind::Character => Some(s.character.clone()),
            Kind::LoreBook => None,
        }
    }

    fn changes(&self, kind: Kind) -> usize {
        let s = &self.view;
        match kind {
            Kind::Connection => {
                let fields = ungrouped(&s.connection);
                let (provider, protocol) = self.route_overridden();
                fields.filter(|field| field.value.overridden).count() + usize::from(provider) + usize::from(protocol)
            }
            Kind::ChatCompletions | Kind::TextCompletions => {
                ungrouped(&s.samplers).filter(|field| field.value.overridden).count()
            }
            Kind::SystemPrompt => usize::from(s.system_prompt.is_some()),
            Kind::ContextTemplate | Kind::InstructTemplate | Kind::LoreBook => 0,
            Kind::Persona => usize::from(self.descriptions[0].overridden),
            Kind::Character => usize::from(self.descriptions[1].overridden),
        }
    }

    fn route_overridden(&self) -> (bool, bool) {
        let s = &self.view;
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
        let s = &self.view;
        let presets = (s.connection_presets.iter())
            .map(|p| {
                let label = format!("{} · {} · {}", p.name, p.provider.label(), p.protocol.label());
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
            provider = provider.note(format!("Inherits: {}", preset.provider.label()));
        }
        let mut route = vec![provider];
        if let Some(protocol) = s.connection_protocol {
            let edit = Field::new(Target::Protocol, Control::Enum, json!(protocol))
                .options(field::choices(&s.connection_protocols));
            let mut row =
                Row::field("Protocol", protocol.label(), edit).kind(Kind::Connection).overridden(protocol_overridden);
            if let Some(preset) = preset.filter(|_| protocol_overridden) {
                row = row.note(format!("Inherits: {}", preset.protocol.label()));
            }
            route.push(row);
        }
        sections.push(Section::new("Route", route));
        for group in &s.connection {
            let mut rows = Vec::new();
            for field in &group.fields {
                let value = &field.value;
                let inherited = value.overridden.then(|| format!("Inherits: {}", truncate(&value.base_display)));
                let hint = (field.control == Control::MultiSelect).then(|| {
                    let labels: Vec<&str> = field.options.iter().map(|option| option.label).collect();
                    format!("one per line, of: {}", labels.join(", "))
                });
                let options = field::choices(&field.options);
                let row = Row::of(Target::Connection(field.key), field, &value.value, &value.display, options);
                let row = row.kind(Kind::Connection).overridden(value.overridden);
                rows.push(row.note_if(notes([inherited, limits(field), hint])));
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
            (None, None) => ("Not tested".to_owned(), P.muted),
        };
        let runs = self.testing.is_none().then_some(Action::TestConnection);
        sections.push(Section::new("Test", vec![Row::info("Connection", connected).color(color).runs(runs)]));
        sections
    }

    fn credential_row(&self) -> Option<Row> {
        let s = &self.view;
        let provider = s.connection_provider?;
        Some(match s.connection_credential.as_ref()? {
            CredentialRow::Known { account, has_key } => {
                let target = Target::Credential(provider, account.clone());
                let shown = if *has_key { SAVED_KEY } else { NO_KEY };
                let edit = Field::new(target, Control::Secret, Value::Null);
                Row::field(API_KEY, shown, edit).note(KEY_NOTE)
            }
            CredentialRow::NoAccount => Row::info(CREDENTIAL, "None").note(NO_ACCOUNT),
            CredentialRow::UnknownAccount(account) => Row::info(CREDENTIAL, "Unknown account")
                .note(format!("{} has no account named {account}; choose another or add it.", provider.label())),
        })
    }

    fn sampler_sections(&self) -> Vec<Section> {
        let s = &self.view;
        let Some(protocol) = s.connection_protocol else {
            return vec![Section::new("Select a provider to set its samplers.", Vec::new())];
        };
        let kind = Kind::samplers(protocol);
        let presets = (s.sampler_presets.iter()).map(|name| (name.clone(), name.clone())).collect();
        let preset = self.selector(kind, presets, Some("None"));
        let mut sections = vec![Section::new(format!("Preset ({})", protocol.label()), vec![preset])];
        for group in &s.samplers {
            let mut rows = Vec::new();
            for field in &group.fields {
                rows.push(sampler_row(kind, field));
                if field.key == "banned_tokens" {
                    let bans = &s.global_banned_tokens;
                    let edit = Field::new(Target::GlobalBans, Control::BannedTokens, bans.value.clone());
                    rows.push(
                        Row::field("Global bans", bans.display.clone(), edit)
                            .note("applied under every text-completions sampler preset"),
                    );
                }
            }
            sections.push(Section::new(group.title, rows));
        }
        sections
    }

    fn prompt_sections(&self) -> Vec<Section> {
        let s = &self.view;
        let prompts = (s.system_prompts.iter()).map(|name| (name.clone(), name.clone())).collect();
        let selector = self.selector(Kind::SystemPrompt, prompts, Some("None"));
        let content = s.system_prompt.as_deref().unwrap_or(&s.system_prompt_default);
        let preview = if content.is_empty() {
            "No system prompt.".to_owned()
        } else {
            content.lines().take(6).collect::<Vec<_>>().join("\n")
        };
        let preset = s.system_prompt.is_some().then(|| match s.system_prompt_default.chars().count() {
            0 => "Preset: None".to_owned(),
            count => format!("Preset: {count} characters"),
        });
        let row =
            Row::field("System prompt", preview, Field::new(Target::SystemPrompt, Control::TextArea, json!(content)))
                .kind(Kind::SystemPrompt)
                .overridden(s.system_prompt.is_some())
                .note_if(preset);
        let mut sections = vec![Section::new("System prompt", vec![selector, row])];
        let templates = (s.context_templates.iter()).map(|name| (name.clone(), name.clone())).collect();
        let mut rows = vec![self.selector(Kind::ContextTemplate, templates, None)];
        for field in &s.context_template_fields {
            rows.extend(
                template_row(Kind::ContextTemplate, &s.context_template, field).with_entries(&field.value.entries),
            );
        }
        sections.push(Section::new("Context template", rows));
        if s.connection_protocol == Some(Protocol::TextCompletions) {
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
        let s = &self.view;
        let books = &s.lore_books;
        let options = books.choices.iter().flatten().map(|name| (Value::String(name.clone()), name.clone())).collect();
        let edit = Field::new(Target::LoreBooks, Control::LoreBooks, books.value.clone()).options(options);
        let mut sections =
            vec![Section::top(Row::field("Lore books", books.display.clone(), edit).with_entries(&books.entries))];
        for group in &s.lore_settings {
            sections.push(Section::new(group.title, group.fields.iter().map(lore_row).collect()));
        }
        sections
    }

    fn participant_sections(&self) -> Vec<Section> {
        let s = &self.view;
        let participants = [(Kind::Persona, "Persona", &s.personas), (Kind::Character, "Character", &s.characters)];
        let mut sections = Vec::new();
        for ((kind, title, options), setting) in participants.into_iter().zip(&self.descriptions) {
            let names = options.iter().map(|name| (name.clone(), name.clone())).collect();
            let preset = setting.overridden.then(|| format!("Preset: {}", truncate(&setting.base_display)));
            let edit = Field::new(Target::Participant(kind), Control::TextArea, setting.value.clone());
            let row =
                Row::field("Description", setting.display.clone(), edit).kind(kind).overridden(setting.overridden);
            sections.push(Section::new(title, vec![self.selector(kind, names, None), row.note_if(preset)]));
        }
        sections
    }
}

fn sampler_row(kind: Kind, field: &ViewField<ChatValue>) -> Row {
    let value = &field.value;
    let default = value.overridden.then(|| format!("Default: {}", truncate(&value.base_display)));
    let row = Row::of(Target::Sampler(field.key), field, &value.value, &value.display, field::sampler_options(field));
    row.kind(kind).overridden(value.overridden).note_if(notes([default, limits(field)]))
}

fn lore_row(field: &ViewField<ItemValue>) -> Row {
    let (value, options) = (&field.value, field::choices(&field.options));
    Row::of(Target::LoreSetting(field.key), field, &value.value, &value.display, options).note_if(limits(field))
}

fn template_row(kind: Kind, name: &str, spec: &LibraryField<ItemValue>) -> Row {
    let applies = spec.extra.map(|protocol| match protocol {
        Protocol::TextCompletions => "Text completions only".to_owned(),
        Protocol::ChatCompletions => "Chat completions only".to_owned(),
    });
    let target = Target::Item(kind, name.to_owned(), spec.key.to_owned());
    let row = Row::of(target, spec, &spec.value.value, &spec.value.display, field::choices(&spec.options));
    row.kind(kind).note_if(notes([spec.description.map(str::to_owned), applies]))
}
