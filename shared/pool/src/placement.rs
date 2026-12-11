//! Which nodes serve the active model, and how much of it each one holds.
//!
//! Rules, in order:
//!
//! 1. The highest-ranked model whose footprint fits the lending nodes.
//! 2. As few nodes as possible: every extra node is one more network hop per
//!    generated token. Nodes are taken largest budget first. The operator
//!    can set a floor (`min_members`): the pool serves what one machine
//!    cannot, so a copy never runs on fewer machines than that.
//! 3. Each member holds a share proportional to its budget, so no node goes
//!    over what its owner lends.
//! 4. A working plan is kept while it stays feasible. Moving to a bigger
//!    model reloads weights on every member, which takes minutes, so an
//!    upgrade waits until the pool has been stable for a while (the caller
//!    decides that and passes `upgrade_allowed`). A plan that stops being
//!    feasible is replaced at once.
//! 5. Video memory first (POOL28). A machine with a discrete GPU may also
//!    lend system RAM; layers go there only when the GPUs of the chosen
//!    machines cannot hold the copy, and never on the head, whose engine
//!    drives its own GPU only.
//! 6. Every machine adds or stays out (audit ESC-2).
//!    A node whose measured RPC link would slow any copy it joins stays in
//!    reserve while copies form without it; it joins only when no copy
//!    would form otherwise, or when demand needs one more copy. A copy
//!    that holds one is moved to a layout without it once the pool is
//!    stable. A node never measured is not slow: it gets its chance.
//! 8. Local networks first (POOL78). Machines behind the same router (the
//!    hub sees one public address) talk over the LAN, milliseconds apart,
//!    while every machine outside adds an internet round trip per token. A
//!    copy forms from one network when that network can hold it; machines
//!    of different networks share a copy only with what is left. No site
//!    known (tests, older hubs): no grouping.
//! 7. Demand (POOL35): while requests queue at the front door, the ladder
//!    prefers the strongest model that gives one more copy than the pool
//!    runs; when it does not, the strongest model that fits once.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

use crate::catalog::{Catalog, ModelSpec};

/// What a head measured of its RPC link to a node, the last time that node
/// was its worker (POOL21, from `HeadStats.links`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LinkQuality {
    /// `direct`, `relay` or `hub`.
    pub path: String,
    pub rtt_ms: u64,
    /// Average wait per round trip: network both ways plus the worker's
    /// compute.
    pub ms_per_wait: f64,
}

/// A running copy moves to another of its machines as head when that one
/// measured at most this fraction of the current head's ms per token.
pub const HEAD_MOVE_RATIO: f64 = 0.7;

/// Wait assumed for a link never measured.
pub const UNKNOWN_WAIT_MS: f64 = 15.0;
/// The head's own work per generated token, on top of the waits.
pub const HEAD_TOKEN_MS: f64 = 60.0;
/// A link is slow when its wait is more than this many times the best
/// measured link among the candidates...
pub const SLOW_FACTOR: f64 = 2.0;
/// ...and above this many milliseconds: a few ms of difference on a LAN
/// is noise, not a bottleneck.
pub const SLOW_FLOOR_MS: f64 = 30.0;

/// Front-door demand, as the hub sees it (POOL35).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Demand {
    /// Requests waiting for a slot.
    pub queued: usize,
    /// The queue has stayed non-empty long enough to count; a burst of a
    /// few seconds does not reshape the pool.
    pub sustained: bool,
}

