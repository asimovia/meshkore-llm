//! Which nodes serve the active model, and how much of it each one holds.
//!
//! Rules, in order:
//!
//! 1. The highest-ranked model whose footprint fits the lending nodes.
//! 2. As few nodes as possible: every extra node is one more network hop per
//!    generated token. Nodes are taken largest budget first.
//! 3. Each member holds a share proportional to its budget, so no node goes
//!    over what its owner lends.
//! 4. A working plan is kept while it stays feasible. Moving to a bigger
//!    model reloads weights on every member, which takes minutes, so an
//!    upgrade waits until the pool has been stable for a while (the caller
//!    decides that and passes `upgrade_allowed`). A plan that stops being
//!    feasible is replaced at once.

use serde::{Deserialize, Serialize};

use crate::catalog::{Catalog, ModelSpec};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub node_id: String,
    pub budget_bytes: u64,
    /// Models already complete on this node's disk. Only the head reads the
    /// GGUF file, so a member that has it is preferred as head.
    pub cached_models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub node_id: String,
    /// Bytes of the model footprint placed on this node.
    pub share_bytes: u64,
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

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Upper bound on nodes in one plan. Past this the per-token network
    /// cost outweighs the bigger model.
    pub max_members: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self { max_members: 8 }
    }
}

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
pub fn best_fit(catalog: &Catalog, candidates: &[Candidate], policy: Policy) -> Option<Plan> {
    let mut sorted: Vec<&Candidate> = candidates.iter().filter(|c| c.budget_bytes > 0).collect();
    sorted.sort_by(|a, b| b.budget_bytes.cmp(&a.budget_bytes).then_with(|| a.node_id.cmp(&b.node_id)));

    catalog.ranked().iter().find_map(|model| fit_model(model, &sorted, policy))
}

