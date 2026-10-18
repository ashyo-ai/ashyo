use std::cmp::Reverse;
use std::ops::Range;

use log::{Level, debug, log_enabled};
use uuid::Uuid;

use crate::chat::{Chat, Error, Message, Records, Result, Turn};
use crate::config::{Config, PromptPostProcessing};
use crate::prompt::{Candidate, CandidateKind, Inputs, Macros, OutletFeed, Role};
use crate::rules::Rules;

use super::{
    Budget, Collector, Estimator, EvictionPolicy, EvictionRun, EvictionStrategy, LoreRolls, Method, Overhead,
    ParityDeltas, RejectionKind, Replan, RequestType, SkippedEntry, Snapshot, Transcript, estimate_token_weight,
    freeze_context_budget, measure_token_weight, read_timed_effects,
};

pub const MAX_PREFLIGHT_PASSES: usize = 8;

const FIRST_REVEAL: usize = 64;

struct Window {
    fixed: usize,
    first: usize,
    pinned: [Option<usize>; 2],
}

impl Window {
    fn position(&self, index: usize) -> Option<usize> {
        match index {
            0 => Some(self.fixed),
            _ if index >= self.first => Some(self.fixed + 1 + index - self.first),
            _ => None,
        }
    }

    fn index(&self, position: usize) -> Option<usize> {
        match position.checked_sub(self.fixed)? {
            0 => Some(0),
            offset => Some(self.first + offset - 1),
        }
    }

    fn pins(&self, index: usize) -> bool {
        self.pinned.contains(&Some(index))
    }
}

type Envelopes = Vec<(Role, String, Option<i64>)>;

fn find_last_chat_message(candidates: &[Candidate], role: Role) -> Option<usize> {
    candidates.iter().rposition(|item| item.kind == CandidateKind::ChatMessage && item.role == role)
}

fn collect_droppable_context_items(snapshot: &Snapshot) -> Vec<usize> {
    let candidates = &snapshot.plan.candidates;
    let pinned = find_last_chat_message(candidates, Role::User);
    let continued = match snapshot.request_type {
        RequestType::CompletionContinue => find_last_chat_message(candidates, Role::Assistant),
        RequestType::Completion | RequestType::CompletionSwipe | RequestType::Sysgen => None,
    };
    let mut droppable: Vec<usize> = (0..candidates.len())
        .filter(|&index| candidates[index].kind.is_evictable() && Some(index) != pinned && Some(index) != continued)
        .collect();
    droppable.sort_by_key(|&index| drop_order(&candidates[index]));
    droppable
}

fn drop_order(item: &Candidate) -> (bool, i32, Reverse<usize>) {
    let merged = item.lore.as_ref().map_or(0, |lore| lore.merge_position);
    (item.kind.outlives_history(), item.priority, Reverse(merged))
}

fn record_lost_outlets(snapshot: &mut Snapshot) {
    let selected = snapshot.plan.selected_items();
    let inputs = &snapshot.inputs;
    let mut kept: Vec<&OutletFeed> = selected.iter().flat_map(|item| &item.outlets).collect();
    kept.extend(inputs.head_outlets(&selected).into_iter().map(|(_, feed)| feed));
    let fed = (snapshot.plan.candidates.iter().flat_map(|item| &item.outlets))
        .chain(inputs.prefix_outlets.iter().flat_map(|(_, feeds)| feeds));
    let mut lost: Vec<&OutletFeed> = Vec::new();
    for feed in fed {
        if !kept.contains(&feed) && !lost.contains(&feed) {
            lost.push(feed);
        }
    }
    let lost: Vec<SkippedEntry> = lost.into_iter().map(SkippedEntry::lost).collect();
    snapshot.lore.skipped.extend(lost);
}

fn estimate_of(snapshot: &Snapshot, position: usize) -> i64 {
    snapshot.plan.candidates[position].estimate.value.unwrap_or(0)
}

fn extend_context_eviction(candidates: &[Candidate], droppable: &[usize], drop_count: usize, over: i64) -> usize {
    let mut shed = 0;
    let mut index = drop_count;
    while index < droppable.len() && shed < over {
        shed += candidates[droppable[index]].estimate.value.unwrap_or(0);
        index += 1;
    }
    index
}