impl Demand {
    pub fn pressure(&self) -> bool {
        self.sustained && self.queued > 0
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Candidate {
    pub node_id: String,
    /// Everything the node lends: accelerator plus system RAM.
    pub budget_bytes: u64,
    /// Part of `budget_bytes` on the accelerator. Equal to it on nodes that
    /// lend no RAM.
    pub accel_bytes: u64,
    /// Models already complete on this node's disk. Only the head reads the
    /// GGUF file, so a member that has it is preferred as head.
    pub cached_models: Vec<String>,
    /// Its control session dropped and the hub waits for it to come back
    /// (INT-6): it still counts for the cluster it is in, so that cluster
    /// is not torn down during the grace, but no new copy takes it: an
    /// assignment would go to a dead channel and the copy would sit in
    /// `Forming` until the node is dropped.
    pub away: bool,
    /// Its link as a worker, when a head has measured it.
    pub link: Option<LinkQuality>,
    /// System memory its owner's work left free when it started: the head,
    /// which carries more than its share, goes where most is free.
    pub free_ram_bytes: Option<u64>,
    /// Whether it may head a copy of a model it does not hold whole
    /// (POOL71 phase 2: our patched engine, which holds only its share).
    /// `Some(false)`: only as head of a model already complete on its disk.
    /// `None`: not known (tests, older hubs), no restriction.
    pub share_only_head: Option<bool>,
    /// The operator prefers it as head when it can be one: after a member holding the model, before free RAM.
    pub preferred_head: bool,
    /// Average milliseconds per generated token of the copies it headed,
    /// by model id (POOL79): the head is the machine that runs a copy
    /// fastest, measured, not guessed.
    pub head_ms: Vec<(String, f64)>,
    /// Its local network as the hub sees it: an opaque label, equal for
    /// machines behind the same public address (rule 8). `None`: unknown.
    pub site: Option<String>,
}

impl Candidate {
    /// Its measured average ms per token as head of `model`, if any.
    pub fn head_ms_for(&self, model: &str) -> Option<f64> {
        self.head_ms.iter().find(|(m, _)| m == model).map(|(_, ms)| *ms).filter(|ms| ms.is_finite() && *ms > 0.0)
    }

    fn measured_wait(&self) -> Option<f64> {
        self.link.as_ref().map(|l| l.ms_per_wait).filter(|w| *w > 0.0)
    }

    /// Wait per round trip this node adds to a copy as a worker.
    pub fn wait_ms(&self) -> f64 {
        self.measured_wait().unwrap_or(UNKNOWN_WAIT_MS)
    }
}

/// Estimated decode speed of `plan`, in tokens per second: the head's own
/// work plus one round trip to every worker per token. Coarse, but it ranks
/// layouts the right way: fewer and faster links first.
pub fn estimated_tps(plan: &Plan, candidates: &[Candidate]) -> f64 {
    let by_id: HashMap<&str, &Candidate> = candidates.iter().map(|c| (c.node_id.as_str(), c)).collect();
    let waits: f64 = plan
        .members
        .iter()
        .skip(1)
        .map(|m| by_id.get(m.node_id.as_str()).map_or(UNKNOWN_WAIT_MS, |c| c.wait_ms()))
        .sum();
    1000.0 / (HEAD_TOKEN_MS + waits)
}

/// Nodes whose measured link would slow any copy they join (ESC-2): a wait
/// more than [`SLOW_FACTOR`] times the best measured one, and above
/// [`SLOW_FLOOR_MS`]. With no measurement, nobody is slow.
pub fn slow_nodes(candidates: &[Candidate]) -> std::collections::HashSet<&str> {
    let best = candidates.iter().filter_map(Candidate::measured_wait).fold(f64::INFINITY, f64::min);
    if !best.is_finite() {
        return Default::default();
    }
    let limit = (best * SLOW_FACTOR).max(SLOW_FLOOR_MS);
    candidates
        .iter()
        .filter(|c| c.measured_wait().is_some_and(|w| w > limit))
        .map(|c| c.node_id.as_str())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub node_id: String,
    /// Bytes of the model footprint placed on this node.
    pub share_bytes: u64,
    /// Part of `share_bytes` in system RAM (POOL28); the rest is on the GPU.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ram_bytes: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub model_id: String,
    /// `members[0]` is the head: it holds the GGUF file, runs the HTTP server
    /// and drives the others over RPC.
    pub members: Vec<Member>,
}

impl Plan {
    pub fn head(&self) -> &str {
        &self.members[0].node_id
    }

    pub fn contains(&self, node_id: &str) -> bool {
        self.members.iter().any(|m| m.node_id == node_id)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// Upper bound on nodes in one plan. Past this the per-token network
    /// cost outweighs the bigger model.
    pub max_members: usize,
    /// Serve only this model (operator's choice). `None` climbs the ladder:
    /// the strongest model that fits once.
    pub fixed_model: Option<String>,
    /// Fewest machines in one copy. 0 and 1 both mean no floor.
    pub min_members: usize,
    /// Every lending machine joins the one copy, each up to what it lends
    /// ("we only have these machines"), instead of
    /// the fewest machines that hold it. A machine that leaves shrinks the
    /// copy; one that comes back grows it once the pool is stable. Link
    /// speed does not keep a machine out.
    pub spread: bool,
    /// With a fixed model that does not fit the lending machines, run the
    /// strongest model that does instead of nothing (two
    /// machines always serve). The hub turns it on after a delay.
    pub step_down: bool,
    /// Plan every lending machine, holders or not: the hub's staging plans
    /// (POOL72), which decide who downloads its share ahead. Forming a copy
    /// leaves it off, so a copy forms from disk when it can.
    pub plan_all: bool,
}

impl Policy {
    pub fn new(max_members: usize, fixed_model: Option<String>) -> Self {
        Self { max_members, fixed_model, min_members: 1, spread: false, step_down: false, plan_all: false }
    }

    pub fn with_step_down(mut self, step_down: bool) -> Self {
        self.step_down = step_down;
        self
    }

    /// Whether the fixed model (if any) fits the candidates once.
    pub fn fixed_fits(&self, catalog: &Catalog, candidates: &[Candidate]) -> bool {
        let Some(m) = self.fixed_model.as_deref().and_then(|id| catalog.get(id)) else { return true };
        let mut sorted: Vec<&Candidate> = candidates.iter().filter(|c| c.budget_bytes > 0 && !c.away).collect();
        sorted.sort_by(|a, b| b.budget_bytes.cmp(&a.budget_bytes).then_with(|| a.node_id.cmp(&b.node_id)));
        let floor = if self.spread { sorted.len().min(self.max_members).max(self.floor()) } else { self.floor() };
        fit_model(m, &sorted, self.max_members, floor).is_some()
    }

    pub fn with_min_members(mut self, min_members: usize) -> Self {
        self.min_members = min_members;
        self
    }

    pub fn with_spread(mut self, spread: bool) -> Self {
        self.spread = spread;
        self
    }

    pub fn floor(&self) -> usize {
        self.min_members.max(1)
    }
}

/// Eight members unless set otherwise.
pub const DEFAULT_MAX_MEMBERS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The current plan stays.
    Keep,
    /// Start a new generation with this plan.
    Switch(Plan),
    /// Nothing fits; stop serving.
    Idle,
}

/// The best plan for these candidates, ignoring any current plan.
pub fn best_fit(catalog: &Catalog, candidates: &[Candidate], policy: &Policy) -> Option<Plan> {
    let mut sorted: Vec<&Candidate> = candidates.iter().filter(|c| c.budget_bytes > 0 && !c.away).collect();
    sorted.sort_by(|a, b| b.budget_bytes.cmp(&a.budget_bytes).then_with(|| a.node_id.cmp(&b.node_id)));

    catalog.ranked().iter().find_map(|model| fit_model(model, &sorted, policy.max_members, policy.floor()))
}

/// Decide whether to keep `current` or move to a new plan.
pub fn decide(
    catalog: &Catalog,
    candidates: &[Candidate],
    current: Option<&Plan>,
    upgrade_allowed: bool,
    policy: &Policy,
) -> Decision {
    let best = best_fit(catalog, candidates, policy);

    let Some(current) = current else {
        return best.map_or(Decision::Idle, Decision::Switch);
    };

    if !still_feasible(current, candidates) {
        return best.map_or(Decision::Idle, Decision::Switch);
    }

    let current_rank = catalog.get(&current.model_id).map(|m| m.rank).unwrap_or(0);
    match best {
        Some(plan) if upgrade_allowed => {
            let best_rank = catalog.get(&plan.model_id).map(|m| m.rank).unwrap_or(0);
            if best_rank > current_rank {
                Decision::Switch(plan)
            } else {
                Decision::Keep
            }
        }
        _ => Decision::Keep,
    }
}

pub fn fit_model(model: &ModelSpec, sorted: &[&Candidate], max_members: usize, min_members: usize) -> Option<Plan> {
    let footprint = model.footprint_bytes();
    let mut taken = 0usize;
    let mut total: u128 = 0;
    for c in sorted.iter().take(max_members) {
        taken += 1;
        total += c.budget_bytes as u128;
        if total >= footprint as u128 && taken >= min_members {
            break;
        }
    }
    if total < footprint as u128 || taken < min_members {
        return None;
    }

    plan_for(model, &sorted[..taken])
}

/// Shares over `chosen`, whose budgets must cover the footprint. When
/// their accelerators hold it, shares are proportional to accelerator
/// memory and no layer goes to RAM. Otherwise every accelerator is filled
/// and the rest is spread over the RAM of the members other than the head.
/// A member that has the model on disk becomes the head. `None` when no
/// member can be head with what the others lend in RAM.
///
/// The head first holds the model's `head_bytes` (the input layer llama.cpp
/// keeps on its CPU), taken from its accelerator budget: on a Mac that is
/// the same memory, and a discrete-GPU head is charged conservatively. Its
/// share is those bytes plus its part of the layers.
fn plan_for(model: &ModelSpec, chosen: &[&Candidate]) -> Option<Plan> {
    let layers = model.layer_footprint_bytes();
    let reserve = model.head_bytes;
    let accel_of = |i: usize| chosen[i].accel_bytes.min(chosen[i].budget_bytes);
    let ram_of = |i: usize| chosen[i].budget_bytes.saturating_sub(accel_of(i));

    // Head order: members with the model on disk first, then plan order.
    let mut heads: Vec<usize> = (0..chosen.len()).collect();
    // Then the most free memory first (the head carries the engine's CPU
    // part and compute buffers on top of its share); unknown last; then
    // plan order (stable sort).
    // A node with our share-only engine (POOL71) heads from its share as
    // well as a holder heads from the file: holding the file is no reason
    // to put a weaker machine at the head. Measured live: the 125B with
    // the RTX PC (file on disk) at the head waited 1.6-3.2 s per round
    // trip to each Mac, against 64 ms with the preferred Mac at the head.
    //
    // Among those able to head, the measured average wins (POOL79): the
    // fewest ms per token in the copies each one headed of this model. One
    // never measured ties with the best, so the operator's preference, the
    // file and free memory decide whether it gets its first turn; after
    // that its own average ranks it. With nothing measured those decide
    // as before.
    let best = chosen.iter().filter_map(|c| c.head_ms_for(&model.id)).fold(None, |b: Option<f64>, ms| Some(b.map_or(ms, |b| b.min(ms))));
    heads.sort_by_key(|&i| {
        let cached = chosen[i].cached_models.iter().any(|m| m == &model.id);
        let can_head = cached || chosen[i].share_only_head == Some(true);
        let ms = chosen[i].head_ms_for(&model.id).or(best).map_or(0, |ms| (ms * 10.0) as u64);
        (!can_head, ms, !chosen[i].preferred_head, !cached, std::cmp::Reverse(chosen[i].free_ram_bytes.unwrap_or(0)))
    });

    let (head, shares, ram) = heads.iter().find_map(|&head| {
        if accel_of(head) < reserve {
            return None;
        }
        // A head without our patched engine reads the whole file: it heads
        // only a model already complete on its disk.
        let cached = chosen[head].cached_models.iter().any(|m| m == &model.id);
        if chosen[head].share_only_head == Some(false) && !cached {
            return None;
        }
        let accel: Vec<u64> =
            (0..chosen.len()).map(|i| if i == head { accel_of(i) - reserve } else { accel_of(i) }).collect();
        let accel_total: u128 = accel.iter().map(|&b| b as u128).sum();
        if accel_total >= layers as u128 {
            return Some((head, spread(layers, &accel), vec![0; chosen.len()]));
        }
        let need = layers - accel_total as u64;
        let caps: Vec<u64> = (0..chosen.len()).map(|i| if i == head { 0 } else { ram_of(i) }).collect();
        if caps.iter().map(|&c| c as u128).sum::<u128>() < need as u128 {
            return None;
        }
        let ram = spread(need, &caps);
        let shares = accel.iter().zip(&ram).map(|(a, r)| a + r).collect();
        Some((head, shares, ram))
    })?;

    let mut members: Vec<Member> = chosen
        .iter()
        .enumerate()
        .map(|(i, c)| Member { node_id: c.node_id.clone(), share_bytes: shares[i], ram_bytes: ram[i] })
        .collect();
    members[head].share_bytes += reserve;
    // Shares travel with their node; only the head position moves.
    members.swap(0, head);
    Some(Plan { model_id: model.id.clone(), members })
}

/// `total` split in proportion to `caps` (which must cover it), never above
/// a cap. Integer division leaves a few bytes; the entry with the most room
/// takes them.
fn spread(total: u64, caps: &[u64]) -> Vec<u64> {
    let sum: u128 = caps.iter().map(|&c| c as u128).sum();
    if sum == 0 {
        return vec![0; caps.len()];
    }
    let mut out: Vec<u64> = caps.iter().map(|&c| (total as u128 * c as u128 / sum) as u64).collect();
    let assigned: u64 = out.iter().sum();
    let roomiest = (0..caps.len()).max_by_key(|&i| (caps[i] - out[i], std::cmp::Reverse(i))).unwrap_or(0);
    out[roomiest] += total - assigned;
    out
}

/// What to do with the clusters of a pool that serves one model many times.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClusterDecision {
    /// Indexes into `current` that keep serving. Every other one is released.
    pub keep: Vec<usize>,
    /// New clusters to form.
    pub start: Vec<Plan>,
}

/// Several clusters of one model (the operator's policy, POOL16):
///
/// - The model is `policy.fixed_model`, or the strongest one that fits the
///   lending nodes once.
/// - Clusters that are still feasible and run that model stay. Nodes that
///   are not in a cluster are packed into as many new full copies as fit,
///   each on as few machines as possible. Machines left over wait as spares
///   until they can form one more copy.
/// - Once the pool has been stable (`upgrade_allowed`), a cluster on a
///   lesser model is replaced. If a fresh packing of all nodes yields more
///   copies than the current layout plus the new ones, everything is
///   repacked; that is the rebalance a fragmented pool needs.
pub fn decide_clusters(
    catalog: &Catalog,
    candidates: &[Candidate],
    current: &[&Plan],
    upgrade_allowed: bool,
    policy: &Policy,
) -> ClusterDecision {
    decide_clusters_with(catalog, candidates, current, upgrade_allowed, policy, Demand::default())
}

/// [`decide_clusters`] with link speed (rule 6) and front-door demand
/// (rule 7) taken into account.
pub fn decide_clusters_with(
    catalog: &Catalog,
    candidates: &[Candidate],
    current: &[&Plan],
    upgrade_allowed: bool,
    policy: &Policy,
    demand: Demand,
) -> ClusterDecision {
    let mut sorted: Vec<&Candidate> = candidates.iter().filter(|c| c.budget_bytes > 0 && !c.away).collect();
    sorted.sort_by(|a, b| b.budget_bytes.cmp(&a.budget_bytes).then_with(|| a.node_id.cmp(&b.node_id)));
    // A step-down never downloads when something on disk can serve
    // (POOL72: the Q6 on disk beats downloading the
    // Q8). The strongest model that fits on the machines already holding
    // it wins, and only those machines take part.
    let mut cached_target: Option<&ModelSpec> = None;
    if let Some(id) = policy.fixed_model.as_deref().filter(|_| policy.step_down) {
        let fixed_fits = catalog.get(id).is_some_and(|m| fit_model(m, &sorted, policy.max_members, policy.floor()).is_some());
        if !fixed_fits {
            if let Some((m, holders)) = catalog.ranked().iter().find_map(|m| {
                let holders: Vec<&Candidate> = sorted.iter().copied().filter(|c| c.cached_models.contains(&m.id)).collect();
                fit_model(m, &holders, policy.max_members, policy.floor()).map(|_| (m, holders))
            }) {
                cached_target = Some(m);
                sorted = holders;
            } else {
                // Next best: a model one machine holds (it becomes head;
                // the others take their share over the link).
                cached_target = catalog.ranked().iter().find(|m| {
                    sorted.iter().any(|c| c.cached_models.contains(&m.id))
                        && fit_model(m, &sorted, policy.max_members, policy.floor()).is_some()
                });
            }
        }
    }
    // The floor before spread raises it: a copy from disk may leave out a
    // machine that would download.
    let base_floor = policy.floor();
    // Spread: one copy on every lending machine, as many as the cap allows;
    // on every machine of the largest local network that holds the model
    // alone, when one does (rule 8): machines outside it would only add an
    // internet trip per token.
    let spread_floor = largest_site_that_fits(policy.fixed_model.as_deref().and_then(|id| catalog.get(id)), &sorted, policy)
        .unwrap_or(sorted.len())
        .min(policy.max_members);
    let spread_policy;
    let policy = if policy.spread && spread_floor > policy.floor() {
        spread_policy = Policy { min_members: spread_floor, ..policy.clone() };
        &spread_policy
    } else {
        policy
    };
    let slow = if policy.spread { Default::default() } else { slow_nodes(candidates) };
    let fits_once = |m: &&ModelSpec| fit_model(m, &sorted, policy.max_members, policy.floor()).is_some();

    let target = match &policy.fixed_model {
        // The fixed model is the one to run while it fits. When machines
        // leave and it no longer does, the pool steps down the ladder to
        // the strongest model the rest can hold, and climbs back once the
        // fixed one fits again (two machines always
        // serve something).
        // `step_down` is set by the hub once the fixed model has not fitted
        // for a while, so a machine reconnecting does not trigger it.
        Some(_) if cached_target.is_some() => cached_target,
        Some(id) if policy.step_down => {
            catalog.get(id).filter(fits_once).or_else(|| catalog.ranked().iter().find(fits_once))
        }
        Some(id) => catalog.get(id),
        None if demand.pressure() => {
            // One copy more than the pool runs, on the strongest model that
            // gives it; else the strongest that fits once.
            let want = current.len() + 1;
            catalog
                .ranked()
                .iter()
                .find(|m| pack(m, sorted.iter().copied().collect(), policy.max_members, policy.floor()).len() >= want)
                .or_else(|| catalog.ranked().iter().find(fits_once))
        }
        None => catalog.ranked().iter().find(fits_once),
    };
    let Some(target) = target else {
        return ClusterDecision::default();
    };
    let target_rank = target.rank;

    // One lookup table for every plan: a scan of all candidates per member
    // made each replan quadratic in the size of the pool (audit ESC-1).
    let by_id: HashMap<&str, &Candidate> = candidates.iter().map(|c| (c.node_id.as_str(), c)).collect();
    let mut keep = Vec::new();
    for (i, plan) in current.iter().enumerate() {
        if !feasible_in(plan, &by_id) {
            continue;
        }
        let rank = catalog.get(&plan.model_id).map_or(0, |m| m.rank);
        let same = plan.model_id == target.id;
        // A different model is replaced only once the pool is stable, and
        // only by a stronger target or by the operator's fixed choice.
        if same || !upgrade_allowed || (policy.fixed_model.is_none() && rank >= target_rank) {
            keep.push(i);
        }
    }

    let used: std::collections::HashSet<&str> =
        keep.iter().flat_map(|&i| current[i].members.iter().map(|m| m.node_id.as_str())).collect();
    let free: Vec<&Candidate> = sorted.iter().copied().filter(|c| !used.contains(c.node_id.as_str())).collect();
    // Copies on fast nodes first; slow ones only when nothing would serve
    // otherwise, or when the queue needs the capacity.
    // From disk first (a PC fetching its share at
    // 0.75 MB/s held a copy for 90 min): when the machines that hold the
    // model can form the copy on their own, a machine that would first
    // download stays out of it. It joins once it holds its share (staged
    // ahead, POOL72). Under queue pressure capacity wins.
    let holds = |c: &Candidate| c.cached_models.iter().any(|m| m == &target.id);
    let all_hold = |plans: &mut dyn Iterator<Item = &Plan>| {
        plans.flat_map(|p| p.members.iter()).all(|m| by_id.get(m.node_id.as_str()).is_some_and(|c| holds(c)))
    };
    let pack_preferring_fast = |pool: &[&Candidate], serving: bool| -> Vec<Plan> {
        if !demand.pressure() && !policy.plan_all {
            let holders: Vec<&Candidate> = pool.iter().copied().filter(|c| holds(c) && !slow.contains(c.node_id.as_str())).collect();
            let floor = if holders.len() < policy.floor() { base_floor } else { policy.floor() };
            let from_disk = pack_local_first(target, holders.into(), policy.max_members, floor);
            if !from_disk.is_empty() {
                return from_disk;
            }
        }
        let fast: Vec<&Candidate> = pool.iter().copied().filter(|c| !slow.contains(c.node_id.as_str())).collect();
        let mut plans = pack_local_first(target, fast.into(), policy.max_members, policy.floor());
        if (!serving && plans.is_empty()) || demand.pressure() {
            let taken: std::collections::HashSet<&str> =
                plans.iter().flat_map(|p| p.members.iter().map(|m| m.node_id.as_str())).collect();
            let rest: Vec<&Candidate> = pool.iter().copied().filter(|c| !taken.contains(c.node_id.as_str())).collect();
            plans.extend(pack_local_first(target, rest.into(), policy.max_members, policy.floor()));
        }
        plans
    };
    let start = pack_preferring_fast(&free, !keep.is_empty());

    if upgrade_allowed {
        let fresh = pack_preferring_fast(&sorted, false);
        // Never trade a layout that runs from disk for one that downloads.
        let downloads = !(keep.is_empty() && start.is_empty())
            && !all_hold(&mut fresh.iter())
            && all_hold(&mut keep.iter().map(|&i| current[i]).chain(start.iter()));
        if downloads && !demand.pressure() {
            return ClusterDecision { keep, start };
        }
        let serving_target = keep.iter().filter(|&&i| current[i].model_id == target.id).count();
        if fresh.len() > serving_target + start.len() {
            return ClusterDecision { keep: vec![], start: fresh };
        }
        // Spread: a machine came back, the copy grows to take it once the
        // pool is stable.
        if policy.spread
            && fresh.len() == 1
            && keep.len() == 1
            && start.is_empty()
            && current[keep[0]].model_id == fresh[0].model_id
            && fresh[0].members.len() > current[keep[0]].members.len()
        {
            return ClusterDecision { keep: vec![], start: fresh };
        }
        // Same number of copies, but the current layout runs layers on a
        // CPU that a fresh one keeps on GPUs: move, the pool is stable.
        let ram_of = |plans: &mut dyn Iterator<Item = &Plan>| -> u64 {
            plans.flat_map(|p| p.members.iter()).map(|m| m.ram_bytes).sum()
        };
        let now_ram = ram_of(&mut keep.iter().map(|&i| current[i]).chain(start.iter()));
        if !fresh.is_empty()
            && fresh.len() == keep.len() + start.len()
            && keep.iter().all(|&i| current[i].model_id == target.id)
            && now_ram > 0
            && ram_of(&mut fresh.iter()) == 0
        {
            return ClusterDecision { keep: vec![], start: fresh };
        }
        // Same machines, but measurements say another of them heads this
        // model much faster (POOL79): move the head once the pool is
        // stable. A reload costs minutes, so only for a clear gain.
        for (k, &i) in keep.iter().enumerate() {
            let plan = current[i];
            if plan.model_id != target.id {
                continue;
            }
            let Some(members) = plan.members.iter().map(|m| by_id.get(m.node_id.as_str()).copied()).collect::<Option<Vec<&Candidate>>>() else { continue };
            let Some(alt) = plan_for(target, &by_budget(members.clone())) else { continue };
            let ms_of = |id: &str| members.iter().find(|c| c.node_id == id).and_then(|c| c.head_ms_for(&target.id));
            if alt.head() != plan.head() {
                if let (Some(now_ms), Some(alt_ms)) = (ms_of(plan.head()), ms_of(alt.head())) {
                    if alt_ms < now_ms * HEAD_MOVE_RATIO {
                        let mut keep = keep.clone();
                        keep.remove(k);
                        let mut start = start;
                        start.insert(0, alt);
                        return ClusterDecision { keep, start };
                    }
                }
            }
        }
        // Same number of copies, but a copy carries a node whose link slows
        // it and a fresh layout leaves every slow node out (rule 6).
        let slow_in = |plans: &mut dyn Iterator<Item = &Plan>| {
            plans.flat_map(|p| p.members.iter()).any(|m| slow.contains(m.node_id.as_str()))
        };
        if !fresh.is_empty()
            && fresh.len() == keep.len() + start.len()
            && keep.iter().all(|&i| current[i].model_id == target.id)
            && slow_in(&mut keep.iter().map(|&i| current[i]).chain(start.iter()))
            && !slow_in(&mut fresh.iter())
        {
            return ClusterDecision { keep: vec![], start: fresh };
        }
    }
    ClusterDecision { keep, start }
}

/// Candidates grouped by local network, each group sorted largest budget
/// first, groups with most lent first; machines with no site are left out.
fn by_site<'a>(free: &[&'a Candidate]) -> Vec<Vec<&'a Candidate>> {
    let mut groups: HashMap<&str, Vec<&Candidate>> = HashMap::new();
    for c in free {
        if let Some(site) = c.site.as_deref() {
            groups.entry(site).or_default().push(c);
        }
    }
    let mut out: Vec<Vec<&Candidate>> = groups.into_values().filter(|g| g.len() >= 2).map(by_budget).collect();
    let total = |g: &Vec<&Candidate>| g.iter().map(|c| c.budget_bytes as u128).sum::<u128>();
    out.sort_by(|a, b| total(b).cmp(&total(a)).then_with(|| a[0].node_id.cmp(&b[0].node_id)));
    out
}

