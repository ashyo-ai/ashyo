
use std::sync::Arc;

use log::warn;
use serde::Serialize;

use crate::prompt::{Candidate, Inputs};
use crate::report::Chain;
use crate::tokenizer::{ModelSlugs, Vocabularies, Vocabulary, select_tokenizer_vocabulary};

use super::{
    CHAT_MESSAGE_OVERHEAD_TOKENS, Category, Estimate, Method, RequestType, Snapshot, Tier,
    TokenWeight, collect_context_item_groups, combine_context_estimate_confidence,
    combine_context_estimate_method, combine_context_estimate_tiers, estimate_token_weight,
    measure_token_weight, sum_context_estimates,
};

/// A part of the prompt around its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Overhead {
    /// The story string's sequences around what the rows render.
    StoryString,
    /// The messages' sequences, separators, and filler message around their content.
    FillerMessage,
    /// The generation prefix.
    GenerationPrefix,
    /// The chat-completions envelope of each message.
    MessageEnvelope,
    /// The fixed overhead of a chat-completions request, beyond its messages.
    RequestOverhead,
}

/// What a provider counts itself: the first rung of each ladder, which a provider fills where
/// its backend can count, and the context size its backend reports. Each count defaults to
/// none.
pub trait ProviderCounts {
    /// The tokens the context window of the connection's model holds.
    fn max_context_size(&self) -> Option<i64> {
        None
    }

    /// The tokens of the candidate at `index` in `items` as the prompt renders it.
    fn count_item(&self, _inputs: &Inputs, _items: &[Candidate], _index: usize) -> Option<i64> {
        None
    }

    /// The tokens of the whole prompt of `snapshot`, and the method that counted them.
    fn count_prompt(&self, _snapshot: &Snapshot) -> Option<(i64, Method)> {
        None
    }

    /// The prompt's overhead as the provider prices it.
    fn estimate_overhead(&self, _snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        None
    }
}

/// A snapshot's pricing: its selected items' estimates with its overhead.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptEstimate {
    /// The items' and overhead's combined method.
    pub method: Method,
    /// Their least confidence.
    pub confidence: f64,
    pub item_total: i64,
    pub overhead_total: i64,
    pub total: i64,
    pub overhead: Vec<(Overhead, Estimate)>,
}

/// What a node of a prompt tree totals.
#[derive(Debug, Clone, PartialEq)]
pub enum TreeNodeKind {
    /// The whole prompt; with a measured count, the description of how it reconciles with the
    /// itemized entries.
    Root {
        description: Option<String>,
    },
    /// The selected items.
    Items,
    /// The selected item at `index`, labeled with its participant or else its kind's label.
    Item {
        index: usize,
        label: String,
    },
    Overhead(Overhead),
    /// A measured count less the itemized entries.
    Remainder,
}

/// A node of a prompt's token tree.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeNode {
    pub kind: TreeNodeKind,
    pub total: i64,
    pub method: Method,
    pub tier: Tier,
    pub confidence: f64,
    pub children: Vec<TreeNode>,
}

/// What an overview category totals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverviewKey {
    /// The overhead, and with a measured count whatever the categories leave of it.
    TemplateScaffolding,
    Category(Category),
}

/// A prompt's tokens by category.
#[derive(Debug, Clone, PartialEq)]
pub struct Overview {
    pub total: i64,
    pub tier: Tier,
    /// Template scaffolding, then each item category.
    pub categories: Vec<OverviewCategory>,
}

/// An overview category's total.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewCategory {
    pub key: OverviewKey,
    pub total: i64,
    pub tier: Tier,
    /// How many items it holds, for a category that counts them.
    pub count: Option<usize>,
    /// Its total by kind, for a category broken down by kind.
    pub children: Vec<OverviewChild>,
}

/// An overview category's total for one kind.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewChild {
    pub kind: crate::prompt::CandidateKind,
    pub total: i64,
}

