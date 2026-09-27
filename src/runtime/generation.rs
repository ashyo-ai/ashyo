
use crate::chat::{Chat, ModelMessage, Result, Timestamp};
use crate::config::{Config, Protocol};
use crate::context::Snapshot;
use crate::transport::Delta;

/// Splits streamed text into content and the reasoning between the instruct template's
/// reasoning prefix and suffix, holding back the end of a chunk that may begin a delimiter until
/// the next chunk tells.
#[derive(Debug, Default)]
struct ReasoningParser {
    in_reasoning: bool,
    /// The held-back end of the last chunk.
    partial_delimiter: String,
    /// The reasoning prefix and suffix, when the parser splits.
    delimiters: Option<(String, String)>,
}

/// The bytes at the end of `buffer` that begin `delimiter`, fewer than all of it: the most that
/// fit, or none.
fn partial_delimiter_length(buffer: &str, delimiter: &str) -> usize {
    let most = buffer.len().min(delimiter.len().saturating_sub(1));
    (1..=most)
        .rev()
        .find(|&n| {
            delimiter.is_char_boundary(n) && buffer.as_bytes().ends_with(&delimiter.as_bytes()[..n])
        })
        .unwrap_or(0)
}

impl ReasoningParser {
    /// A parser splitting by the reasoning prefix and suffix of the instruct template `chat`
    /// selects, when its connection speaks text completions and both are set; otherwise one
    /// that does not split.
    fn new(chat: &Chat, config: &Config) -> Result<ReasoningParser> {
        let mut parser = ReasoningParser::default();
        if chat.protocol(config) == Some(Protocol::TextCompletions) {
            let template = chat.instruct_template(config)?;
            let (prefix, suffix) = (&template.reasoning_prefix, &template.reasoning_suffix);
            if !prefix.is_empty() && !suffix.is_empty() {
                parser.delimiters = Some((prefix.clone(), suffix.clone()));
            }
        }
        Ok(parser)
    }

    /// The content and reasoning of `text`, following what earlier chunks held back.
    fn split(&mut self, text: &str) -> (String, String) {
        let Some((prefix, suffix)) = &self.delimiters else {
            return (text.to_owned(), String::new());
        };
        let mut buffer = std::mem::take(&mut self.partial_delimiter) + text;
        let (mut content, mut reasoning) = (String::new(), String::new());
        loop {
            let (delimiter, sink) = if self.in_reasoning {
                (suffix, &mut reasoning)
            } else {
                (prefix, &mut content)
            };
            if let Some(position) = buffer.find(delimiter.as_str()) {
                sink.push_str(&buffer[..position]);
                buffer.drain(..position + delimiter.len());
                self.in_reasoning = !self.in_reasoning;
            } else {
                let hold = buffer.len() - partial_delimiter_length(&buffer, delimiter);
                sink.push_str(&buffer[..hold]);
                self.partial_delimiter = buffer.split_off(hold);
                return (content, reasoning);
            }
        }
    }

    /// The held-back text as content, or as reasoning inside the delimiters, once no chunk
    /// follows; none when nothing is held back.
    fn flush(&mut self) -> Option<(String, String)> {
        if self.partial_delimiter.is_empty() {
            return None;
        }
        let held = std::mem::take(&mut self.partial_delimiter);
        Some(if self.in_reasoning {
            (String::new(), held)
        } else {
            (held, String::new())
        })
    }
}

/// Seconds from `earlier` to `later`.
fn seconds_between(later: Timestamp, earlier: Timestamp) -> f64 {
    later.0.duration_since(earlier.0).as_secs_f64()
}

/// What one request of a generation tracks as its deltas arrive.
#[derive(Debug)]
pub(super) struct GenerationState {
    content_duration_base: f64,
    reasoning_duration_base: f64,
    completion_tokens_base: u64,
    /// The reasoning tokens the message held before this request.
    pub(super) reasoning_tokens_base: u64,
    /// When the first text arrived.
    generation_start: Option<Timestamp>,
    /// When the first content after reasoning arrived.
    reasoning_end: Option<Timestamp>,
    seen_reasoning: bool,
    parser: ReasoningParser,
}

impl GenerationState {
    /// The state of a request generating in `chat` under `config`, from nothing.
    pub(super) fn new(chat: &Chat, config: &Config) -> Result<GenerationState> {
        Ok(GenerationState {
            content_duration_base: 0.0,
            reasoning_duration_base: 0.0,
            completion_tokens_base: 0,
            reasoning_tokens_base: 0,
            generation_start: None,
            reasoning_end: None,
            seen_reasoning: false,
            parser: ReasoningParser::new(chat, config)?,
        })
    }