/// Members of the largest local network that holds `model` on its own
/// (rule 8); `None` when no network does or the model is not known.
fn largest_site_that_fits(model: Option<&ModelSpec>, sorted: &[&Candidate], policy: &Policy) -> Option<usize> {
    let model = model?;
    by_site(sorted)
        .into_iter()
        .filter(|g| fit_model(model, g, policy.max_members, policy.floor()).is_some())
        .map(|g| g.len())
        .max()
}

/// [`pack`], one local network at a time first (rule 8): every network
/// packs its own copies, then what is left of all of them packs together.
fn pack_local_first(model: &ModelSpec, free: VecDeque<&Candidate>, max_members: usize, min_members: usize) -> Vec<Plan> {
    let all: Vec<&Candidate> = free.into_iter().collect();
    let mut plans = Vec::new();
    let mut used: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for group in by_site(&all) {
        for p in pack(model, group.into(), max_members, min_members) {
            used.extend(all.iter().filter(|c| p.contains(&c.node_id)).map(|c| c.node_id.as_str()));
            plans.push(p);
        }
    }
    let rest: VecDeque<&Candidate> = all.into_iter().filter(|c| !used.contains(c.node_id.as_str())).collect();
    plans.extend(pack(model, rest, max_members, min_members));
    plans
}

/// As many full copies of `model` as fit in `free` (sorted largest budget
/// first), each on few machines: a machine that holds it alone takes it
/// alone, the smallest such machine first; otherwise the largest machine
/// starts a copy and the smallest machine that covers what is left closes
/// it. With a floor of `min_members`, a copy that is covered early takes
/// the smallest remaining machines until it has that many.
fn pack<'a>(model: &ModelSpec, mut free: VecDeque<&'a Candidate>, max_members: usize, min_members: usize) -> Vec<Plan> {
    let footprint = model.footprint_bytes();
    let mut plans = Vec::new();
    // `free` stays sorted largest budget first, so the machines that cover
    // `need` are a prefix of it and the smallest of them is its last entry:
    // no scan of the whole list per copy (audit ESC-1).
    let covering = |free: &VecDeque<&Candidate>, need: u64| free.partition_point(|c| c.budget_bytes >= need);
    // The smallest machine whose GPU covers `need`; one that needs its RAM
    // for it only when no GPU does (POOL28).
    let smallest_covering = |free: &VecDeque<&Candidate>, need: u64| -> Option<usize> {
        let n = covering(free, need);
        (0..n).rev().find(|&i| free[i].accel_bytes >= need).or(n.checked_sub(1))
    };
    let mut left: u128 = free.iter().map(|c| c.budget_bytes as u128).sum();
    loop {
        if min_members <= 1 {
            // A machine whose GPU holds the model alone; RAM only if none.
            let alone = smallest_covering(&free, footprint);
            if let Some(i) = alone {
                let c = free.remove(i).expect("index from this list");
                left -= c.budget_bytes as u128;
                if let Some(p) = plan_for(model, &[c]) {
                    plans.push(p);
                    continue;
                }
                return plans;
            }
        }
        if free.len() < min_members || free.is_empty() || left < footprint as u128 {
            return plans;
        }
        let mut chosen = vec![free.pop_front().expect("not empty")];
        let mut need = footprint.saturating_sub(chosen[0].budget_bytes);
        while (need > 0 || chosen.len() < min_members) && chosen.len() < max_members && !free.is_empty() {
            let last_slot = chosen.len() + 1 >= min_members;
            if need == 0 {
                chosen.push(free.pop_back().expect("not empty"));
            } else if let Some(i) = last_slot.then(|| smallest_covering(&free, need)).flatten() {
                chosen.push(free.remove(i).expect("index from this list"));
                need = 0;
            } else {
                let c = free.pop_front().expect("not empty");
                need = need.saturating_sub(c.budget_bytes);
                chosen.push(c);
            }
        }
        left -= chosen.iter().map(|c| c.budget_bytes as u128).sum::<u128>();
        if need > 0 || chosen.len() < min_members {
            return plans;
        }
        chosen.sort_by(|a, b| b.budget_bytes.cmp(&a.budget_bytes).then_with(|| a.node_id.cmp(&b.node_id)));
        match plan_for(model, &chosen) {
            Some(p) => plans.push(p),
            None => return plans,
        }
    }
}

/// POOL59 phase 1: what takes over when one member of a serving copy
/// leaves. `rep` is the reserve set that keeps the same model; only when no
/// set of reserves does is `fallback` the step-down plan of everyone left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failover {
    pub member: String,
    /// Reserves that, with the rest of the copy, hold the same model: one
    /// node when one is enough, otherwise the smallest greedy set.
    pub rep: Vec<String>,
    /// The step-down when `rep` is empty: the best plan without the member.
    pub fallback: Option<Plan>,
}

impl Failover {
    /// (node, model id) pairs to download ahead, so the takeover does not
    /// wait for a download: the copy's model on `rep`, or the fallback's
    /// model on every member of the fallback plan.
    pub fn stage<'a>(&'a self, model_id: &'a str) -> Vec<(&'a str, &'a str)> {
        match &self.fallback {
            None => self.rep.iter().map(|r| (r.as_str(), model_id)).collect(),
            Some(p) => p.members.iter().map(|m| (m.node_id.as_str(), p.model_id.as_str())).collect(),
        }
    }
}

/// Sorted the way placement takes candidates: most lent first, then id.
fn by_budget<'a>(mut v: Vec<&'a Candidate>) -> Vec<&'a Candidate> {
    v.sort_by(|a, b| b.budget_bytes.cmp(&a.budget_bytes).then_with(|| a.node_id.cmp(&b.node_id)));
    v
}