/// The weight of what the rows render of the candidate at `index` in `items`; none when no row
/// renders it.
pub fn measure_context_row_item_weight(
    inputs: &Inputs,
    items: &[Candidate],
    index: usize,
) -> TokenWeight {
    inputs
        .render_context_row_item(items, index)
        .map_or_else(TokenWeight::default, |text| measure_token_weight(&text))
}

/// The text the prompt renders for the candidate at `index` in `items`. For text completions,
/// whose inputs hold the instruct template, a message is its prefix, content, and suffix, and
/// a candidate a row renders is what its row renders, none if no row does; for chat
/// completions, the message content.
fn render_item(inputs: &Inputs, items: &[Candidate], index: usize) -> Option<String> {
    let item = &items[index];
    match &inputs.instruct {
        Some(_) if item.kind.is_context_row() => inputs.render_context_row_item(items, index),
        Some(instruct) => Some(instruct.render_message(inputs, item)),
        None => Some(inputs.render_chat_completions_item(items, index)),
    }
}

/// Prices a prompt down the ladder: `provider`'s counts, then the shipped vocabulary the
/// provider's model selects from `vocabularies`, an alias resolved through `slugs`, then the
/// byte-class heuristic.
pub struct Estimator<'a> {
    pub provider: &'a dyn ProviderCounts,
    pub vocabularies: &'a Vocabularies,
    pub slugs: &'a ModelSlugs,
}