    /// Grow from what `message` already holds, as continuing it does.
    pub(super) fn seed(&mut self, message: &ModelMessage) {
        self.content_duration_base = message.content_duration;
        self.reasoning_duration_base = message.reasoning_duration;
        self.completion_tokens_base = message.completion_tokens;
        self.reasoning_tokens_base = message.reasoning_tokens;
    }

    /// Set `message`'s durations as of `now`: the bases, grown once text arrived by the time
    /// spent reasoning, until the content followed it, and the time spent on content since.
    fn update_durations(&self, message: &mut ModelMessage, now: Timestamp) {
        let mut content = self.content_duration_base;
        let mut reasoning = self.reasoning_duration_base;
        match (self.generation_start, self.reasoning_end) {
            (None, _) => {}
            (Some(start), Some(end)) => {
                content += seconds_between(now, end);
                reasoning += seconds_between(end, start);
            }
            (Some(start), None) if self.seen_reasoning => {
                reasoning += seconds_between(now, start);
            }
            (Some(start), None) => content += seconds_between(now, start),
        }
        message.content_duration = content;
        message.reasoning_duration = reasoning;
    }

    /// Time the chunk of `content` and `reasoning` arriving now: the first text starts the
    /// generation and is when the reply was received, unless the message already was; the
    /// first content after reasoning ends the reasoning.
    fn time_chunk(&mut self, message: &mut ModelMessage, content: &str, reasoning: &str) {
        let now = Timestamp::now();
        if self.generation_start.is_none() && !(content.is_empty() && reasoning.is_empty()) {
            self.generation_start = Some(now);
            message.reply_received_time.get_or_insert(now);
        }
        if !reasoning.is_empty() {
            self.seen_reasoning = true;
        }
        if !content.is_empty() && self.seen_reasoning && self.reasoning_end.is_none() {
            self.reasoning_end = Some(now);
        }
        self.update_durations(message, now);
    }

    /// Apply `delta` to `message` and to the `snapshot` it was generated from: its content split
    /// from reasoning when the parser splits, its finish reason, its counts grown from the
    /// bases, and what the backend reports serving; its text appended and timed. Returns the
    /// content and reasoning appended, none when the delta adds no text.
    pub(super) fn apply_delta(
        &mut self,
        message: &mut ModelMessage,
        snapshot: &mut Snapshot,
        delta: &Delta,
    ) -> Option<(String, String)> {
        let (content, reasoning) = if self.parser.delimiters.is_some() {
            self.parser.split(&delta.content)
        } else {
            (delta.content.clone(), delta.reasoning.clone())
        };
        if let Some(reason) = &delta.finish_reason {
            message.finish_reason = Some(reason.clone());
        }
        if delta.completion_tokens > 0 {
            message.completion_tokens = self.completion_tokens_base + delta.completion_tokens;
        }
        if delta.reasoning_tokens > 0 {
            message.reasoning_tokens = self.reasoning_tokens_base + delta.reasoning_tokens;
        }
        if delta.prompt_tokens > 0 {
            snapshot.backend_count = i64::try_from(delta.prompt_tokens).ok();
        }
        let named = |name: &Option<String>| name.clone().filter(|name| !name.is_empty());
        if let Some(model) = named(&delta.model) {
            snapshot.served_model = Some(model);
        }
        if let Some(provider) = named(&delta.provider) {
            snapshot.served_provider = Some(provider);
        }
        if content.is_empty() && reasoning.is_empty() {
            return None;
        }
        message.content.push_str(&content);
        message.reasoning.push_str(&reasoning);
        self.time_chunk(message, &content, &reasoning);
        Some((content, reasoning))
    }

    /// Append the text the parser held back to `message`, once the stream ended. Returns the
    /// content and reasoning appended, none when nothing was held back.
    pub(super) fn flush(&mut self, message: &mut ModelMessage) -> Option<(String, String)> {
        let (content, reasoning) = self.parser.flush()?;
        message.content.push_str(&content);
        message.reasoning.push_str(&reasoning);
        Some((content, reasoning))
    }

    /// Settle `message`'s times once its generation ended: the reply was received when the
    /// generation started, unless it already was, and the durations run to now.
    pub(super) fn finish(&self, message: &mut ModelMessage) {
        if message.reply_received_time.is_none() {
            message.reply_received_time = self.generation_start;
        }
        self.update_durations(message, Timestamp::now());
    }
}