/// The failover of each member of `plan`, in member order (POOL59, design
/// `best_rep`). A pure function of its inputs: the same candidates in any
/// order give the same answer.
///
/// - A single reserve that holds the model with the rest of the copy comes
///   first, the smallest one that does (the big reserves stay free for a
///   bigger loss), ties by id.
/// - Otherwise reserves are added, most lent first, until the model fits,
///   then any that is not needed is dropped, last added first.
/// - Otherwise the fallback is the best plan of everyone but the member,
///   any model (the step-down).
pub fn failover(catalog: &Catalog, policy: &Policy, candidates: &[Candidate], plan: &Plan) -> Vec<Failover> {
    let live: Vec<&Candidate> = candidates.iter().filter(|c| c.budget_bytes > 0 && !c.away).collect();
    let Some(model) = catalog.get(&plan.model_id) else { return Vec::new() };
    let floor = policy.floor().max(2);
    let fits = |set: &[&Candidate]| fit_model(model, &by_budget(set.to_vec()), policy.max_members, floor).is_some();
    let mut pool: Vec<&Candidate> = live.iter().copied().filter(|c| !plan.contains(&c.node_id)).collect();
    pool.sort_by(|a, b| a.budget_bytes.cmp(&b.budget_bytes).then_with(|| a.node_id.cmp(&b.node_id)));
    plan.members
        .iter()
        .map(|leaving| {
            let rest: Vec<&Candidate> = live
                .iter()
                .copied()
                .filter(|c| plan.contains(&c.node_id) && c.node_id != leaving.node_id)
                .collect();
            fn join<'c>(rest: &[&'c Candidate], extra: &[&'c Candidate]) -> Vec<&'c Candidate> {
                rest.iter().chain(extra.iter()).copied().collect()
            }
            // One node, smallest first.
            let mut rep: Vec<String> = pool.iter().find(|r| fits(&join(&rest, &[*r]))).map(|r| vec![r.node_id.clone()]).unwrap_or_default();
            if rep.is_empty() {
                // A set: largest first until it fits, then trim.
                let mut set: Vec<&Candidate> = Vec::new();
                for r in pool.iter().rev() {
                    set.push(r);
                    if fits(&join(&rest, &set)) {
                        break;
                    }
                }
                if fits(&join(&rest, &set)) {
                    let mut i = set.len();
                    while i > 0 {
                        i -= 1;
                        let mut trial = set.clone();
                        trial.remove(i);
                        if !trial.is_empty() && fits(&join(&rest, &trial)) {
                            set = trial;
                        }
                    }
                    let mut ids: Vec<String> = set.iter().map(|c| c.node_id.clone()).collect();
                    ids.sort();
                    rep = ids;
                }
            }
            let fallback = if rep.is_empty() {
                let left: Vec<Candidate> = live.iter().filter(|c| c.node_id != leaving.node_id).map(|c| (*c).clone()).collect();
                let open = Policy { fixed_model: None, ..policy.clone() };
                best_fit(catalog, &left, &open)
            } else {
                None
            };
            Failover { member: leaving.node_id.clone(), rep, fallback }
        })
        .collect()
}

/// Whether every member of `plan` still lends what its share needs.
pub fn still_feasible(plan: &Plan, candidates: &[Candidate]) -> bool {
    feasible_in(plan, &candidates.iter().map(|c| (c.node_id.as_str(), c)).collect())
}

