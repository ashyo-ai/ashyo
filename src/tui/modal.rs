//! The modals: a prompt for text, a confirmation, a picker, and the choice switching an item
//! with unsaved changes offers; their keys and how they draw over the screen.

use ashyo::view::Control;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap};
use serde_json::Value;

use super::app::{Action, Modal, Submit};
use super::theme::P;

/// What `text` submitted by `submit` asks for; a value its field refuses is an error.
fn submitted(submit: Submit, text: String) -> Result<Action, String> {
    Ok(match submit {
        Submit::Search => Action::Search(text),
        Submit::RenameChat(id) => Action::RenameChat(id, text),
        Submit::Field(field) => Action::Set(field.target.clone(), field.parse(&text)?),
        Submit::EditMessage(id) => Action::EditMessage(id, text),
        Submit::EditReasoning(id) => Action::EditReasoning(id, text),
        Submit::SavePresetAs(kind) => Action::SavePresetAs(kind, text),
        Submit::RenamePreset(kind, name) => Action::RenamePreset(kind, name, text),
        Submit::NewItem(kind) => Action::NewItem(kind, text),
        Submit::ImportCard => Action::ImportCard(text),
    })
}

/// The options of a picker whose label holds `filter`, ignoring case.
pub fn matching<'a>(options: &'a [(Value, String)], filter: &str) -> Vec<&'a (Value, String)> {
    let filter = filter.to_lowercase();
    options
        .iter()
        .filter(|(_, label)| label.to_lowercase().contains(&filter))
        .collect()
}

/// Apply `key` to `modal`: the modal as it is after, if still open, and what it asks for.
pub fn handle_key(modal: Modal, key: KeyEvent) -> (Option<Modal>, Option<Action>) {
    match modal {
        Modal::Prompt {
            title,
            mut editor,
            submit,
            error,
        } => match key.code {
            KeyCode::Esc => (None, None),
            KeyCode::Enter if key.modifiers.is_empty() => {
                match submitted(submit.clone(), editor.text().to_owned()) {
                    Ok(action) => (None, Some(action)),
                    Err(message) => (
                        Some(Modal::Prompt {
                            title,
                            editor,
                            submit,
                            error: Some(message),
                        }),
                        None,
                    ),
                }
            }
            _ => {
                editor.handle_key(key);
                (
                    Some(Modal::Prompt {
                        title,
                        editor,
                        submit,
                        error,
                    }),
                    None,
                )
            }
        },
        Modal::Confirm { action, .. } if key.code == KeyCode::Char('y') => (None, Some(action)),
        Modal::Confirm { .. } if matches!(key.code, KeyCode::Char('n') | KeyCode::Esc) => {
            (None, None)
        }
        modal @ Modal::Confirm { .. } => (Some(modal), None),
        Modal::Pick {
            title,
            options,
            mut filter,
            mut cursor,
            target,
        } => {
            let count = matching(&options, filter.text()).len();
            match key.code {
                KeyCode::Esc => return (None, None),
                KeyCode::Enter => {
                    let chosen = matching(&options, filter.text())
                        .get(cursor)
                        .map(|(value, _)| value.clone());
                    return (None, chosen.map(|value| Action::Set(target, value)));
                }
                KeyCode::Up => cursor = cursor.saturating_sub(1),
                KeyCode::Down => cursor = (cursor + 1).min(count.saturating_sub(1)),
                _ => {
                    if filter.handle_key(key).is_some() {
                        cursor = 0;
                    }
                }
            }
            (
                Some(Modal::Pick {
                    title,
                    options,
                    filter,
                    cursor,
                    target,
                }),
                None,
            )
        }
        Modal::Switch {
            kind,
            name,
            savable,
        } => match key.code {
            KeyCode::Char('d') => (None, Some(Action::Select(kind, name, true))),
            KeyCode::Char('s') if savable => (None, Some(Action::SaveThenSelect(kind, name))),
            KeyCode::Esc => (None, None),
            _ => (
                Some(Modal::Switch {
                    kind,
                    name,
                    savable,
                }),
                None,
            ),
        },
    }
}