impl Estimator<'_> {
    /// The vocabulary the inputs' provider and model select, if one is and it loads.
    fn vocabulary(&self, inputs: &Inputs) -> Option<Arc<Vocabulary>> {
        let model = inputs.model.as_deref()?;
        let name = select_tokenizer_vocabulary(inputs.provider, model, self.slugs)?;
        self.vocabularies
            .get(name)
            .inspect_err(|error| {
                warn!(
                    "Counting with vocabulary {name} fell back a rung: {}",
                    Chain(error)
                );
            })
            .ok()
    }

    /// The tokens `vocabulary` encodes `text` to, if it can encode it.
    fn count_text(vocabulary: Option<&Vocabulary>, text: &str) -> Option<i64> {
        let vocabulary = vocabulary?;
        let count = vocabulary
            .count(text)
            .inspect_err(|error| {
                warn!(
                    "Counting with vocabulary {} fell back a rung: {}",
                    vocabulary.name(),
                    Chain(error)
                );
            })
            .ok()?;
        i64::try_from(count).ok()
    }

    /// The estimate of the candidate at `index` in `items` as the prompt renders it: the
    /// provider's count; else the vocabulary's count of its rendered text; else that text's
    /// byte-class weight, none for a candidate no row renders.
    pub fn estimate_item(&self, inputs: &Inputs, items: &[Candidate], index: usize) -> Estimate {
        if let Some(count) = self.provider.count_item(inputs, items, index) {
            return Estimate::measured(count, Method::TokenCount);
        }
        let text = render_item(inputs, items, index);
        if let Some(text) = &text
            && let Some(count) = Self::count_text(self.vocabulary(inputs).as_deref(), text)
        {
            return Estimate::measured(count, Method::Tokenizer);
        }
        estimate_token_weight(
            text.map_or_else(TokenWeight::default, |text| measure_token_weight(&text)),
        )
    }

    /// Estimate every candidate of the snapshot's plan among all its candidates.
    pub fn estimate_prompt_snapshot(&self, snapshot: &mut Snapshot) {
        let candidates = &snapshot.plan.candidates;
        let estimates: Vec<Estimate> = (0..candidates.len())
            .map(|index| self.estimate_item(&snapshot.inputs, candidates, index))
            .collect();
        for (candidate, estimate) in snapshot.plan.candidates.iter_mut().zip(estimates) {
            candidate.estimate = estimate;
        }
    }

    /// The overhead of the snapshot's prompt: the provider's pricing, else for text completions
    /// the story string's, the messages', and, unless continuing, the generation prefix's
    /// byte-class weight beyond their items', and for chat completions a fixed envelope per
    /// message.
    pub fn estimate_overhead(&self, snapshot: &Snapshot) -> Vec<(Overhead, Estimate)> {
        if let Some(overhead) = self.provider.estimate_overhead(snapshot) {
            return overhead;
        }
        let inputs = &snapshot.inputs;
        let selected = snapshot.plan.selected_items();
        let Some(instruct) = &inputs.instruct else {
            let messages = inputs.build_chat_completions_messages(&selected);
            let tokens = messages.len() as i64 * CHAT_MESSAGE_OVERHEAD_TOKENS;
            return vec![(
                Overhead::MessageEnvelope,
                Estimate::estimated(tokens, Method::FixedOverhead),
            )];
        };
        let continuing = snapshot.request_type == RequestType::CompletionContinue;
        let items: Vec<&Candidate> = selected
            .iter()
            .filter(|item| !item.kind.is_context_row())
            .collect();
        let story_string = instruct.render_story_string(inputs, &selected);
        let messages = instruct.render_messages(inputs, &items, continuing);
        let item_weight: TokenWeight = items
            .iter()
            .map(|item| measure_token_weight(&instruct.render_message(inputs, item)))
            .sum();
        let row_weight: TokenWeight = (0..selected.len())
            .filter(|&index| selected[index].kind.is_context_row())
            .map(|index| measure_context_row_item_weight(inputs, &selected, index))
            .sum();
        let mut overhead = vec![
            (
                Overhead::StoryString,
                estimate_token_weight(measure_token_weight(&story_string) - row_weight),
            ),
            (
                Overhead::FillerMessage,
                estimate_token_weight(measure_token_weight(&messages) - item_weight),
            ),
        ];
        if !continuing {
            let prefix = instruct.render_generation_prefix(inputs);
            overhead.push((
                Overhead::GenerationPrefix,
                estimate_token_weight(measure_token_weight(&prefix)),
            ));
        }
        overhead
    }

    /// Set the snapshot's measured count to the provider's count of the whole prompt, or none
    /// when it cannot count it.
    pub fn measure_prompt_snapshot(&self, snapshot: &mut Snapshot) {
        snapshot.measured_count = self
            .provider
            .count_prompt(snapshot)
            .map(|(tokens, method)| Estimate::measured(tokens, method));
    }

    /// The snapshot's pricing: its selected items' estimates and its overhead.
    pub fn build_prompt_estimate(&self, snapshot: &Snapshot) -> PromptEstimate {
        let overhead = self.estimate_overhead(snapshot);
        let items: Vec<Estimate> = selected_estimates(snapshot);
        let overhead_estimates: Vec<Estimate> =
            overhead.iter().map(|&(_, estimate)| estimate).collect();
        let estimates: Vec<Estimate> = items.iter().chain(&overhead_estimates).copied().collect();
        PromptEstimate {
            method: combine_context_estimate_method(&estimates),
            confidence: combine_context_estimate_confidence(&estimates),
            item_total: sum_context_estimates(&items),
            overhead_total: sum_context_estimates(&overhead_estimates),
            total: sum_context_estimates(&estimates),
            overhead,
        }
    }
}

/// The estimates of the snapshot's selected candidates, in prompt order.
fn selected_estimates(snapshot: &Snapshot) -> Vec<Estimate> {
    let plan = &snapshot.plan;
    plan.selected
        .iter()
        .map(|&index| plan.candidates[index].estimate)
        .collect()
}

fn leaf(kind: TreeNodeKind, total: i64, estimate: &Estimate) -> TreeNode {
    TreeNode {
        kind,
        total,
        method: estimate.method,
        tier: estimate.tier(),
        confidence: estimate.confidence,
        children: Vec::new(),
    }
}

fn sum_tree_children(children: &[TreeNode]) -> i64 {
    children.iter().map(|child| child.total).sum()
}