/// Every member still lends what its share needs, on each device.
fn feasible_in(plan: &Plan, by_id: &HashMap<&str, &Candidate>) -> bool {
    plan.members.iter().all(|m| {
        by_id.get(m.node_id.as_str()).is_some_and(|c| {
            let accel = c.accel_bytes.min(c.budget_bytes);
            accel >= m.share_bytes.saturating_sub(m.ram_bytes) && c.budget_bytes - accel >= m.ram_bytes
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ModelFile;
    use crate::GIB;

    fn model(id: &str, rank: u32, weights_gib: u64) -> ModelSpec {
        ModelSpec {
            id: id.into(),
            name: id.into(),
            rank,
            license: "MIT".into(),
            params_total_b: 1.0,
            params_active_b: 1.0,
            context: 8192,
            parallel: 1,
            overhead_pct: 0,
            head_bytes: 0,
            head_mapped_bytes: 0,
            min_engine_build: 0,
            files: vec![ModelFile {
                name: format!("{id}.gguf"),
                bytes: weights_gib * GIB,
                sha256: "0".repeat(64),
                urls: vec![],
            }],
        }
    }

    fn linked(id: &str, gib: u64, ms: f64) -> Candidate {
        Candidate { link: Some(LinkQuality { path: "relay".into(), rtt_ms: ms as u64, ms_per_wait: ms }), ..node(id, gib) }
    }

    /// ESC-2: a node whose measured link is far slower than the others is
    /// kept out of a new copy while one forms without it. Negative
    /// controls: with nothing else to form a copy it joins (the pool never
    /// stands by for speed), and a node never measured is not slow.
    #[test]
    fn a_slow_link_stays_out_while_a_copy_forms_without_it() {
        let policy = fixed("mid").with_min_members(2);
        let cands = [linked("a", 25, 8.0), linked("slow", 25, 200.0), linked("b", 25, 10.0)];
        assert_eq!(slow_nodes(&cands).into_iter().collect::<Vec<_>>(), vec!["slow"]);
        let d = decide_clusters(&catalog(), &cands, &[], false, &policy);
        assert_eq!(d.start.len(), 1);
        assert!(!d.start[0].contains("slow"), "{:?}", d.start);
        let p = &d.start[0];
        let with_slow = Plan { model_id: "mid".into(), members: vec![p.members[0].clone(), Member { node_id: "slow".into(), ..p.members[1].clone() }] };
        assert!(estimated_tps(p, &cands) > estimated_tps(&with_slow, &cands));

        let only = [linked("a", 25, 8.0), linked("slow", 25, 200.0)];
        let d = decide_clusters(&catalog(), &only, &[], false, &policy);
        assert_eq!(d.start.len(), 1, "no other way to serve: it joins");
        assert!(d.start[0].contains("slow"));

        let unknown = [linked("a", 25, 8.0), node("new", 25)];
        assert!(slow_nodes(&unknown).is_empty());
        // A LAN where every link is a few ms: nobody is slow.
        assert!(slow_nodes(&[linked("a", 25, 2.0), linked("b", 25, 9.0)]).is_empty());
    }

    /// ESC-2: a serving copy that holds a slow node moves to a layout
    /// without it once the pool is stable. Negative controls: not before,
    /// and not when every layout needs it.
    #[test]
    fn a_stable_pool_moves_a_copy_off_a_slow_link() {
        let policy = fixed("mid").with_min_members(2);
        let cur = Plan {
            model_id: "mid".into(),
            members: vec![
                Member { node_id: "a".into(), share_bytes: 20 * GIB, ram_bytes: 0 },
                Member { node_id: "slow".into(), share_bytes: 20 * GIB, ram_bytes: 0 },
            ],
        };
        let cands = [linked("a", 25, 8.0), linked("slow", 25, 200.0), node("b", 25)];
        assert_eq!(decide_clusters(&catalog(), &cands, &[&cur], false, &policy).keep, vec![0]);
        let d = decide_clusters(&catalog(), &cands, &[&cur], true, &policy);
        assert!(d.keep.is_empty());
        assert!(d.start.len() == 1 && !d.start[0].contains("slow"), "{d:?}");
        let needed = [linked("a", 25, 8.0), linked("slow", 25, 200.0)];
        assert_eq!(decide_clusters(&catalog(), &needed, &[&cur], true, &policy).keep, vec![0]);
    }

    /// POOL35: with a sustained queue the ladder takes the strongest model
    /// that gives one more copy; idle, the strongest that fits once. Slow
    /// nodes add a copy under pressure. Negative controls: a short burst
    /// (not sustained) changes nothing, and the floor of two machines holds.
    #[test]
    fn demand_chooses_more_copies_over_a_bigger_model() {
        let policy = Policy::new(DEFAULT_MAX_MEMBERS, None).with_min_members(2);
        // 4 x 25 GiB: "big" (100) fits once on all four; "mid" (40) twice.
        let cands = [node("a", 25), node("b", 25), node("c", 25), node("d", 25)];
        let idle = decide_clusters_with(&catalog(), &cands, &[], true, &policy, Demand::default());
        assert_eq!(idle.start.len(), 1);
        assert_eq!(idle.start[0].model_id, "big");
        let busy = Demand { queued: 5, sustained: true };
        let current = &idle.start[0];
        let d = decide_clusters_with(&catalog(), &cands, &[current], true, &policy, busy);
        let copies: Vec<&str> = d.start.iter().map(|p| p.model_id.as_str()).collect();
        assert_eq!(copies, vec!["mid", "mid"], "{d:?}");
        assert!(d.start.iter().all(|p| p.members.len() >= 2), "never fewer than two machines");
        let burst = Demand { queued: 5, sustained: false };
        let d = decide_clusters_with(&catalog(), &cands, &[current], true, &policy, burst);
        assert_eq!(d.keep, vec![0]);
        assert!(d.start.is_empty());

        // A slow pair forms a second copy only under pressure.
        let fixed2 = fixed("mid").with_min_members(2);
        let mixed = [linked("a", 25, 8.0), linked("b", 25, 9.0), linked("s1", 25, 200.0), linked("s2", 25, 220.0)];
        let quiet = decide_clusters_with(&catalog(), &mixed, &[], false, &fixed2, Demand::default());
        assert_eq!(quiet.start.len(), 1);
        let loud = decide_clusters_with(&catalog(), &mixed, &[], false, &fixed2, busy);
        assert_eq!(loud.start.len(), 2);
    }

    /// INT-6: a node whose session dropped keeps its cluster through the
    /// grace but is never placed in a new one. Negative control: the same
    /// node, present, is.
    #[test]
    fn an_absent_node_keeps_its_cluster_but_joins_no_new_one() {
        let policy = Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2);
        let mut away = node("b", 25);
        away.away = true;
        let cands = [node("a", 25), away.clone(), node("c", 25)];
        let current = Plan {
            model_id: "mid".into(),
            members: vec![
                Member { node_id: "a".into(), share_bytes: 20 * GIB, ram_bytes: 0 },
                Member { node_id: "b".into(), share_bytes: 20 * GIB, ram_bytes: 0 },
            ],
        };
        let d = decide_clusters(&catalog(), &cands, &[&current], false, &policy);
        assert_eq!(d.keep, vec![0], "its cluster waits for it");
        let d = decide_clusters(&catalog(), &cands, &[], false, &policy);
        assert!(d.start.iter().all(|p| !p.contains("b")), "no new copy takes it: {d:?}");
        assert!(best_fit(&catalog(), &[away.clone(), node("c", 25)], &policy).is_none());
        let present = [node("b", 25), node("c", 25)];
        assert!(decide_clusters(&catalog(), &present, &[], false, &policy).start[0].contains("b"));
    }

    #[test]
    fn floor_of_two_machines_splits_a_model_one_could_hold() {
        // "small" (20 GiB) fits node a alone; with a floor of two it is split.
        let policy = Policy::new(DEFAULT_MAX_MEMBERS, None).with_min_members(2);
        let one = [node("a", 25)];
        assert_eq!(best_fit(&catalog(), &one, &policy), None, "one machine is never a copy");
        assert!(decide_clusters(&catalog(), &one, &[], true, &policy).start.is_empty());

        let three = [node("a", 25), node("b", 6), node("c", 5)];
        let plan = best_fit(&catalog(), &three, &policy).unwrap();
        assert_eq!((plan.model_id.as_str(), plan.members.len()), ("small", 2));
        let d = decide_clusters(&catalog(), &three, &[], true, &policy);
        assert_eq!(d.start.len(), 1);
        assert_eq!(d.start[0].members.len(), 2);
        // The floor takes the smallest spare machine.
        assert!(d.start[0].contains("a") && d.start[0].contains("c"));

        // Without the floor the same pool runs it on one machine.
        let d = decide_clusters(&catalog(), &three, &[], true, &Policy::new(DEFAULT_MAX_MEMBERS, None));
        assert_eq!(d.start[0].members.len(), 1);
    }

    #[test]
    fn floor_needs_enough_machines_even_with_memory() {
        let policy = Policy::new(DEFAULT_MAX_MEMBERS, None).with_min_members(3);
        let two = [node("a", 60), node("b", 60)];
        assert_eq!(best_fit(&catalog(), &two, &policy), None);
        assert!(decide_clusters(&catalog(), &two, &[], true, &policy).start.is_empty());
    }

    /// The pool as it lent on 2026-11-25: two 48 GB Macs at 37.6 GB, the PC
    /// with 7.2 GB of video memory and 10.2 GB of RAM (92.5 GB in all).
    fn pool_2026_11_25() -> Vec<Candidate> {
        let mac = |id: &str| Candidate {
            node_id: id.into(),
            budget_bytes: 37_580_963_840,
            accel_bytes: 37_580_963_840,
            ..Default::default()
        };
        let pc = Candidate {
            node_id: "pc".into(),
            budget_bytes: 7_190_295_142 + 10_173_474_816,
            accel_bytes: 7_190_295_142,
            ..Default::default()
        };
        vec![mac("mac1"), mac("mac2"), pc]
    }

    /// Qwen3.8-Flash-Next keeps its n-gram table on the head's CPU, mapped
    /// from the file (not reserved), plus a small reserve for token_embd
    /// and the table's page cache. On the 92.5 GB the machines lent on
    /// 2026-11-25 the strongest quant, Q3_K_XL, fits the two Macs. The head
    /// holds its reserve on top of its layers, within what it lends.
    #[test]
    fn the_head_holds_its_reserve_on_top_of_its_layers() {
        let builtin = Catalog::with_pending();
        let nodes = pool_2026_11_25();
        let policy = Policy::new(DEFAULT_MAX_MEMBERS, None).with_min_members(2);
        let plan = best_fit(&builtin, &nodes, &policy).expect("a Qwen3.8 quant fits");
        assert_eq!(plan.model_id, "qwen3.8-flash-next-q3kxl", "the strongest that fits, table mapped");
        let m = builtin.get(&plan.model_id).unwrap();
        assert_ne!(plan.head(), "pc");
        assert_eq!(plan.members.iter().map(|x| x.share_bytes).sum::<u64>(), m.footprint_bytes());
        let head = &plan.members[0];
        assert!(head.share_bytes <= 37_580_963_840 && head.share_bytes > m.head_bytes);
        assert_within_lent(&plan, &nodes);
        let d = decide_clusters(&builtin, &nodes, &[], true, &policy);
        assert_eq!(d.start[0].model_id, plan.model_id);
        assert_within_lent(&d.start[0], &nodes);

        // Negative control: had the 28.8 GB table been reserved in memory
        // like loaded tensors, Q3_K_XL would not fit what is lent.
        let mut loaded = m.clone();
        loaded.head_bytes += loaded.head_mapped_bytes;
        loaded.head_mapped_bytes = 0;
        let c = Catalog::from_models(vec![loaded]).unwrap();
        assert_eq!(best_fit(&c, &nodes, &policy), None);
    }

    fn assert_within_lent(plan: &Plan, nodes: &[Candidate]) {
        for m in &plan.members {
            let c = nodes.iter().find(|c| c.node_id == m.node_id).unwrap();
            assert!(m.share_bytes <= c.budget_bytes, "{} over its budget", m.node_id);
            assert!(m.share_bytes - m.ram_bytes <= c.accel_bytes, "{} over its GPU", m.node_id);
        }
        assert_eq!(plan.members[0].ram_bytes, 0);
    }

    #[test]
    fn no_member_can_hold_the_input_layer_no_plan() {
        let mut m = model("wide", 1, 40);
        m.head_bytes = 25 * GIB;
        let c = Catalog::from_models(vec![m]).unwrap();
        let policy = Policy::new(DEFAULT_MAX_MEMBERS, None).with_min_members(2);
        // 60 GiB lent, but no machine has room for the 25 GiB on the head.
        assert_eq!(best_fit(&c, &[node("a", 20), node("b", 20), node("c", 20)], &policy), None);
        // One that does becomes head, whatever the order.
        let plan = best_fit(&c, &[node("a", 20), node("b", 30)], &policy).unwrap();
        assert_eq!(plan.head(), "b");
        assert_eq!(plan.members[0].share_bytes, 25 * GIB + 3 * GIB, "the table plus 5/25 of the 15 GiB of layers");
    }

    /// POOL78, rule 8: machines behind one router form their copy together
    /// and the machines outside wait in reserve instead of each adding an
    /// internet trip per token. Negative control: with no site known the
    /// same budgets give two copies that each mix the networks.
    #[test]
    fn a_local_network_forms_its_copy_before_mixing() {
        let at = |id: &str, gib: u64, site: &str| Candidate { site: Some(site.into()), ..node(id, gib) };
        let lan = [at("a1", 22, "home"), at("a2", 21, "home"), at("x", 20, "far-1"), at("y", 19, "far-2")];
        let policy = fixed("mid").with_min_members(2);
        let d = decide_clusters(&catalog(), &lan, &[], true, &policy);
        assert_eq!(d.start.len(), 1, "{:?}", d.start);
        assert!(d.start[0].contains("a1") && d.start[0].contains("a2"), "the home pair serves: {:?}", d.start[0]);

        let blind: Vec<Candidate> = lan.iter().map(|c| Candidate { site: None, ..c.clone() }).collect();
        let d = decide_clusters(&catalog(), &blind, &[], true, &policy);
        assert_eq!(d.start.len(), 2);
        assert!(d.start.iter().all(|p| p.contains("a1") != p.contains("a2")), "without sites each copy mixes: {:?}", d.start);

        // Spread keeps to the network that holds the model; without sites
        // it takes every machine.
        let spread = policy.clone().with_spread(true);
        let d = decide_clusters(&catalog(), &lan, &[], true, &spread);
        assert_eq!(d.start.len(), 1);
        assert_eq!(d.start[0].members.len(), 2, "{:?}", d.start[0]);
        assert!(d.start[0].contains("a1") && d.start[0].contains("a2"));
        let d = decide_clusters(&catalog(), &blind, &[], true, &spread);
        assert_eq!(d.start[0].members.len(), 4);

        // A network too small for the model alone: everyone packs together.
        let small = [at("a1", 15, "home"), at("a2", 14, "home"), at("x", 20, "far-1"), at("y", 19, "far-2")];
        let d = decide_clusters(&catalog(), &small, &[], true, &policy);
        assert_eq!(d.start.len(), 1, "{:?}", d.start);
    }

    fn catalog() -> Catalog {
        Catalog::from_models(vec![
            model("small", 10, 20),
            model("mid", 20, 40),
            model("big", 30, 100),
        ])
        .unwrap()
    }

    fn node(id: &str, gib: u64) -> Candidate {
        Candidate { node_id: id.into(), budget_bytes: gib * GIB, accel_bytes: gib * GIB, ..Default::default() }
    }

    /// A discrete-GPU machine lending `gpu` GiB of video memory and `ram`
    /// GiB of system RAM.
    fn pc(id: &str, gpu: u64, ram: u64) -> Candidate {
        Candidate { node_id: id.into(), budget_bytes: (gpu + ram) * GIB, accel_bytes: gpu * GIB, ..Default::default() }
    }

    fn assert_within_budgets(plan: &Plan, nodes: &[Candidate], footprint: u64) {
        assert_eq!(plan.members.iter().map(|m| m.share_bytes).sum::<u64>(), footprint);
        assert_eq!(plan.members[0].ram_bytes, 0, "the head never holds layers in RAM");
        for m in &plan.members {
            let c = nodes.iter().find(|c| c.node_id == m.node_id).unwrap();
            assert!(m.share_bytes - m.ram_bytes <= c.accel_bytes, "{} over its GPU", m.node_id);
            assert!(m.ram_bytes <= c.budget_bytes - c.accel_bytes, "{} over its RAM", m.node_id);
        }
    }

    #[test]
    fn ram_fills_only_what_the_gpus_cannot_hold() {
        // "mid" is 40 GiB. The Mac (30) and the PC's GPU (7) hold 37; the
        // PC's RAM takes the last 3.
        let nodes = [node("mac", 30), pc("pc", 7, 12)];
        let plan = best_fit(&catalog(), &nodes, &fixed("mid").with_min_members(2)).unwrap();
        assert_eq!(plan.head(), "mac");
        assert_within_budgets(&plan, &nodes, 40 * GIB);
        let pc_m = &plan.members[1];
        assert_eq!((pc_m.share_bytes, pc_m.ram_bytes), (10 * GIB, 3 * GIB));

        // GPUs that hold the copy put nothing in RAM.
        let roomy = [node("mac", 36), pc("pc", 7, 12)];
        let plan = best_fit(&catalog(), &roomy, &fixed("mid").with_min_members(2)).unwrap();
        assert!(plan.members.iter().all(|m| m.ram_bytes == 0));
        assert_within_budgets(&plan, &roomy, 40 * GIB);
    }

    #[test]
    fn closing_machine_covers_the_rest_with_its_gpu_when_one_can() {
        // Two Macs of 23 and a PC of 7 GPU + 12 RAM. The PC is smaller and
        // covers the 17 left after the first Mac only with its RAM; the
        // second Mac covers it with its GPU, so it closes the copy.
        let nodes = [node("m1", 23), node("m2", 23), pc("pc", 7, 12)];
        let d = decide_clusters(&catalog(), &nodes, &[], true, &fixed("mid").with_min_members(2));
        assert_eq!(d.start.len(), 1);
        assert!(d.start[0].contains("m1") && d.start[0].contains("m2"), "{:?}", d.start[0]);
        assert!(d.start[0].members.iter().all(|m| m.ram_bytes == 0));
        // Negative control: without the second Mac, the PC's RAM closes it.
        let d = decide_clusters(&catalog(), &[node("m1", 23), pc("pc", 7, 19)], &[], true, &fixed("mid").with_min_members(2));
        assert_eq!(d.start.len(), 1);
        assert!(d.start[0].members.iter().any(|m| m.ram_bytes > 0));
    }

    #[test]
    fn a_stable_pool_moves_cpu_layers_back_to_gpus() {
        // The Mac + PC copy formed while the second Mac was away; it runs
        // 3 GiB on the PC's CPU.
        let first = [node("m1", 30), pc("pc", 7, 12)];
        let with_ram = best_fit(&catalog(), &first, &fixed("mid").with_min_members(2)).unwrap();
        assert!(with_ram.members.iter().any(|m| m.ram_bytes > 0));
        let all = [node("m1", 30), node("m2", 23), pc("pc", 7, 12)];
        let policy = fixed("mid").with_min_members(2);
        // Not stable yet: keep it.
        assert_eq!(decide_clusters(&catalog(), &all, &[&with_ram], false, &policy).keep, vec![0]);
        // Stable: the two Macs hold it on GPUs alone.
        let d = decide_clusters(&catalog(), &all, &[&with_ram], true, &policy);
        assert!(d.keep.is_empty());
        assert_eq!(d.start.len(), 1);
        assert!(d.start[0].members.iter().all(|m| m.ram_bytes == 0));
        // Negative control: when no GPU-only layout exists, nothing moves.
        let d = decide_clusters(&catalog(), &first, &[&with_ram], true, &policy);
        assert_eq!(d.keep, vec![0]);
        assert!(d.start.is_empty());
    }

    #[test]
    fn without_ram_the_same_pair_does_not_fit() {
        // Negative control for the test above: drop the PC's RAM and the
        // copy no longer fits.
        let nodes = [node("mac", 30), pc("pc", 7, 0)];
        assert!(decide_clusters(&catalog(), &nodes, &[], true, &fixed("mid").with_min_members(2)).start.is_empty());
    }

    #[test]
    fn head_is_a_machine_that_needs_no_ram() {
        // The PC has the model on disk, but would need RAM as head: the Mac
        // leads and the PC's RAM carries the rest.
        let mut p = pc("pc", 7, 12);
        p.cached_models = vec!["mid".into()];
        let nodes = [node("mac", 30), p];
        let plan = best_fit(&catalog(), &nodes, &fixed("mid").with_min_members(2)).unwrap();
        assert_eq!(plan.head(), "mac");
        assert_within_budgets(&plan, &nodes, 40 * GIB);

        // Two PCs whose RAM is needed on both sides: no head works.
        let two_pcs = [pc("a", 7, 20), pc("b", 7, 20)];
        assert!(decide_clusters(&catalog(), &two_pcs, &[], true, &fixed("mid").with_min_members(2)).start.is_empty());
    }

    #[test]
    fn a_member_whose_ram_shrinks_forces_a_replan() {
        let nodes = [node("mac", 30), pc("pc", 7, 12)];
        let plan = best_fit(&catalog(), &nodes, &fixed("mid").with_min_members(2)).unwrap();
        // Same total budget, less of it on the GPU: the PC's 7 GiB GPU part
        // no longer fits; the copy is replanned.
        let shifted = [node("mac", 30), pc("pc", 5, 14)];
        let d = decide_clusters(&catalog(), &shifted, &[&plan], false, &fixed("mid").with_min_members(2));
        assert!(d.keep.is_empty());
    }

    #[test]
    fn member_with_cached_model_becomes_head() {
        let mut b = node("b", 20);
        b.cached_models = vec!["mid".into()];
        let plan = best_fit(&catalog(), &[node("a", 30), b], &Policy::new(DEFAULT_MAX_MEMBERS, None)).unwrap();
        assert_eq!(plan.head(), "b");
        let b_share = plan.members.iter().find(|m| m.node_id == "b").unwrap().share_bytes;
        assert_eq!(b_share, 16 * GIB);
    }

    #[test]
    fn picks_strongest_model_that_fits() {
        let plan = best_fit(&catalog(), &[node("a", 23), node("b", 23)], &Policy::new(DEFAULT_MAX_MEMBERS, None)).unwrap();
        assert_eq!(plan.model_id, "mid");
        assert_eq!(plan.members.len(), 2);
    }

    #[test]
    fn uses_fewest_nodes_largest_first() {
        // 40 GiB fits on c + a; b and d stay out of the route.
        let nodes = [node("a", 20), node("b", 4), node("c", 30), node("d", 10)];
        let plan = best_fit(&catalog(), &nodes, &Policy::new(DEFAULT_MAX_MEMBERS, None)).unwrap();
        assert_eq!(plan.model_id, "mid");
        let ids: Vec<&str> = plan.members.iter().map(|m| m.node_id.as_str()).collect();
        assert_eq!(ids, ["c", "a"]);
        assert_eq!(plan.head(), "c");
    }

    #[test]
    fn shares_are_proportional_sum_to_footprint_and_respect_budgets() {
        let nodes = [node("a", 30), node("b", 20)];
        let plan = best_fit(&catalog(), &nodes, &Policy::new(DEFAULT_MAX_MEMBERS, None)).unwrap();
        let total: u64 = plan.members.iter().map(|m| m.share_bytes).sum();
        assert_eq!(total, 40 * GIB);
        for m in &plan.members {
            let budget = nodes.iter().find(|n| n.node_id == m.node_id).unwrap().budget_bytes;
            assert!(m.share_bytes <= budget);
        }
        assert_eq!(plan.members[0].share_bytes, 24 * GIB);
    }

    #[test]
    fn nothing_fits_is_idle() {
        assert_eq!(
            decide(&catalog(), &[node("a", 4)], None, true, &Policy::new(DEFAULT_MAX_MEMBERS, None)),
            Decision::Idle
        );
        assert_eq!(best_fit(&catalog(), &[], &Policy::new(DEFAULT_MAX_MEMBERS, None)), None);
    }

    #[test]
    fn max_members_caps_the_route() {
        let nodes: Vec<Candidate> = (0..10).map(|i| node(&format!("n{i}"), 10)).collect();
        let plan = best_fit(&catalog(), &nodes, &Policy::new(3, None)).unwrap();
        assert_eq!(plan.model_id, "small");
        assert!(plan.members.len() <= 3);
    }

    #[test]
    fn keeps_current_plan_when_new_nodes_join() {
        let first = [node("a", 23)];
        let Decision::Switch(plan) = decide(&catalog(), &first, None, true, &Policy::new(DEFAULT_MAX_MEMBERS, None)) else {
            panic!("expected a plan");
        };
        assert_eq!(plan.model_id, "small");

        // A second node makes "mid" possible, but the pool is not yet stable.
        let grown = [node("a", 23), node("b", 23)];
        assert_eq!(decide(&catalog(), &grown, Some(&plan), false, &Policy::new(DEFAULT_MAX_MEMBERS, None)), Decision::Keep);

        // Once stable, upgrade.
        match decide(&catalog(), &grown, Some(&plan), true, &Policy::new(DEFAULT_MAX_MEMBERS, None)) {
            Decision::Switch(p) => assert_eq!(p.model_id, "mid"),
            other => panic!("expected upgrade, got {other:?}"),
        }
    }

    #[test]
    fn member_leaving_forces_replan_even_without_stability() {
        let grown = [node("a", 23), node("b", 23)];
        let Decision::Switch(plan) = decide(&catalog(), &grown, None, true, &Policy::new(DEFAULT_MAX_MEMBERS, None)) else {
            panic!("expected a plan");
        };
        assert_eq!(plan.model_id, "mid");

        let shrunk = [node("a", 23)];
        match decide(&catalog(), &shrunk, Some(&plan), false, &Policy::new(DEFAULT_MAX_MEMBERS, None)) {
            Decision::Switch(p) => assert_eq!(p.model_id, "small"),
            other => panic!("expected downgrade, got {other:?}"),
        }
    }

    #[test]
    fn budget_shrinking_below_share_forces_replan() {
        let nodes = [node("a", 23), node("b", 23)];
        let Decision::Switch(plan) = decide(&catalog(), &nodes, None, true, &Policy::new(DEFAULT_MAX_MEMBERS, None)) else {
            panic!("expected a plan");
        };
        let lowered = [node("a", 23), node("b", 5)];
        assert!(matches!(
            decide(&catalog(), &lowered, Some(&plan), false, &Policy::new(DEFAULT_MAX_MEMBERS, None)),
            Decision::Switch(_)
        ));
    }

    fn fixed(id: &str) -> Policy {
        Policy::new(DEFAULT_MAX_MEMBERS, Some(id.into()))
    }

    fn ids(p: &Plan) -> Vec<&str> {
        p.members.iter().map(|m| m.node_id.as_str()).collect()
    }

    #[test]
    fn one_copy_then_spares_then_a_second_copy() {
        // "mid" needs 40 GiB.
        let two = [node("a", 23), node("b", 23)];
        let d = decide_clusters(&catalog(), &two, &[], true, &fixed("mid"));
        assert_eq!(d.start.len(), 1);
        let first = d.start[0].clone();

        // A third machine cannot form a second copy: it waits.
        let three = [node("a", 23), node("b", 23), node("c", 23)];
        let d = decide_clusters(&catalog(), &three, &[&first], false, &fixed("mid"));
        assert_eq!(d, ClusterDecision { keep: vec![0], start: vec![] });

        // A fourth one makes the second copy; the first cluster is untouched.
        let four = [node("a", 23), node("b", 23), node("c", 23), node("d", 23)];
        let d = decide_clusters(&catalog(), &four, &[&first], false, &fixed("mid"));
        assert_eq!(d.keep, vec![0]);
        assert_eq!(d.start.len(), 1);
        assert_eq!(ids(&d.start[0]), ["c", "d"]);
    }

    #[test]
    fn a_machine_that_holds_the_model_alone_serves_alone() {
        let nodes = [node("big", 45), node("x", 23), node("y", 23)];
        let d = decide_clusters(&catalog(), &nodes, &[], true, &fixed("mid"));
        assert_eq!(d.start.len(), 2);
        assert_eq!(ids(&d.start[0]), ["big"]);
        assert_eq!(ids(&d.start[1]), ["x", "y"]);
    }

    #[test]
    fn closing_node_is_the_smallest_that_covers_the_rest() {
        // 30 + 12 covers 40; the 20 stays free for later.
        let nodes = [node("a", 30), node("b", 20), node("c", 12)];
        let d = decide_clusters(&catalog(), &nodes, &[], true, &fixed("mid"));
        assert_eq!(d.start.len(), 1);
        assert_eq!(ids(&d.start[0]), ["a", "c"]);
    }

    #[test]
    fn losing_a_member_releases_only_that_cluster() {
        let four = [node("a", 23), node("b", 23), node("c", 23), node("d", 23)];
        let d = decide_clusters(&catalog(), &four, &[], true, &fixed("mid"));
        assert_eq!(d.start.len(), 2);
        let (p0, p1) = (d.start[0].clone(), d.start[1].clone());
        let gone = p1.members[0].node_id.clone();
        let rest: Vec<Candidate> = four.iter().filter(|c| c.node_id != gone).cloned().collect();
        let d = decide_clusters(&catalog(), &rest, &[&p0, &p1], false, &fixed("mid"));
        assert_eq!(d, ClusterDecision { keep: vec![0], start: vec![] });
    }

    #[test]
    fn fragmented_pool_is_repacked_once_stable() {
        // A layout that wastes the two big machines in one cluster.
        let nodes = [node("a", 40), node("b", 40), node("c", 20), node("d", 20)];
        let wasteful = Plan {
            model_id: "mid".into(),
            members: vec![
                Member { node_id: "a".into(), share_bytes: 20 * GIB, ram_bytes: 0 },
                Member { node_id: "b".into(), share_bytes: 20 * GIB, ram_bytes: 0 },
            ],
        };
        // Not stable yet: keep it, and c + d form the second copy.
        let d = decide_clusters(&catalog(), &nodes, &[&wasteful], false, &fixed("mid"));
        assert_eq!(d.keep, vec![0]);
        assert_eq!(d.start.len(), 1);
        // Stable with only the wasteful layout: a repack gives three copies.
        let only_ab = decide_clusters(&catalog(), &nodes[..2], &[&wasteful], true, &fixed("mid"));
        assert!(only_ab.keep.is_empty());
        assert_eq!(only_ab.start.len(), 2);
    }

    #[test]
    fn ladder_without_a_fixed_model_and_nothing_fits() {
        let d = decide_clusters(&catalog(), &[node("a", 23)], &[], true, &Policy::new(8, None));
        assert_eq!(d.start.len(), 1);
        assert_eq!(d.start[0].model_id, "small");
        let d = decide_clusters(&catalog(), &[node("a", 4)], &[], true, &fixed("mid"));
        assert_eq!(d, ClusterDecision::default());
    }

    /// The big fixed model needed three machines, one
    /// left, and two machines served nothing. The fixed model is a ceiling,
    /// not a must: the pool steps down to what the rest can hold, then
    /// climbs back to the fixed model when it fits again.
    #[test]
    fn a_fixed_model_that_no_longer_fits_steps_down_and_back() {
        let pol = fixed("mid").with_min_members(2).with_step_down(true);
        let two = [node("a", 12), node("b", 12)];
        let d = decide_clusters(&catalog(), &two, &[], true, &pol);
        assert_eq!(d.start.len(), 1, "two machines must serve something");
        assert_ne!(d.start[0].model_id, "mid");
        let fallback = d.start[0].clone();
        let back = [node("a", 24), node("b", 24)];
        let up = decide_clusters(&catalog(), &back, &[&fallback], true, &pol);
        assert!(up.keep.is_empty());
        assert_eq!(up.start[0].model_id, "mid");
        // Not stable yet: the fallback keeps serving meanwhile.
        let wait = decide_clusters(&catalog(), &back, &[&fallback], false, &pol);
        assert_eq!(wait.keep, vec![0]);
        // Negative control: without step_down two small machines serve nothing.
        assert!(decide_clusters(&catalog(), &two, &[], true, &fixed("mid").with_min_members(2)).start.is_empty());
        assert!(!pol.fixed_fits(&catalog(), &two));
        assert!(pol.fixed_fits(&catalog(), &back));
    }

    /// A node without the patched engine heads only
    /// a model complete on its disk; one with it heads any. Negative
    /// control: with neither, no plan.
    #[test]
    fn only_a_capable_or_holding_node_heads() {
        let m = catalog().get("small").unwrap().clone();
        let stock = |id: &str, cached: bool| Candidate {
            share_only_head: Some(false),
            cached_models: if cached { vec!["small".into()] } else { vec![] },
            ..node(id, 30)
        };
        let patched = |id: &str| Candidate { share_only_head: Some(true), ..node(id, 12) };
        let two = [stock("a", false), stock("b", false)];
        assert!(fit_model(&m, &two.iter().collect::<Vec<_>>(), 8, 2).is_none(), "negative control: no one may head");
        let with_file = [stock("a", true), stock("b", false)];
        assert_eq!(fit_model(&m, &with_file.iter().collect::<Vec<_>>(), 8, 2).unwrap().head(), "a");
        let with_patch = [stock("a", false), patched("p")];
        assert_eq!(fit_model(&m, &with_patch.iter().collect::<Vec<_>>(), 8, 2).unwrap().head(), "p");
        // The operator's preferred head wins over free memory.
        let pref = [Candidate { free_ram_bytes: Some(1), preferred_head: true, ..patched("q") }, Candidate { free_ram_bytes: Some(99), ..patched("r") }];
        assert_eq!(fit_model(&m, &pref.iter().collect::<Vec<_>>(), 8, 2).unwrap().head(), "q");
        // ...and over a stock node that holds the file, when it can head
        // from its share. Negative control: a preferred node that cannot
        // (stock, no file) leaves the head to the holder.
        let held = [stock("pc", true), Candidate { preferred_head: true, ..patched("mac") }];
        assert_eq!(fit_model(&m, &held.iter().collect::<Vec<_>>(), 8, 2).unwrap().head(), "mac");
        let unable = [stock("pc", true), Candidate { preferred_head: true, ..stock("mac", false) }];
        assert_eq!(fit_model(&m, &unable.iter().collect::<Vec<_>>(), 8, 2).unwrap().head(), "pc");
        // With no preference, a holder still goes first among capable heads.
        let plain = [patched("p"), Candidate { cached_models: vec!["small".into()], ..patched("h") }];
        assert_eq!(fit_model(&m, &plain.iter().collect::<Vec<_>>(), 8, 2).unwrap().head(), "h");
    }

    /// POOL79: the head is the capable machine with the best measured
    /// average; one never measured ties with the best and the operator's
    /// preference, the file and free memory decide its first turn.
    /// Negative controls: nothing measured falls back to the preference;
    /// a fast measurement never makes an incapable node head.
    #[test]
    fn the_fastest_measured_head_wins() {
        let m = catalog().get("small").unwrap().clone();
        let patched = |id: &str, ms: Option<f64>| Candidate {
            share_only_head: Some(true),
            head_ms: ms.map(|ms| vec![("small".to_string(), ms)]).unwrap_or_default(),
            ..node(id, 12)
        };
        // Every candidate in the copy (the floor is their number).
        let head = |c: &[Candidate]| fit_model(&m, &c.iter().collect::<Vec<_>>(), 8, c.len()).unwrap().head().to_string();
        let pref = |c: Candidate| Candidate { preferred_head: true, ..c };
        assert_eq!(head(&[pref(patched("slow", Some(900.0))), patched("fast", Some(400.0))]), "fast", "measured beats preferred");
        assert_eq!(head(&[patched("fast", Some(400.0)), pref(patched("new", None)), patched("slow", Some(900.0))]), "new", "a preferred newcomer gets its first turn");
        assert_eq!(head(&[patched("fast", Some(400.0)), patched("new", None), patched("slow", Some(900.0))]), "fast", "a plain newcomer waits behind the best");
        assert_eq!(head(&[patched("a", None), pref(patched("b", None))]), "b", "nothing measured: the preference");
        let stock = Candidate { share_only_head: Some(false), head_ms: vec![("small".into(), 10.0)], ..node("stock", 30) };
        assert_eq!(head(&[stock, patched("p", Some(800.0))]), "p", "a stock node with no file cannot head however fast");
        // Another model's measurement does not count.
        let other = Candidate { head_ms: vec![("mid".into(), 50.0)], ..patched("other", None) };
        assert_eq!(head(&[patched("p", Some(800.0)), other]), "p");
    }

    /// POOL79: a stable copy moves to the machine among its own that heads
    /// it much faster. Negative controls: a small gain, an unstable pool,
    /// or no measurement of the alternative keep the copy.
    #[test]
    fn a_stable_copy_moves_to_a_much_faster_head() {
        let c = catalog();
        let pol = fixed("mid").with_min_members(2);
        let m = |id: &str, ms: Option<f64>| Candidate {
            share_only_head: Some(true),
            head_ms: ms.map(|ms| vec![("mid".to_string(), ms)]).unwrap_or_default(),
            ..node(id, 23)
        };
        let current = Plan {
            model_id: "mid".into(),
            members: vec![
                Member { node_id: "pc".into(), share_bytes: 20 * GIB, ram_bytes: 0 },
                Member { node_id: "mac".into(), share_bytes: 20 * GIB, ram_bytes: 0 },
            ],
        };
        let moved = decide_clusters(&c, &[m("pc", Some(2000.0)), m("mac", Some(300.0))], &[&current], true, &pol);
        assert!(moved.keep.is_empty(), "{moved:?}");
        assert_eq!(moved.start[0].head(), "mac");
        assert_eq!(moved.start[0].members.len(), 2);
        let small_gain = decide_clusters(&c, &[m("pc", Some(400.0)), m("mac", Some(300.0))], &[&current], true, &pol);
        assert_eq!(small_gain.keep, vec![0]);
        let unstable = decide_clusters(&c, &[m("pc", Some(2000.0)), m("mac", Some(300.0))], &[&current], false, &pol);
        assert_eq!(unstable.keep, vec![0]);
        let unmeasured = decide_clusters(&c, &[m("pc", Some(2000.0)), m("mac", None)], &[&current], true, &pol);
        assert_eq!(unmeasured.keep, vec![0], "an unmeasured alternative is no proven gain");
    }

    /// A machine that would first download its share
    /// stays out of a copy the machines holding the model can form alone
    /// (the PC at 0.75 MB/s held the 35B for 90 min). Negative controls:
    /// when the holders cannot form it, the downloader is taken; with
    /// nothing held anywhere, all machines are used as before. And a
    /// serving copy that runs from disk is not regrown onto a downloader.
    #[test]
    fn a_copy_forms_from_disk_without_a_machine_that_would_download() {
        let c = catalog();
        let policy = Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2).with_spread(true);
        let held = |id: &str, gib| Candidate { cached_models: vec!["mid".into()], ..node(id, gib) };
        let members = |d: &ClusterDecision| -> Vec<String> {
            let mut m: Vec<String> = d.start.iter().flat_map(|p| p.members.iter().map(|m| m.node_id.clone())).collect();
            m.sort();
            m
        };
        let nodes = [held("a", 30), held("b", 24), node("pc", 7)];
        let d = decide_clusters_with(&c, &nodes, &[], true, &policy, Demand::default());
        assert_eq!(members(&d), ["a", "b"], "from disk, the PC out");
        // The hub's staging plan still counts the PC, so it fetches its share ahead.
        let all = Policy { plan_all: true, ..policy.clone() };
        assert_eq!(members(&decide_clusters_with(&c, &nodes, &[], true, &all, Demand::default())), ["a", "b", "pc"]);
        // Negative control 1: the holders alone are too small.
        let nodes2 = [held("a", 30), node("b", 24), node("pc", 7)];
        let d2 = decide_clusters_with(&c, &nodes2, &[], true, &policy, Demand::default());
        assert!(members(&d2).contains(&"b".to_string()), "{:?}", members(&d2));
        // Negative control 2: nothing held, spread takes all three.
        let bare = [node("a", 30), node("b", 24), node("pc", 7)];
        let d3 = decide_clusters_with(&c, &bare, &[], true, &policy, Demand::default());
        assert_eq!(members(&d3), ["a", "b", "pc"]);
        // The serving copy on a and b is not regrown onto the PC.
        let serving = d.start[0].clone();
        let d4 = decide_clusters_with(&c, &nodes, &[&serving], true, &policy, Demand::default());
        assert_eq!((d4.keep.as_slice(), d4.start.len()), (&[0usize][..], 0), "kept, no download");
        // Once the PC holds its share it may join.
        let staged = [held("a", 30), held("b", 24), held("pc", 7)];
        let d5 = decide_clusters_with(&c, &staged, &[&serving], true, &policy, Demand::default());
        assert!(d5.keep.is_empty() && d5.start[0].members.len() == 3, "regrown once on disk: {d5:?}");
    }

    /// POOL72: a step-down takes a model already on disk when one can
    /// serve, on the machines that hold it, instead of downloading a
    /// stronger one. Negative control: with nothing cached it takes the
    /// strongest that fits, as before.
    #[test]
    fn a_step_down_prefers_what_is_on_disk() {
        let pol = fixed("big").with_min_members(2).with_step_down(true);
        let cached = |id: &str, gib, models: &[&str]| Candidate { cached_models: models.iter().map(|m| m.to_string()).collect(), ..node(id, gib) };
        let nodes = [cached("a", 24, &["small"]), cached("b", 24, &["small"]), node("c", 24)];
        let d = decide_clusters(&catalog(), &nodes, &[], true, &pol);
        assert_eq!(d.start.len(), 1);
        assert_eq!(d.start[0].model_id, "small", "on disk beats a download of mid");
        assert!(d.start[0].members.iter().all(|m| m.node_id != "c"), "only the machines that hold it");
        // One machine holds it: still no download for the head.
        let one = [cached("a", 24, &["small"]), node("b", 24), node("c", 24)];
        assert_eq!(decide_clusters(&catalog(), &one, &[], true, &pol).start[0].model_id, "small");
        let bare = [node("a", 24), node("b", 24), node("c", 24)];
        assert_eq!(decide_clusters(&catalog(), &bare, &[], true, &pol).start[0].model_id, "mid", "negative control");
    }

    /// Audit ESC-1: one replan of a pool that is already placed must not
    /// cost the square of its size. Four times the nodes cost about four
    /// times the work; the quadratic version this replaced cost sixteen.
    #[test]
    fn replanning_a_placed_pool_is_not_quadratic() {
        let policy = Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2);
        let cat = catalog();
        let cost = |n: usize| {
            let nodes: Vec<Candidate> = (0..n).map(|i| node(&format!("{i:064x}"), 24)).collect();
            let plans = decide_clusters(&cat, &nodes, &[], false, &policy).start;
            assert_eq!(plans.len(), n / 2);
            let refs: Vec<&Plan> = plans.iter().collect();
            (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    let d = decide_clusters(&cat, &nodes, &refs, true, &policy);
                    assert_eq!((d.keep.len(), d.start.len()), (n / 2, 0));
                    t.elapsed()
                })
                .min()
                .unwrap()
        };
        let (small, large) = (cost(2000), cost(8000));
        let ratio = large.as_secs_f64() / small.as_secs_f64();
        assert!(ratio < 9.0, "8000 nodes cost {ratio:.1}x of 2000 ({large:?} vs {small:?})");
    }
}