fn check_context_plan_fits(snapshot: &Snapshot, budget: &Budget) -> Result<()> {
    let Some(measured) = &snapshot.measured_count else {
        return Ok(());
    };
    let used = measured.value.unwrap_or(0);
    let limit = if measured.method == Method::TokenCount { budget.effective } else { budget.effective + budget.margin };
    if used > limit {
        return Err(Error::PromptOverBudget { used, limit });
    }
    Ok(())
}

impl Estimator<'_> {
    fn refresh_context_row_estimates(&self, snapshot: &mut Snapshot) {
        if snapshot.inputs.rows.is_empty() {
            return;
        }
        let selected = snapshot.plan.selected_items();
        for (position, &index) in snapshot.plan.selected.iter().enumerate() {
            if selected[position].is_context_row() {
                snapshot.plan.candidates[index].estimate = self.estimate_item(&snapshot.inputs, &selected, position);
            }
        }
    }

    fn apply_context_eviction(&self, snapshot: &mut Snapshot, droppable: &[usize], drop_count: usize) {
        let mut kept = vec![true; snapshot.plan.candidates.len()];
        for &index in &droppable[..drop_count] {
            kept[index] = false;
        }
        snapshot.plan.selected = (0..kept.len()).filter(|&index| kept[index]).collect();
        self.refresh_context_row_estimates(snapshot);
    }

    fn evict_context_overflow(
        &self,
        snapshot: &mut Snapshot,
        droppable: &[usize],
        drop_count: usize,
        over: i64,
    ) -> Option<usize> {
        let next = extend_context_eviction(&snapshot.plan.candidates, droppable, drop_count, over);
        (next > drop_count).then(|| {
            self.apply_context_eviction(snapshot, droppable, next);
            next
        })
    }

    fn reveal_transcript(&self, snapshot: &mut Snapshot, transcript: &Transcript, window: &mut Window, first: usize) {
        let first = first.max(1);
        if first >= window.first {
            return;
        }
        let at = window.fixed + 1;
        let revealed: Vec<Candidate> = (first..window.first).map(|index| transcript.candidate(index)).collect();
        let count = revealed.len();
        snapshot.plan.candidates.splice(at..at, revealed);
        for position in at..at + count {
            snapshot.plan.candidates[position].estimate =
                self.estimate_item(&snapshot.inputs, &snapshot.plan.candidates, position);
        }
        window.first = first;
        snapshot.plan.selected = (0..snapshot.plan.candidates.len()).collect();
    }

    fn open_transcript(&self, snapshot: &mut Snapshot, transcript: &Transcript, prompt: Option<Candidate>) -> Window {
        let fixed = snapshot.plan.candidates.len();
        for position in 0..fixed {
            snapshot.plan.candidates[position].estimate =
                self.estimate_item(&snapshot.inputs, &snapshot.plan.candidates, position);
        }
        let count = transcript.len();
        let continued = match snapshot.request_type {
            RequestType::CompletionContinue => transcript.last_with_role(crate::chat::Role::Assistant),
            RequestType::Completion | RequestType::CompletionSwipe | RequestType::Sysgen => None,
        };
        let pinned = [transcript.last_with_role(crate::chat::Role::User), continued];
        let mut window = Window { fixed, first: count.max(1), pinned };
        if count > 0 {
            snapshot.plan.candidates.push(transcript.candidate(0));
            snapshot.plan.candidates[fixed].estimate =
                self.estimate_item(&snapshot.inputs, &snapshot.plan.candidates, fixed);
        }
        let newest = pinned.into_iter().flatten().chain([count.saturating_sub(1)]).min().unwrap_or(0);
        self.reveal_transcript(snapshot, transcript, &mut window, if snapshot.budget.is_some() { newest } else { 1 });
        if let Some(prompt) = prompt {
            let candidates = &mut snapshot.plan.candidates;
            candidates.push(prompt);
            let at = candidates.len() - 1;
            candidates[at].estimate = self.estimate_item(&snapshot.inputs, candidates, at);
        }
        snapshot.plan.selected = (0..snapshot.plan.candidates.len()).collect();
        window
    }

    fn walk_transcript(
        &self,
        snapshot: &mut Snapshot,
        transcript: &Transcript,
        window: &mut Window,
        room: i64,
    ) -> Option<usize> {
        let mut kept = 0;
        let pinned = window.pinned;
        for index in (0..transcript.len()).rev().filter(|index| !pinned.contains(&Some(*index))) {
            if window.position(index).is_none() {
                let span = (transcript.len() - window.first).max(FIRST_REVEAL);
                self.reveal_transcript(snapshot, transcript, window, (index + 1).saturating_sub(span));
            }
            let position = window.position(index).expect("the walk revealed the message");
            let estimate = estimate_of(snapshot, position);
            if kept + estimate > room {
                return Some(index);
            }
            kept += estimate;
        }
        None
    }

    fn estimate_dropping(&self, snapshot: &mut Snapshot, droppable: &[usize], count: usize) -> i64 {
        let mut kept = vec![true; snapshot.plan.candidates.len()];
        for &index in &droppable[..count] {
            kept[index] = false;
        }
        let selected = (0..kept.len()).filter(|&index| kept[index]).collect();
        let selected = std::mem::replace(&mut snapshot.plan.selected, selected);
        let total = self.build_prompt_estimate(snapshot).total;
        snapshot.plan.selected = selected;
        total
    }

    pub fn front_slack(&self, snapshot: &mut Snapshot) -> i64 {
        let inputs = &snapshot.inputs;
        if let Some(instruct) = &inputs.instruct {
            let filler = measure_token_weight(&instruct.render_filler_message(inputs));
            return estimate_token_weight(filler).value.unwrap_or(0);
        }
        let merges =
            matches!(inputs.prompt_post_processing, PromptPostProcessing::SemiStrict | PromptPostProcessing::Strict);
        if !merges || snapshot.plan.candidates.is_empty() {
            return 0;
        }
        let mode = std::mem::replace(&mut snapshot.inputs.prompt_post_processing, PromptPostProcessing::None);
        let selected = std::mem::replace(&mut snapshot.plan.selected, vec![0]);
        let overhead = self.estimate_overhead(snapshot);
        snapshot.plan.selected = selected;
        snapshot.inputs.prompt_post_processing = mode;
        let envelope = overhead.into_iter().find(|&(overhead, _)| overhead == Overhead::MessageEnvelope);
        envelope.and_then(|(_, estimate)| estimate.value).unwrap_or(0).max(0)
    }

    fn search_drop_count(
        &self,
        snapshot: &mut Snapshot,
        droppable: &[usize],
        range: Range<usize>,
        effective: i64,
    ) -> usize {
        if range.is_empty() || self.estimate_dropping(snapshot, droppable, range.start) <= effective {
            return range.start;
        }
        let slack = self.front_slack(snapshot);
        let (mut low, mut high) = (range.start + 1, range.end);
        while low < high {
            let middle = low + (high - low) / 2;
            if self.estimate_dropping(snapshot, droppable, middle) <= effective + slack {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        while slack > 0 && low < range.end && self.estimate_dropping(snapshot, droppable, low) > effective {
            low += 1;
        }
        low
    }

    fn seed_context_plan(
        &self,
        snapshot: &mut Snapshot,
        transcript: &Transcript,
        window: &mut Window,
        effective: i64,
    ) -> (Vec<usize>, usize) {
        let droppable = collect_droppable_context_items(snapshot);
        let lore = |snapshot: &Snapshot, index: usize| snapshot.plan.candidates[index].kind.outlives_history();
        let history = droppable.iter().take_while(|&&index| !lore(snapshot, index)).count();
        let cut = self.search_drop_count(snapshot, &droppable, history..droppable.len(), effective);
        let doomed = droppable[history..cut].to_vec();
        if !doomed.is_empty() {
            self.apply_context_eviction(snapshot, &doomed, doomed.len());
        }
        let room = effective - self.estimate_dropping(snapshot, &droppable, cut);
        let evicted = self.walk_transcript(snapshot, transcript, window, room);
        let rest = collect_droppable_context_items(snapshot).into_iter().filter(|index| !doomed.contains(index));
        let droppable: Vec<usize> = doomed.iter().copied().chain(rest).collect();
        let after = &droppable[doomed.len()..];
        let last = after.iter().position(|&position| lore(snapshot, position)).unwrap_or(after.len());
        let first = evicted.map_or(0, |evicted| {
            let newer = |&position: &usize| window.index(position).is_some_and(|index| index > evicted);
            after[..last].iter().position(newer).unwrap_or(last)
        });
        let range = doomed.len() + first..doomed.len() + last;
        let mut drop_count = self.search_drop_count(snapshot, &droppable, range, effective);
        if drop_count > 0 {
            self.apply_context_eviction(snapshot, &droppable, drop_count);
        }
        for _ in 1..MAX_PREFLIGHT_PASSES {
            let over = self.build_prompt_estimate(snapshot).total - effective;
            if over <= 0 {
                break;
            }
            match self.evict_context_overflow(snapshot, &droppable, drop_count, over) {
                Some(next) => drop_count = next,
                None => break,
            }
        }
        (droppable, drop_count)
    }

    fn verify_context_plan(
        &self,
        snapshot: &mut Snapshot,
        droppable: &[usize],
        mut drop_count: usize,
        effective: i64,
    ) -> (usize, usize) {
        let mut passes = 0;
        loop {
            self.measure_prompt_snapshot(snapshot);
            let Some(count) = snapshot.measured_count.and_then(|measured| measured.value) else {
                break;
            };
            passes += 1;
            if count <= effective || passes >= MAX_PREFLIGHT_PASSES {
                break;
            }
            match self.evict_context_overflow(snapshot, droppable, drop_count, count - effective) {
                Some(next) => drop_count = next,
                None => break,
            }
        }
        (drop_count, passes)
    }

    fn estimate_evicted(&self, inputs: &Inputs, message: &Message, envelopes: &mut Envelopes) -> i64 {
        let Some(content) = message.content_tokens().0.map(i64::from) else {
            return 0;
        };
        let (role, participant) = (Role::from(message.role()), message.participant());
        let known = envelopes.iter().find(|(known, name, _)| *known == role && name == participant);
        let envelope = match known {
            Some(&(_, _, envelope)) => envelope,
            None => {
                let item = Candidate {
                    participant: Some(participant.to_owned()),
                    ..Candidate::new(CandidateKind::ChatMessage, role, String::new(), 0, Collector::Transcript)
                };
                let envelope = self.provider.count_envelope(inputs, &item);
                envelopes.push((role, participant.to_owned(), envelope));
                envelope
            }
        };
        content + envelope.unwrap_or(0)
    }

    fn transcript_run(
        &self,
        inputs: &Inputs,
        transcript: &Transcript,
        run: Range<usize>,
        envelopes: &mut Envelopes,
    ) -> EvictionRun {
        let source_id = |index: usize| Some(transcript.message(index).id().to_string());
        let estimates = run.clone().map(|index| self.estimate_evicted(inputs, transcript.message(index), envelopes));
        EvictionRun {
            kind: RejectionKind::EvictedRange,
            first_source_id: source_id(run.start),
            last_source_id: source_id(run.end - 1),
            count: run.len(),
            estimate_sum: estimates.sum(),
            policy: EvictionPolicy::Budget,
            strategy: EvictionStrategy::OldestFirst,
            entries: Vec::new(),
        }
    }

    fn record_context_evictions(
        &self,
        snapshot: &mut Snapshot,
        transcript: &Transcript,
        window: &Window,
        evicted: &[usize],
    ) {
        let candidates = &snapshot.plan.candidates;
        let examples: Vec<&Candidate> = (evicted.iter().map(|&index| &candidates[index]))
            .filter(|item| item.kind == CandidateKind::CharacterExampleMessages)
            .collect();
        let lore: Vec<&Candidate> =
            (evicted.iter().map(|&index| &candidates[index])).filter(|item| item.kind.is_lore()).collect();
        let mut rejected = Vec::new();
        if !examples.is_empty() {
            rejected.push(EvictionRun::new(&examples, EvictionPolicy::Budget, EvictionStrategy::Priority));
        }
        let mut envelopes = Envelopes::new();
        if let Some(last) = evicted.iter().filter_map(|&position| window.index(position)).max() {
            let mut start = 0;
            for index in 0..=last + 1 {
                if index > last || window.pins(index) {
                    if start < index {
                        let run = self.transcript_run(&snapshot.inputs, transcript, start..index, &mut envelopes);
                        rejected.push(run);
                    }
                    start = index + 1;
                }
            }
        }
        if !lore.is_empty() {
            rejected.push(EvictionRun::lore(&lore));
        }
        snapshot.plan.rejected = rejected;
    }

    pub fn plan_prompt_snapshot(
        &self,
        snapshot: &mut Snapshot,
        transcript: &Transcript,
        prompt: Option<Candidate>,
        overflow_retry: bool,
    ) -> Result<()> {
        let mut window = self.open_transcript(snapshot, transcript, prompt);
        let Some(budget) = snapshot.budget else {
            self.measure_prompt_snapshot(snapshot);
            debug!(
                "Planned {} candidates without a budget: measured {:?}",
                snapshot.plan.candidates.len(),
                snapshot.measured_count.and_then(|count| count.value)
            );
            return Ok(());
        };
        let effective = if overflow_retry { budget.effective - budget.margin } else { budget.effective };
        let (droppable, seeded) = self.seed_context_plan(snapshot, transcript, &mut window, effective);
        let (drop_count, passes) = self.verify_context_plan(snapshot, &droppable, seeded, effective);
        snapshot.preflight_passes = passes;
        self.record_context_evictions(snapshot, transcript, &window, &droppable[..drop_count]);
        record_lost_outlets(snapshot);
        if log_enabled!(Level::Debug) {
            let evicted: usize = snapshot.plan.rejected.iter().map(|run| run.count).sum();
            debug!(
                "Planned {} candidates within {effective} of {} tokens{}: estimated {}, measured \
                 {:?} in {passes} passes; evicted {evicted} in {} runs, {} candidates built",
                window.fixed + transcript.len(),
                budget.context_size,
                if overflow_retry { " after an overflow" } else { "" },
                self.build_prompt_estimate(snapshot).total,
                snapshot.measured_count.and_then(|count| count.value),
                snapshot.plan.rejected.len(),
                snapshot.plan.candidates.len(),
            );
        }
        check_context_plan_fits(snapshot, &budget)
    }

    pub fn freeze_prompt_snapshot(
        &self,
        (chat, draft, prompt): (&Chat, Option<&Turn>, Option<&str>),
        config: &Config,
        parity: &ParityDeltas,
        (request_type, source_turn): (RequestType, Option<Uuid>),
        replan: Option<Replan>,
        records: Option<&Records>,
    ) -> Result<Snapshot> {
        let skipped_turn = match request_type {
            RequestType::CompletionSwipe => source_turn,
            RequestType::Completion | RequestType::CompletionContinue | RequestType::Sysgen => None,
        };
        let inputs = Inputs::freeze(chat, config)?;
        let budget = freeze_context_budget(chat, config, &inputs, parity)?;
        let transcript = Transcript::new(chat, skipped_turn, draft);
        let macros = Macros::new(&inputs.persona, &inputs.character, &chat.id, transcript.messages());
        let rules = Rules::of(&chat.state, config)?;
        let transcript = transcript.with_rules(&rules, &macros, request_type == RequestType::CompletionContinue);
        let framed = (chat, &transcript, &macros);
        let (rolls, overflow_retry) = match replan {
            Some(Replan::Overflowed(refused)) => (refused.lore.rolls.clone(), true),
            Some(Replan::Unbudgeted(frozen)) => (frozen.lore.rolls.clone(), false),
            None => {
                (LoreRolls { effects: read_timed_effects(records, chat, skipped_turn)?, ..LoreRolls::default() }, false)
            }
        };
        let generation = (request_type, skipped_turn);
        let (mut snapshot, prompt) = Snapshot::frame(framed, config, inputs, budget, generation, rolls, prompt)?;
        self.plan_prompt_snapshot(&mut snapshot, &transcript, prompt, overflow_retry)?;
        Ok(snapshot)
    }
}
