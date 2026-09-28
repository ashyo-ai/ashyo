
use super::commands::{COMMANDS, description, label};
use super::format::{width, wrap_words};

/// Below it the descriptions read as one word per line, so each key goes on a line of its own.
const MIN_DESCRIPTION_WIDTH: usize = 16;

/// Every binding, and every command where the composer's keys are listed, each its keys and what
/// they do; the newline row worded by whether the terminal tells Shift-Enter from Enter, and
/// `/inspector` by whether the prompt inspector is on.
pub fn entries(enhanced: bool, inspector: bool) -> Vec<(String, String)> {
    let mut newline = "insert newline in composer".to_owned();
    if !enhanced {
        newline.push_str(" (a shift+enter this terminal does not distinguish sends instead)");
    }
    let entry = |keys: &str, description: &str| (keys.to_owned(), description.to_owned());
    let mut entries = vec![
        entry("enter", "send composer message"),
        entry("shift+enter / alt+enter / ctrl+j", &newline),
        entry(
            "up / down (empty composer)",
            "recall what was last sent, newest first; down past the newest empties it again",
        ),
        entry(
            "alt+h (composer focused)",
            "open the history dock on everything sent, newest first with its age; typing narrows it, enter puts the highlighted entry in the composer, esc closes it",
        ),
        entry(
            "ctrl+p (empty composer)",
            "open the model picker, as a bare /model does",
        ),
        entry(
            "/ (first in the message)",
            "open the completion dock on the commands; tab completes, enter runs the highlighted command, esc dismisses it until the next edit",
        ),
    ];
    entries.extend(
        COMMANDS
            .iter()
            .map(|command| (label(command), description(command, inspector).to_owned())),
    );
    entries.extend([
        entry(
            "ctrl+up / ctrl+down",
            "move the focus to the pane above / below: transcript, docked prompt, composer; nothing at either end",
        ),
        entry(
            "typing (picker open)",
            "narrow the chat picker to the chats whose name holds it; enter opens the highlighted chat, or creates one named by it when none is left; backspace widens, esc clears",
        ),
        entry(
            "tab (picker open)",
            "cycle the highlighted chat's actions in the title row, details and delete; enter runs the one shown, esc backs out; delete asks first, where y deletes and n or esc keeps it",
        ),
        entry(
            "tab (tree open)",
            "cycle the turn tree's views: all, assistant-only, labels-only",
        ),
        entry(
            "typing (tree open)",
            "narrow the turn tree to the rows that say it, label included; a turn holding a match opens on it; backspace widens, esc clears",
        ),
        entry(
            "ctrl+l (tree open)",
            "label the highlighted row, so the branch is found again by name; enter saves it, esc cancels",
        ),
        entry(
            "ctrl+f (tree open)",
            "fork the branch down to the highlighted row into a chat of its own and carry on in it; on a folded turn, down to the end of that turn; the original is left where it was",
        ),
        entry(
            "left / right (tree open)",
            "fold the open turn back to its first row, or the highlighted branch away / open the branch again, then the turn",
        ),
        entry(
            "home / end (tree open)",
            "move the turn tree's highlight to its first / last row",
        ),
        entry("ctrl+s", "open chat picker"),
        entry(
            "pageup / pagedown",
            "scroll by a page: the completion dock, the focused settings list, the composer once it holds more rows than it shows, or the focused pane",
        ),
        entry(
            "mouse wheel",
            "scroll whatever is under the pointer: transcript, docked prompt, composer, box, settings list, or completion dock",
        ),
        entry(
            "mouse click",
            "focus the pane under the pointer: transcript, docked prompt, or composer",
        ),
        entry(
            "mouse drag",
            "select text on the transcript or the composer; a click takes a selection down",
        ),
        entry(
            "ctrl+c (selection)",
            "copy the selection, the way it was said rather than the way it wrapped, and take it down; not a press of the quit pair",
        ),
        entry(
            "ctrl+x (composer selection)",
            "cut the selection: copy it and delete it from the composer",
        ),
        entry(
            "ctrl+u / ctrl+r (composer focused)",
            "undo / redo the composer's last step: a word typed, a run of deletions, a paste, a recall; sending the message clears the history",
        ),
        entry(
            "home / end, ctrl+left / ctrl+right (composer)",
            "move the cursor to the line's start / end, or a word back / forward; alt+left / alt+right too, which is what a macOS terminal sends for option+arrow",
        ),
        entry(
            "ctrl+backspace / ctrl+delete (composer)",
            "delete the word before / after the cursor; alt+backspace / alt+delete too; inside a word beginning with a slash, back to the slash",
        ),
        entry(
            "shift+arrows, ctrl+shift+left / ctrl+shift+right (composer)",
            "extend a selection by a character, a line, or a word",
        ),
        entry("ctrl+a (composer)", "select everything in the composer"),
        entry(
            "any other chord (composer)",
            "nothing: readline's chords, ctrl+k, ctrl+w, ctrl+e, and the rest, are unbound, so no chord takes text away unlisted",
        ),
        entry(
            "ctrl+v",
            "paste the system clipboard into the composer from any pane: through the clipboard tool where there is one, otherwise by asking the terminal, which not every terminal allows; the terminal's own paste key always works",
        ),
        entry(
            "shift+up / shift+down",
            "with the transcript focused, jump to the previous / next message and mark it; nothing elsewhere",
        ),
        entry(
            "ctrl+home / ctrl+end",
            "jump the transcript to its first / newest message and mark it, from the composer too; the docked pane to its top / bottom",
        ),
        entry(
            "up / down (transcript focused)",
            "scroll the transcript a row",
        ),
        entry(
            "g / G, home / end (transcript focused)",
            "jump to transcript top / bottom",
        ),
        entry(
            "/ (transcript focused)",
            "search the transcript: enter highlights every match and brings the window to the first; a search for nothing clears the highlights",
        ),
        entry(
            "n / N (transcript focused)",
            "next / previous search match, the one the search is on highlighted in the accent",
        ),
        entry(
            "ctrl+o",
            "open every reasoning block, and fold them again",
        ),
        entry(
            "left / right (transcript focused)",
            "swipe the last reply to its previous / next alternate, generating a new one past the last",
        ),
        entry(
            "tab (transcript focused)",
            "dock the marked message's actions under the transcript: enable or disable, delete, move up or down, edit, edit reasoning, itemization, and on the last reply delete swipe, previous or next swipe, and continue",
        ),
        entry(
            "up / down (actions docked)",
            "move the highlight between the docked actions",
        ),
        entry(
            "tab / enter / esc (actions docked)",
            "highlight the next action / run the highlighted one / close them; a delete asks first, where y deletes and n or esc keeps it",
        ),
        entry(
            "enter / esc (editing a message)",
            "save the message edited in its card / put its text back; the composer's keys edit it",
        ),
        entry(
            "space / shift+up / shift+down / enter (deleting messages)",
            "tick the marked message, or untick it / move the mark and tick every message from the one ticked last to it / delete the ticked messages",
        ),
        entry(
            "esc",
            "close the search, take down a selection, dismiss the completion dock, close a box, leave the selecting of messages, otherwise stop the generation, or with nothing to stop and an empty composer open the turn tree",
        ),
        entry(
            "esc esc",
            "clear the composer when it holds text; when the first press had nothing to close or stop",
        ),
        entry(
            "left / right (empty composer)",
            "swipe the last reply to its previous / next alternate, generating a new one past the last",
        ),
        entry(
            "left / right (settings open)",
            "move the focus between the categories and the highlighted category's rows",
        ),
        entry(
            "up / down, pageup / pagedown (settings open)",
            "move the highlight in the focused list / scroll it by a window, the highlight left where it is",
        ),
        entry(
            "enter (settings open)",
            "change the highlighted row: a switch flips; a choice lists its options in place, up / down moving, enter choosing, esc going back, the theme colors previewed as the highlight moves; the model lists the connection's models, typing narrowing; the model providers list those not yet listed; any other value is edited in its row with the composer's keys, enter saving it and esc putting it back",
        ),
        entry(
            "tab (settings open)",
            "cycle the highlighted row's actions in the title row: a preset's save, save as, rename, and delete, the samplers' reset all and neutralize, the connection's test, a changed value's reset, a model provider's removal; enter runs the one shown, esc backs out; save as and rename ask for the name, delete asks first, where y deletes and n or esc keeps it",
        ),
        entry(
            "tab / enter / esc (unsaved changes)",
            "switching a preset holding unsaved changes asks first: tab cycles discard and switch, save then switch, and cancel; enter answers, esc cancels",
        ),
        entry("esc (settings open)", "close the settings"),
        entry("up / down, k / j (library)", "select the previous / next row"),
        entry(
            "left / right, h / l, tab / shift+tab (library)",
            "move between the kinds, the items, and the fields",
        ),
        entry(
            "enter / m (library)",
            "open the selected kind or item, or edit the selected field / pick its model or add a model provider",
        ),
        entry(
            "n / i / r / x (library)",
            "new item / import a character card / rename the item / delete it",
        ),
        entry(
            "enter / esc (prompt inspector)",
            "send the prompt shown / cancel the generation",
        ),
        entry(
            "tab (prompt itemization)",
            "the next view: overview, breakdown, prompt as sent; up / down and enter move through and open the breakdown's items",
        ),
        entry(
            "up / down, home / end (prompt inspector, prompt itemization)",
            "scroll a row / to the top or the bottom",
        ),
        entry("q / esc (library)", "close the box"),
        entry(
            "enter / esc (text prompt)",
            "save the text / cancel; typing narrows a list of options, up / down select one",
        ),
        entry("y / n (question)", "yes / no"),
        entry(
            "ctrl+c ctrl+c",
            "quit ashyo, twice within 500ms; with a generation running a docked prompt asks first, where y quits and n or esc keeps it running",
        ),
    ]);
    entries
}

/// The key help's lines at `width` columns: the keys in a column as wide as the widest label and
/// each description wrapped beside them, or each label on a line of its own over its description
/// indented two when that leaves the descriptions too narrow.
pub fn lines(width: usize, enhanced: bool, inspector: bool) -> Vec<String> {
    let width = width.max(1);
    let entries = entries(enhanced, inspector);
    let key_width = entries.iter().map(|(keys, _)| self::width(keys)).max();
    let key_width = key_width.unwrap_or(0);
    let gap = 2;
    let description_width = width.saturating_sub(key_width + gap);
    let mut lines = Vec::new();
    if description_width < MIN_DESCRIPTION_WIDTH {
        for (keys, description) in &entries {
            lines.extend(wrap_words(keys, width));
            for line in wrap_words(description, width.saturating_sub(2).max(1)) {
                lines.push(format!("  {line}"));
            }
        }
        return lines;
    }
    for (keys, description) in &entries {
        for (i, line) in wrap_words(description, description_width)
            .into_iter()
            .enumerate()
        {
            let key = if i == 0 { keys.as_str() } else { "" };
            let pad = " ".repeat(key_width + gap - self::width(key));
            lines.push(format!("{key}{pad}{line}"));
        }
    }
    lines
}