#[cfg(test)]
mod pool59_failover {
    use super::*;
    use crate::catalog::ModelFile;
    use crate::GIB;

    fn m(id: &str, rank: u32, gib: u64) -> ModelSpec {
        ModelSpec {
            id: id.into(),
            name: id.into(),
            rank,
            license: "MIT".into(),
            params_total_b: 1.0,
            params_active_b: 1.0,
            context: 8192,
            parallel: 1,
            overhead_pct: 0,
            head_bytes: 0,
            head_mapped_bytes: 0,
            min_engine_build: 0,
            files: vec![ModelFile { name: format!("{id}.gguf"), bytes: gib * GIB, sha256: "0".repeat(64), urls: vec![] }],
        }
    }
    fn cat() -> Catalog {
        Catalog::from_models(vec![m("big", 40, 60), m("mid", 30, 43), m("small", 25, 30)]).unwrap()
    }
    fn c(id: &str, gib: u64) -> Candidate {
        Candidate { node_id: id.into(), budget_bytes: gib * GIB, accel_bytes: gib * GIB, ..Default::default() }
    }
    fn plan(model: &str, ids: &[(&str, u64)]) -> Plan {
        Plan { model_id: model.into(), members: ids.iter().map(|(i, g)| Member { node_id: (*i).into(), share_bytes: g * GIB, ram_bytes: 0 }).collect() }
    }
    fn pol() -> Policy {
        Policy::new(DEFAULT_MAX_MEMBERS, Some("big".into())).with_min_members(2)
    }