/// A box of `width` and `height` centered in `area`, cleared.
fn centered(frame: &mut Frame, area: Rect, width: u16, height: u16) -> Rect {
    let [area] = Layout::horizontal([Constraint::Length(width.min(area.width))])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    frame.render_widget(Clear, area);
    area
}

/// Draw `modal` over `area`.
pub fn render(frame: &mut Frame, area: Rect, modal: &Modal) {
    let width = area.width.saturating_sub(8).clamp(20, 90);
    match modal {
        Modal::Prompt {
            title,
            editor,
            error,
            submit,
        } => {
            let inner_width = width.saturating_sub(2) as usize;
            let rows = editor.rows(inner_width) + usize::from(error.is_some());
            let height = (rows as u16 + 2).clamp(3, area.height);
            let area = centered(frame, area, width, height);
            let visible = height.saturating_sub(2) as usize;
            let scroll = (editor.cursor_row(inner_width) + 1).saturating_sub(visible);
            let secret = matches!(submit, Submit::Field(field) if field.control == Control::Secret);
            let mut text = editor.view(secret);
            if let Some(error) = error {
                text.lines.push(Line::from(error.as_str()).fg(P.error));
            }
            let block = Block::bordered()
                .title(title.as_str())
                .title_bottom(" Enter save · Alt+Enter newline · Esc cancel ");
            frame.render_widget(
                Paragraph::new(text)
                    .block(block)
                    .wrap(Wrap { trim: false })
                    .scroll((scroll as u16, 0)),
                area,
            );
        }
        Modal::Confirm { text, detail, .. } => {
            let mut lines = vec![Line::from(text.as_str()).bold()];
            lines.extend(detail.iter().map(|detail| Line::from(detail.as_str())));
            lines.push(Line::from("y Yes · n No").fg(P.muted));
            let area = centered(frame, area, width, lines.len() as u16 + 2);
            frame.render_widget(
                Paragraph::new(Text::from(lines))
                    .block(Block::bordered())
                    .wrap(Wrap { trim: false }),
                area,
            );
        }
        Modal::Pick {
            title,
            options,
            filter,
            cursor,
            ..
        } => {
            let shown = matching(options, filter.text());
            let height = (shown.len() as u16 + 4).clamp(5, area.height.saturating_sub(2));
            let area = centered(frame, area, width, height);
            let block = Block::bordered()
                .title(title.as_str())
                .title_bottom(" type to filter · Enter choose · Esc cancel ");
            let inner = block.inner(area);
            frame.render_widget(block, area);
            let [filter_area, list_area] =
                Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
            frame.render_widget(
                Paragraph::new(filter.view(false)).style(Style::new().fg(P.muted)),
                filter_area,
            );
            let items: Vec<ListItem> = shown
                .iter()
                .map(|(_, label)| ListItem::new(label.as_str()))
                .collect();
            let empty = items.is_empty();
            let list = List::new(items)
                .highlight_symbol("> ")
                .highlight_style(Style::new().reversed());
            let mut state = ListState::default().with_selected((!empty).then_some(*cursor));
            frame.render_stateful_widget(list, list_area, &mut state);
        }
        Modal::Switch { name, savable, .. } => {
            let name = name.as_deref().unwrap_or("None");
            let text = if *savable {
                format!(
                    "Switching to {name} will discard the current changes unless you save them first."
                )
            } else {
                format!(
                    "Switching to {name} will discard the current changes. No selected item to save into."
                )
            };
            let keys = if *savable {
                "d Discard and switch · s Save then switch · Esc Cancel"
            } else {
                "d Discard and switch · Esc Cancel"
            };
            let area = centered(frame, area, width, 6);
            frame.render_widget(
                Paragraph::new(Text::from(vec![
                    Line::from(text),
                    Line::from(keys).fg(P.muted),
                ]))
                .block(Block::bordered().title("Unsaved changes"))
                .wrap(Wrap { trim: false }),
                area,
            );
        }
    }
}
