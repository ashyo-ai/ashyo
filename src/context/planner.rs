use log::{Level, debug, log_enabled};

use crate::chat::{Error, Result};
use crate::prompt::{Candidate, CandidateKind, Role};

use super::{Budget, Estimator, EvictionPolicy, EvictionRun, EvictionStrategy, Method, RequestType, Snapshot};

pub const MAX_PREFLIGHT_PASSES: usize = 8;

fn find_last_chat_message(candidates: &[Candidate], role: Role) -> Option<usize> {
    candidates.iter().rposition(|item| item.kind == CandidateKind::ChatMessage && item.role == role)
}

fn collect_droppable_context_items(snapshot: &Snapshot) -> Vec<usize> {
    let candidates = &snapshot.plan.candidates;
    let pinned = find_last_chat_message(candidates, Role::User);
    let continued = match snapshot.request_type {
        RequestType::CompletionContinue => find_last_chat_message(candidates, Role::Assistant),
        RequestType::Completion | RequestType::CompletionSwipe => None,
    };
    let mut droppable: Vec<usize> = (0..candidates.len())
        .filter(|&index| candidates[index].kind.is_evictable() && Some(index) != pinned && Some(index) != continued)
        .collect();
    droppable.sort_by_key(|&index| candidates[index].priority);
    droppable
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

fn record_context_evictions(snapshot: &mut Snapshot, droppable: &[usize], drop_count: usize) {
    let plan = &mut snapshot.plan;
    let candidates = &plan.candidates;
    let (examples, messages): (Vec<usize>, Vec<usize>) = droppable[..drop_count]
        .iter()
        .partition(|&&index| candidates[index].kind == CandidateKind::CharacterExampleMessages);
    let items = |indices: &[usize]| -> Vec<&Candidate> { indices.iter().map(|&index| &candidates[index]).collect() };
    let mut rejected = Vec::new();
    if !examples.is_empty() {
        rejected.push(EvictionRun::new(&items(&examples), EvictionPolicy::Budget, EvictionStrategy::Priority));
    }
    for run in messages.chunk_by(|&previous, &next| next == previous + 1) {
        rejected.push(EvictionRun::new(&items(run), EvictionPolicy::Budget, EvictionStrategy::OldestFirst));
    }
    plan.rejected = rejected;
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
            if selected[position].kind.is_context_row() {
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

    fn seed_context_plan(&self, snapshot: &mut Snapshot, droppable: &[usize], effective: i64) -> usize {
        let mut drop_count = 0;
        for _ in 0..MAX_PREFLIGHT_PASSES {
            let over = self.build_prompt_estimate(snapshot).total - effective;
            if over <= 0 {
                break;
            }
            match self.evict_context_overflow(snapshot, droppable, drop_count, over) {
                Some(next) => drop_count = next,
                None => break,
            }
        }
        drop_count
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

    pub fn plan_prompt_snapshot(&self, snapshot: &mut Snapshot, overflow_retry: bool) -> Result<()> {
        let Some(budget) = snapshot.budget else {
            self.measure_prompt_snapshot(snapshot);
            debug!(
                "Planned {} candidates without a budget: measured {:?}",
                snapshot.plan.candidates.len(),
                snapshot.measured_count.and_then(|count| count.value)
            );
            return Ok(());
        };
        let droppable = collect_droppable_context_items(snapshot);
        let effective = if overflow_retry { budget.effective - budget.margin } else { budget.effective };
        let seeded = self.seed_context_plan(snapshot, &droppable, effective);
        let (drop_count, passes) = self.verify_context_plan(snapshot, &droppable, seeded, effective);
        snapshot.preflight_passes = passes;
        record_context_evictions(snapshot, &droppable, drop_count);
        if log_enabled!(Level::Debug) {
            debug!(
                "Planned {} candidates within {effective} of {} tokens{}: estimated {}, measured \
                 {:?} in {passes} passes; evicted {drop_count} of {} droppable in {} runs",
                snapshot.plan.candidates.len(),
                budget.context_size,
                if overflow_retry { " after an overflow" } else { "" },
                self.build_prompt_estimate(snapshot).total,
                snapshot.measured_count.and_then(|count| count.value),
                droppable.len(),
                snapshot.plan.rejected.len(),
            );
        }
        check_context_plan_fits(snapshot, &budget)
    }
}