    /// Today's pool (design §3): two 35 GiB Macs serve the 60 GiB model; the
    /// 11 and 6.7 GiB machines cannot replace either. The failover is the
    /// step-down on the three left, staged there. Negative control: a third
    /// big machine is a single-node rep and nothing steps down.
    #[test]
    fn todays_pool_stages_the_step_down() {
        let p = plan("big", &[("mac-a", 30), ("mac-b", 30)]);
        let cands = vec![c("mac-a", 35), c("mac-b", 35), c("mac-s", 11), c("pc", 7)];
        let f = failover(&cat(), &pol(), &cands, &p);
        assert_eq!(f.len(), 2);
        for x in &f {
            assert!(x.rep.is_empty(), "no reserve holds the big model: {x:?}");
            let fb = x.fallback.as_ref().expect("a step-down");
            assert_eq!(fb.model_id, "mid");
            assert!(!fb.contains(&x.member));
            assert!(x.stage("big").iter().all(|(_, model)| *model == "mid"));
        }
        let more = vec![c("mac-a", 35), c("mac-b", 35), c("mac-c", 35), c("pc", 7)];
        let f = failover(&cat(), &pol(), &more, &p);
        assert!(f.iter().all(|x| x.rep == vec!["mac-c".to_string()] && x.fallback.is_none()));
        assert_eq!(f[0].stage("big"), vec![("mac-c", "big")]);
    }