/// Decide whether to keep `current` or move to a new plan.
pub fn decide(
    catalog: &Catalog,
    candidates: &[Candidate],
    current: Option<&Plan>,
    upgrade_allowed: bool,
    policy: Policy,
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

fn fit_model(model: &ModelSpec, sorted: &[&Candidate], policy: Policy) -> Option<Plan> {
    let footprint = model.footprint_bytes();
    let mut taken = 0usize;
    let mut total: u128 = 0;
    for c in sorted.iter().take(policy.max_members) {
        taken += 1;
        total += c.budget_bytes as u128;
        if total >= footprint as u128 {
            break;
        }
    }
    if total < footprint as u128 {
        return None;
    }

    let chosen = &sorted[..taken];
    let mut members: Vec<Member> = chosen
        .iter()
        .map(|c| Member {
            node_id: c.node_id.clone(),
            share_bytes: (footprint as u128 * c.budget_bytes as u128 / total) as u64,
        })
        .collect();
    // Integer division leaves a few bytes unassigned; the largest member
    // takes them, and its budget has the most room.
    let assigned: u64 = members.iter().map(|m| m.share_bytes).sum();
    members[0].share_bytes += footprint - assigned;

    // Shares travel with their node; only the head position moves.
    if let Some(i) = chosen.iter().position(|c| c.cached_models.iter().any(|m| m == &model.id)) {
        members.swap(0, i);
    }

    Some(Plan { model_id: model.id.clone(), members })
}

fn still_feasible(plan: &Plan, candidates: &[Candidate]) -> bool {
    plan.members.iter().all(|m| {
        candidates
            .iter()
            .any(|c| c.node_id == m.node_id && c.budget_bytes >= m.share_bytes)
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
            files: vec![ModelFile {
                name: format!("{id}.gguf"),
                bytes: weights_gib * GIB,
                sha256: "0".repeat(64),
                urls: vec![],
            }],
        }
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
        Candidate { node_id: id.into(), budget_bytes: gib * GIB, cached_models: vec![] }
    }

    #[test]
    fn member_with_cached_model_becomes_head() {
        let mut b = node("b", 20);
        b.cached_models = vec!["mid".into()];
        let plan = best_fit(&catalog(), &[node("a", 30), b], Policy::default()).unwrap();
        assert_eq!(plan.head(), "b");
        let b_share = plan.members.iter().find(|m| m.node_id == "b").unwrap().share_bytes;
        assert_eq!(b_share, 16 * GIB);
    }

    #[test]
    fn picks_strongest_model_that_fits() {
        let plan = best_fit(&catalog(), &[node("a", 23), node("b", 23)], Policy::default()).unwrap();
        assert_eq!(plan.model_id, "mid");
        assert_eq!(plan.members.len(), 2);
    }

    #[test]
    fn uses_fewest_nodes_largest_first() {
        // 40 GiB fits on c + a; b and d stay out of the route.
        let nodes = [node("a", 20), node("b", 4), node("c", 30), node("d", 10)];
        let plan = best_fit(&catalog(), &nodes, Policy::default()).unwrap();
        assert_eq!(plan.model_id, "mid");
        let ids: Vec<&str> = plan.members.iter().map(|m| m.node_id.as_str()).collect();
        assert_eq!(ids, ["c", "a"]);
        assert_eq!(plan.head(), "c");
    }

    #[test]
    fn shares_are_proportional_sum_to_footprint_and_respect_budgets() {
        let nodes = [node("a", 30), node("b", 20)];
        let plan = best_fit(&catalog(), &nodes, Policy::default()).unwrap();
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
            decide(&catalog(), &[node("a", 4)], None, true, Policy::default()),
            Decision::Idle
        );
        assert_eq!(best_fit(&catalog(), &[], Policy::default()), None);
    }

    #[test]
    fn max_members_caps_the_route() {
        let nodes: Vec<Candidate> = (0..10).map(|i| node(&format!("n{i}"), 10)).collect();
        let plan = best_fit(&catalog(), &nodes, Policy { max_members: 3 }).unwrap();
        assert_eq!(plan.model_id, "small");
        assert!(plan.members.len() <= 3);
    }

    #[test]
    fn keeps_current_plan_when_new_nodes_join() {
        let first = [node("a", 23)];
        let Decision::Switch(plan) = decide(&catalog(), &first, None, true, Policy::default()) else {
            panic!("expected a plan");
        };
        assert_eq!(plan.model_id, "small");

        // A second node makes "mid" possible, but the pool is not yet stable.
        let grown = [node("a", 23), node("b", 23)];
        assert_eq!(decide(&catalog(), &grown, Some(&plan), false, Policy::default()), Decision::Keep);

        // Once stable, upgrade.
        match decide(&catalog(), &grown, Some(&plan), true, Policy::default()) {
            Decision::Switch(p) => assert_eq!(p.model_id, "mid"),
            other => panic!("expected upgrade, got {other:?}"),
        }
    }

    #[test]
    fn member_leaving_forces_replan_even_without_stability() {
        let grown = [node("a", 23), node("b", 23)];
        let Decision::Switch(plan) = decide(&catalog(), &grown, None, true, Policy::default()) else {
            panic!("expected a plan");
        };
        assert_eq!(plan.model_id, "mid");

        let shrunk = [node("a", 23)];
        match decide(&catalog(), &shrunk, Some(&plan), false, Policy::default()) {
            Decision::Switch(p) => assert_eq!(p.model_id, "small"),
            other => panic!("expected downgrade, got {other:?}"),
        }
    }

    #[test]
    fn budget_shrinking_below_share_forces_replan() {
        let nodes = [node("a", 23), node("b", 23)];
        let Decision::Switch(plan) = decide(&catalog(), &nodes, None, true, Policy::default()) else {
            panic!("expected a plan");
        };
        let lowered = [node("a", 23), node("b", 5)];
        assert!(matches!(
            decide(&catalog(), &lowered, Some(&plan), false, Policy::default()),
            Decision::Switch(_)
        ));
    }
}