/// The token tree of the snapshot's prompt priced as `estimate`: the items, each selected item
/// under them, and each overhead part; with a measured count, a remainder reconciling the
/// entries to it, which is then the total.
pub fn build_prompt_tree(snapshot: &Snapshot, estimate: &PromptEstimate) -> TreeNode {
    let plan = &snapshot.plan;
    let estimates = selected_estimates(snapshot);
    let items: Vec<TreeNode> = plan
        .selected
        .iter()
        .enumerate()
        .map(|(index, &candidate)| {
            let item = &plan.candidates[candidate];
            let label = item
                .participant
                .clone()
                .unwrap_or_else(|| item.kind.label().to_owned());
            let value = item.estimate.value.unwrap_or(0);
            leaf(TreeNodeKind::Item { index, label }, value, &item.estimate)
        })
        .collect();
    let items_node = TreeNode {
        kind: TreeNodeKind::Items,
        total: sum_context_estimates(&estimates),
        method: combine_context_estimate_method(&estimates),
        tier: Tier::combine(items.iter().map(|node| node.tier)),
        confidence: combine_context_estimate_confidence(&estimates),
        children: items,
    };
    let mut children = vec![items_node];
    for (name, overhead) in &estimate.overhead {
        let value = overhead.value.unwrap_or(0);
        children.push(leaf(TreeNodeKind::Overhead(*name), value, overhead));
    }
    match &snapshot.measured_count {
        Some(measured) => {
            let count = measured.value.unwrap_or(0);
            let entries = sum_tree_children(&children);
            let counter = if measured.method == Method::TokenCount {
                "The backend"
            } else {
                "Ashyo"
            };
            let description = format!(
                "{counter} counted {count} tokens; the itemized entries sum to ≈{entries}."
            );
            let mut remainder = leaf(TreeNodeKind::Remainder, count - entries, measured);
            remainder.method = Method::Remainder;
            children.push(remainder);
            TreeNode {
                kind: TreeNodeKind::Root {
                    description: Some(description),
                },
                total: count,
                method: measured.method,
                tier: measured.tier(),
                confidence: measured.confidence,
                children,
            }
        }
        None => TreeNode {
            kind: TreeNodeKind::Root { description: None },
            total: sum_tree_children(&children),
            method: estimate.method,
            tier: Tier::combine(children.iter().map(|node| node.tier)),
            confidence: estimate.confidence,
            children,
        },
    }
}

/// The tokens of the snapshot's prompt priced as `estimate`, by category: template scaffolding,
/// the overhead, then each item category with its count and its totals by kind; with a
/// measured count, scaffolding takes whatever the categories leave of it, which is then the
/// total.
pub fn build_prompt_overview(snapshot: &Snapshot, estimate: &PromptEstimate) -> Overview {
    let overhead: Vec<Estimate> = estimate.overhead.iter().map(|&(_, e)| e).collect();
    let plan = &snapshot.plan;
    let selected = plan.selected.iter().map(|&index| &plan.candidates[index]);
    let mut categories = vec![OverviewCategory {
        key: OverviewKey::TemplateScaffolding,
        total: sum_context_estimates(&overhead),
        tier: combine_context_estimate_tiers(&overhead),
        count: None,
        children: Vec::new(),
    }];
    for group in collect_context_item_groups(selected) {
        let estimates: Vec<Estimate> = group.items.iter().map(|item| item.estimate).collect();
        categories.push(OverviewCategory {
            key: OverviewKey::Category(group.category),
            total: sum_context_estimates(&estimates),
            tier: combine_context_estimate_tiers(&estimates),
            count: group.count,
            children: group
                .children
                .iter()
                .map(|child| {
                    let estimates: Vec<Estimate> =
                        child.items.iter().map(|item| item.estimate).collect();
                    OverviewChild {
                        kind: child.kind,
                        total: sum_context_estimates(&estimates),
                    }
                })
                .collect(),
        });
    }
    match &snapshot.measured_count {
        Some(measured) => {
            let count = measured.value.unwrap_or(0);
            let sum: i64 = categories.iter().map(|category| category.total).sum();
            categories[0].total += count - sum;
            Overview {
                total: count,
                tier: measured.tier(),
                categories,
            }
        }
        None => Overview {
            total: estimate.total,
            tier: Tier::combine(categories.iter().map(|category| category.tier)),
            categories,
        },
    }
}