    /// The smallest single reserve that is enough, so the big one stays
    /// free; and a set when no single one is enough (design: rep is a set).
    #[test]
    fn rep_is_the_smallest_node_or_else_a_set() {
        let p = plan("big", &[("a", 30), ("b", 30)]);
        let cands = vec![c("a", 35), c("b", 35), c("r-big", 40), c("r-fit", 26), c("r-small", 10)];
        assert!(failover(&cat(), &pol(), &cands, &p).iter().all(|x| x.rep == vec!["r-fit".to_string()]));
        let pair = vec![c("a", 35), c("b", 35), c("s1", 14), c("s2", 14), c("s3", 3)];
        let f = failover(&cat(), &pol(), &pair, &p);
        assert!(f.iter().all(|x| x.rep == vec!["s1".to_string(), "s2".to_string()]), "{f:?}");
    }

    /// Design test 1: determinism. The same candidates in any order give the
    /// same failover, and calls repeat. Negative control: the answers are
    /// not trivially empty.
    #[test]
    fn failover_is_deterministic() {
        let p = plan("big", &[("mac-a", 30), ("mac-b", 30)]);
        let base = vec![c("mac-a", 35), c("mac-b", 35), c("x", 13), c("y", 13), c("z", 13), c("w", 4)];
        let want = failover(&cat(), &pol(), &base, &p);
        assert!(want.iter().any(|x| !x.rep.is_empty() || x.fallback.is_some()));
        let mut v = base.clone();
        for k in 0..12 {
            v.rotate_left(1);
            if k % 3 == 0 {
                v.reverse();
            }
            assert_eq!(failover(&cat(), &pol(), &v, &p), want);
        }
    }

    /// Design test 5: failover coverage. Whenever a single node outside the
    /// copy holds the model with the rest, `rep` is not empty, for every
    /// member, over many random pools.
    #[test]
    fn a_member_with_a_possible_rep_always_gets_one() {
        let mut seed = 7u64;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for _ in 0..300 {
            let n = 3 + rnd(6) as usize;
            let cands: Vec<Candidate> = (0..n).map(|i| c(&format!("n{i}"), 4 + rnd(40))).collect();
            let Some(p) = best_fit(&cat(), &cands, &pol()) else { continue };
            if p.model_id != "big" {
                continue;
            }
            for f in failover(&cat(), &pol(), &cands, &p) {
                let rest: Vec<&Candidate> = cands.iter().filter(|c| p.contains(&c.node_id) && c.node_id != f.member).collect();
                let single = cands.iter().filter(|r| !p.contains(&r.node_id)).any(|r| {
                    let mut s = rest.clone();
                    s.push(r);
                    fit_model(cat().get("big").unwrap(), &by_budget(s), pol().max_members, 2).is_some()
                });
                if single {
                    assert_eq!(f.rep.len(), 1, "{f:?}");
                }
                // A step-down only when no reserve set keeps the model.
                assert!(f.rep.is_empty() || f.fallback.is_none(), "{f:?}");
            }
        }
    }
}

#[cfg(test)]
mod qwen38_slack {
    use super::*;

    fn pool(fill: u64, ram: bool, model: &str) -> Vec<Candidate> {
        let f = |b: u64| b * fill / 100;
        let mac = 37_580_963_840u64;
        let (gpu, rammem) = (7_190_295_142u64, 10_173_474_816u64);
        vec![
            Candidate { node_id: "head-mac".into(), budget_bytes: f(mac), accel_bytes: f(mac), cached_models: vec![model.into()], ..Default::default() },
            Candidate { node_id: "work-mac".into(), budget_bytes: f(mac), accel_bytes: f(mac), ..Default::default() },
            Candidate { node_id: "pc".into(), budget_bytes: f(gpu + if ram { rammem } else { 0 }), accel_bytes: f(gpu), ..Default::default() },
        ]
    }

    /// The step before Q3_K_XL (2026-11-26): IQ3_XXS with 15 % slack and no
    /// RAM layers fits the two Macs alone; the PC, which would only slow the
    /// copy, stays out. Each Mac under 85 % of what it lends.
    #[test]
    fn iq3xxs_with_slack_runs_on_the_two_macs() {
        let c = Catalog::builtin();
        let id = "qwen3.8-flash-next-iq3xxs";
        let pol = Policy::new(DEFAULT_MAX_MEMBERS, Some(id.into())).with_min_members(2);
        let p = &decide_clusters(&c, &pool(85, false, id), &[], true, &pol).start[0];
        assert_eq!(p.members.len(), 2);
        assert!(!p.contains("pc"));
        assert!(p.members.iter().all(|m| m.share_bytes * 100 <= 37_580_963_840 * 85));
    }

    /// The head goes to the Mac whose owner's work leaves the most memory
    /// free, not the one that lends the most (a Mac that
    /// lent as much but ran at 14 % free crashed its head). Negative control:
    /// with no free-memory figure the order is the plan's.
    #[test]
    fn the_head_goes_where_most_memory_is_free() {
        let c = Catalog::builtin();
        let id = "qwen3.8-flash-next-iq3xxs";
        let mut pol = Policy::new(DEFAULT_MAX_MEMBERS, Some(id.into())).with_min_members(2);
        pol.spread = true;
        let mut nodes = pool(85, false, id);
        nodes[0].cached_models.clear();
        nodes[0].free_ram_bytes = Some(9 * crate::GIB);
        nodes[1].free_ram_bytes = Some(20 * crate::GIB);
        let p = decide_clusters(&c, &nodes, &[], true, &pol).start.remove(0);
        assert_eq!(p.head(), "work-mac");
        nodes[0].free_ram_bytes = None;
        nodes[1].free_ram_bytes = None;
        let p = decide_clusters(&c, &nodes, &[], true, &pol).start.remove(0);
        assert_eq!(p.head(), "head-mac", "plan order without figures");
    }

    /// Spread: IQ3_XXS on all three machines, the
    /// PC on its GPU only, each Mac with slack. Without the PC it still
    /// serves on the two Macs; once the PC is back and the pool stable, the
    /// copy grows to take it again (negative control: not before).
    #[test]
    fn spread_uses_every_machine_and_shrinks_without_one() {
        let c = Catalog::builtin();
        let id = "qwen3.8-flash-next-iq3xxs";
        let mut pol = Policy::new(DEFAULT_MAX_MEMBERS, Some(id.into())).with_min_members(2);
        pol.spread = true;
        let all = pool(85, false, id);
        let p = decide_clusters(&c, &all, &[], true, &pol).start.remove(0);
        eprintln!("spread: {:?}", p);
        assert_eq!(p.members.len(), 3);
        assert!(p.members.iter().all(|m| m.ram_bytes == 0));
        assert!(p.members.iter().all(|m| m.node_id == "pc" || m.share_bytes * 100 <= 37_580_963_840 * 85));
        let two: Vec<Candidate> = all.iter().filter(|c| c.node_id != "pc").cloned().collect();
        let small = decide_clusters(&c, &two, &[], true, &pol).start.remove(0);
        assert_eq!(small.members.len(), 2, "without the PC it serves on the Macs");
        assert!(decide_clusters(&c, &all, &[&small], false, &pol).start.is_empty(), "not before the pool is stable");
        let grown = decide_clusters(&c, &all, &[&small], true, &pol);
        assert!(grown.keep.is_empty() && grown.start[0].members.len() == 3, "then it grows");
        // A slow link does not keep a machine out when spreading.
        let mut slow = all.clone();
        slow[1].link = Some(LinkQuality { path: "direct".into(), rtt_ms: 5, ms_per_wait: 1.0 });
        slow[2].link = Some(LinkQuality { path: "direct".into(), rtt_ms: 5, ms_per_wait: 80.0 });
        assert_eq!(decide_clusters(&c, &slow, &[], true, &pol).start[0].members.len(), 3);
    }

    /// Two 48 GB Macs and an 8 GB-GPU PC: with the n-gram table
    /// mapped (not reserved), Q3_K_XL fits the two Macs; with 15 % of each
    /// machine's lent memory kept free and no layers in the PC's RAM it
    /// takes the PC's GPU as a third member, and every Mac stays under 85 %.
    /// Negative control: without the slack it packs the two Macs fuller.
    #[test]
    fn q3kxl_fits_with_slack_and_the_pc_gpu_only() {
        let c = Catalog::with_pending();
        let id = "qwen3.8-flash-next-q3kxl";
        let pol = Policy::new(DEFAULT_MAX_MEMBERS, Some(id.into())).with_min_members(2);
        let d = decide_clusters(&c, &pool(85, false, id), &[], true, &pol);
        let p = &d.start[0];
        assert_eq!(p.members.len(), 3);
        assert!(p.members.iter().all(|m| m.ram_bytes == 0), "no layers in system RAM");
        for m in &p.members {
            let lent = if m.node_id == "pc" { 7_190_295_142 } else { 37_580_963_840 };
            assert!(m.share_bytes * 100 <= lent * 85, "{} over 85 %", m.node_id);
        }
        let full = decide_clusters(&c, &pool(100, false, id), &[], true, &pol);
        assert_eq!(full.start[0].members.len(), 2, "no slack: the two Macs alone");
        assert!(full.start[0].members.iter().any(|m| m.share_bytes * 100 > 37_580_963_840 * 85));
    }

    /// POOL76: Qwen4-35B-A3B Q8_0 on the machines of today, 15 % slack, no
    /// RAM layers: its 21.76 GB n-gram table stays mapped on the head, so
    /// the resident part (~40 GB with overhead) fits the two Macs alone,
    /// each under 85 %. Negative control: with the table reserved like
    /// loaded tensors it needs more than the two Macs.
    #[test]
    fn qwen4_35b_q8_fits_the_two_macs_with_slack() {
        let c = Catalog::with_pending();
        let id = "qwen4-35b-a3b-q8";
        let pol = Policy::new(DEFAULT_MAX_MEMBERS, Some(id.into())).with_min_members(2);
        let p = &decide_clusters(&c, &pool(85, false, id), &[], true, &pol).start[0];
        assert_eq!(p.model_id, id);
        assert_eq!(p.members.len(), 2, "{p:?}");
        assert!(!p.contains("pc"));
        assert!(p.members.iter().all(|m| m.share_bytes * 100 <= 37_580_963_840 * 85));

        let mut loaded = c.get(id).unwrap().clone();
        loaded.head_bytes += loaded.head_mapped_bytes;
        loaded.head_mapped_bytes = 0;
        let only = Catalog::from_models(vec![loaded]).unwrap();
        let two_macs: Vec<Candidate> = pool(85, false, id).into_iter().filter(|c| c.node_id != "pc").collect();
        assert_eq!(best_fit(&only, &two_macs, &pol), None);
    }
}
