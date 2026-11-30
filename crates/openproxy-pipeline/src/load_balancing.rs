use openproxy_types::SelectionRegistry;
use openproxy_types::combos::{Combo, ComboTarget, PriorityMode, Strategy};
use openproxy_types::ids::ComboId;
use rand::RngExt;
use rand::seq::SliceRandom;

/// Fallback for a `NULL` `selection_window_secs`.
pub const DEFAULT_SELECTION_WINDOW_SECS: u64 = 3600;

/// Fallback for a `NULL` `lkgp_exploration_rate`.
pub const DEFAULT_LKGP_EXPLORATION_RATE: f64 = 0.1;

fn execute_round_robin(
    mut targets: Vec<ComboTarget>,
    combo_id: ComboId,
    rr_counters: &std::sync::Arc<
        dashmap::DashMap<openproxy_types::ids::ComboId, std::sync::atomic::AtomicU64>,
    >,
) -> Vec<ComboTarget> {
    let n = targets.len();
    if n == 0 {
        return targets;
    }

    let val = if let Some(counter) = rr_counters.get(&combo_id) {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    } else {
        let counter = rr_counters
            .entry(combo_id)
            .or_insert_with(|| std::sync::atomic::AtomicU64::new(0));
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    };

    let shift = (val % n as u64) as usize;
    targets.rotate_left(shift);
    targets
}

fn execute_priority_strategy(
    targets: Vec<ComboTarget>,
    combo: &Combo,
    selection_registry: &SelectionRegistry,
) -> Vec<ComboTarget> {
    let window_secs = combo
        .selection_window_secs
        .unwrap_or(DEFAULT_SELECTION_WINDOW_SECS);
    match combo.priority_mode {
        PriorityMode::Strict | PriorityMode::Decision => targets,
        PriorityMode::Lkgp => resolve_lkgp(targets, combo, selection_registry),
        PriorityMode::Weighted => resolve_weighted(targets),
        PriorityMode::LeastUsed => resolve_least_used(targets, window_secs, selection_registry),
        PriorityMode::P2c => resolve_p2c(targets, window_secs, selection_registry),
    }
}

pub fn execute_load_balancing(
    targets: Vec<ComboTarget>,
    combo: &Combo,
    rr_counters: &std::sync::Arc<
        dashmap::DashMap<openproxy_types::ids::ComboId, std::sync::atomic::AtomicU64>,
    >,
    selection_registry: &SelectionRegistry,
) -> Vec<ComboTarget> {
    if targets.len() <= 1 {
        return targets;
    }

    // Partition primary vs reserve targets: reserves always stay at the tail
    // in their configured priority_order and never participate in dynamic
    // load balancing or LKGP exploration.
    let (primary, mut reserves): (Vec<ComboTarget>, Vec<ComboTarget>) =
        targets.into_iter().partition(|t| !t.reserve);
    reserves.sort_by_key(|t| (t.priority_order, t.id.0));

    if primary.is_empty() {
        return reserves;
    }

    let mut ordered = if primary.len() <= 1 {
        primary
    } else {
        match combo.strategy {
            Strategy::RoundRobin => execute_round_robin(primary, combo.id, rr_counters),
            Strategy::Shuffle => {
                let mut shuffled = primary;
                shuffled.shuffle(&mut rand::rng());
                shuffled
            }
            Strategy::Priority => execute_priority_strategy(primary, combo, selection_registry),
        }
    };

    ordered.extend(reserves);
    ordered
}

fn sample_lkgp_exploration_target(
    targets: &[ComboTarget],
    window_secs: u64,
    registry: &SelectionRegistry,
    rng: &mut impl rand::Rng,
) -> usize {
    let untried_indices: Vec<usize> = targets
        .iter()
        .enumerate()
        .filter(|(_, t)| registry.request_count_within(t.id, window_secs) == 0)
        .map(|(i, _)| i)
        .collect();

    if !untried_indices.is_empty() {
        let pick = rng.random_range(0..untried_indices.len());
        return untried_indices[pick];
    }

    let cold_indices: Vec<usize> = targets
        .iter()
        .enumerate()
        .filter(|(_, t)| registry.last_success_within(t.id, window_secs) == 0)
        .map(|(i, _)| i)
        .collect();

    if !cold_indices.is_empty() {
        let pick = rng.random_range(0..cold_indices.len());
        cold_indices[pick]
    } else {
        rng.random_range(0..targets.len())
    }
}

/// LKGP: prefer the target whose most recent success is the newest.
fn resolve_lkgp(
    mut targets: Vec<ComboTarget>,
    combo: &Combo,
    registry: &SelectionRegistry,
) -> Vec<ComboTarget> {
    let exploration_rate = combo
        .lkgp_exploration_rate
        .unwrap_or(DEFAULT_LKGP_EXPLORATION_RATE)
        .clamp(0.0, 1.0);

    let window_secs = combo
        .selection_window_secs
        .unwrap_or(DEFAULT_SELECTION_WINDOW_SECS);

    let mut rng = rand::rng();
    if exploration_rate > 0.0 && rng.random::<f64>() < exploration_rate && !targets.is_empty() {
        let idx = sample_lkgp_exploration_target(&targets, window_secs, registry, &mut rng);
        targets[..=idx].rotate_right(1);
        return targets;
    }

    targets.sort_by_cached_key(|t| {
        let last_success = registry.last_success_within(t.id, window_secs);
        let has_failed = registry.last_activity_within(t.id, window_secs) > 0;
        (
            std::cmp::Reverse(last_success),
            has_failed,
            t.priority_order,
        )
    });
    targets
}

fn pick_weighted_index(weights: &[u32], mut pick: u64) -> usize {
    for (i, &w) in weights.iter().enumerate() {
        let weight = u64::from(w);
        if pick < weight {
            return i;
        }
        pick -= weight;
    }
    0
}

fn target_effective_weight(t: &ComboTarget) -> u32 {
    if t.weight <= 0 { 1 } else { t.weight as u32 }
}

/// Weighted random: each target's probability is proportional to its `weight`
/// column, with `<= 0` clamped to `1` so a hand-edited row cannot divide the
/// sum by zero. The picked target moves to the head; the rest stay in
/// `priority_order`.
fn resolve_weighted(mut targets: Vec<ComboTarget>) -> Vec<ComboTarget> {
    if targets.is_empty() {
        return targets;
    }
    let weights: Vec<u32> = targets.iter().map(target_effective_weight).collect();
    let total: u64 = weights.iter().map(|w| u64::from(*w)).sum();
    if total == 0 {
        return targets;
    }
    let pick = rand::rng().random_range(0..total);
    let idx = pick_weighted_index(&weights, pick);
    targets[..=idx].rotate_right(1);
    targets
}

/// Least-used: sort by `request_count` ASC, ties broken by `priority_order` ASC.
/// A target with no recent activity reads back as `0` and wins.
fn resolve_least_used(
    mut targets: Vec<ComboTarget>,
    window_secs: u64,
    registry: &SelectionRegistry,
) -> Vec<ComboTarget> {
    targets.sort_by_cached_key(|t| {
        (
            registry.request_count_within(t.id, window_secs),
            t.priority_order,
        )
    });
    targets
}

/// P2C (Power of Two Choices): pick two random targets, choose the one with
/// fewer recent requests. The winner goes to the head; no-op with <2 targets.
fn resolve_p2c(
    mut targets: Vec<ComboTarget>,
    window_secs: u64,
    registry: &SelectionRegistry,
) -> Vec<ComboTarget> {
    if targets.len() < 2 {
        return targets;
    }
    let mut rng = rand::rng();
    let i = rng.random_range(0..targets.len());
    let mut j = rng.random_range(0..targets.len());
    if i == j {
        j = (j + 1) % targets.len();
    }
    let ci = registry.request_count_within(targets[i].id, window_secs);
    let cj = registry.request_count_within(targets[j].id, window_secs);
    let winner = if ci <= cj { i } else { j };
    targets[..=winner].rotate_right(1);
    targets
}

#[cfg(test)]
#[path = "../tests/unit/load_balancing.rs"]
mod tests;
