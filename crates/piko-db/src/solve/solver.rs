//! A conflict-driven clause-learning solver over a compiled [`Problem`].
//!
//! # Why a solver at all
//!
//! libalpm's `_alpm_resolvedeps` (`deps.c:788`) runs a greedy depth-first search. It takes the
//! first provider, recurses, and on failure rolls the accumulator back and gives up on that target.
//! It cannot back out of a choice that only turns out wrong later. It reports the failure as a
//! single `alpm_depmissing_t`.
//!
//! A solver is safe to substitute here because **libalpm's answer is this solver's first descent**.
//! ALPM offers exactly one candidate version per name per repository. So the search space is a
//! choice among providers, not a search over version ranges. [`Problem`] stores each requirement's
//! satisfiers in `resolvedep` preference order. [`Solver::decide`] always takes the first
//! unassigned literal of the first unsatisfied clause. [`crate::solve::fidelity`] reports where the
//! answer still differs.
//!
//! # Shape
//!
//! Textbook CDCL, deliberately unclever: two watched literals, unit propagation, 1UIP conflict
//! analysis, learned clauses, non-chronological backjumping.
//!
//! The one non-textbook part is the decision rule. A general SAT solver picks any unassigned
//! variable (VSIDS and similar heuristics). That would install packages nothing asked for, and
//! would not reproduce libalpm's ordering. Instead the default polarity is "not selected". A
//! decision is only ever made to *repair* a clause that is not yet satisfied, and selects the
//! highest-priority candidate that would satisfy it. This is how libsolv drives package solving.
//!
//! # Termination
//!
//! Bounded by [`crate::Limits::solve_max_conflicts`]. Exhausting it produces
//! [`crate::Error::SolveBudgetExhausted`], never a hang.

use std::collections::BTreeSet;

use crate::solve::SolvableId;
use crate::solve::clause::{ClauseId, Lit, Problem};
use crate::{Error, Limits, Result};

/// What a solved [`Problem`] selected.
#[derive(Clone, Debug)]
pub(crate) struct Solution {
    selected: Vec<SolvableId>,
    #[cfg(test)]
    conflicts: usize,
    #[cfg(test)]
    examined: usize,
}

impl Solution {
    /// The candidates the solver selected, in ascending id order.
    #[must_use]
    pub fn selected(&self) -> &[SolvableId] {
        &self.selected
    }

    /// How many times the search had to backtrack, the quantity
    /// [`crate::Limits::solve_max_conflicts`] caps.
    ///
    /// Zero does **not** by itself mean the answer equals libalpm's: unit propagation can reject
    /// libalpm's first choice with no decision ever retracted.
    /// [`solve::fidelity`](crate::solve::fidelity) measures that.
    #[cfg(test)]
    #[must_use]
    pub const fn conflicts(&self) -> usize {
        self.conflicts
    }
}

/// Why a [`Problem`] had no solution: the clauses that together cannot all hold.
///
/// This is the raw material for an explanation. Rendering it into a sentence needs the
/// [`crate::solve::Universe`] the ids came from. It is deliberately left as data here.
#[derive(Clone, Debug)]
pub(crate) struct Unsatisfiable {
    core: Vec<ClauseId>,
}

impl Unsatisfiable {
    /// The clauses forming the unsatisfiable core, in the order the search derived them.
    #[must_use]
    pub fn core(&self) -> &[ClauseId] {
        &self.core
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    /// A selection satisfying every clause.
    Satisfied(Solution),
    /// No selection can satisfy every clause.
    Unsatisfiable(Unsatisfiable),
}

/// Truth assignment for one candidate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Value {
    Unassigned,
    True,
    False,
}

/// A clause learned from a conflict, and what proves it.
///
/// The proof is what lets [`Solver::core_from`] name the problem clauses behind a learned one. A
/// core without them can hold no pin at all, and the planner then reports a request as impossible
/// when a removal solves it.
#[derive(Debug)]
struct Learned {
    literals: Vec<Lit>,
    /// The clauses that conflict analysis resolved into this one.
    antecedents: Box<[ClauseId]>,
    /// The candidates whose literals analysis left out, because level 0 already decides them.
    /// Nothing undoes level 0, so the reasons of these candidates stay valid.
    settled: Box<[SolvableId]>,
}

/// The clauses that can still need a decision, so [`Solver::decide`] does not scan the problem.
///
/// Only a *choice* is here: a clause with two or more positive literals. Propagation alone settles
/// any other. A choice needs a decision only once each of its negative literals is false, so it
/// waits until one of them becomes false. A choice that a decision then satisfies is set aside,
/// and comes back when the search undoes that decision.
///
/// Each clause is then examined once for each assignment that can change its answer. A scan from
/// the first clause for each decision is quadratic: 7.2 s -> 21 ms for a chain of 64 000 choices.
#[derive(Debug, Default)]
struct Agenda {
    /// For each candidate, the choices that hold its negative literal.
    choices: Vec<Vec<ClauseId>>,
    /// The choices to examine, in clause order.
    pending: BTreeSet<ClauseId>,
    /// The choices found satisfied, each with the decision level at which it was examined.
    satisfied: Vec<(u32, ClauseId)>,
    /// Next position in the trail whose choices are not in `pending` yet.
    queued: usize,
}

impl Agenda {
    fn new(problem: &Problem) -> Self {
        let mut choices = vec![Vec::new(); problem.solvables()];
        let mut pending = BTreeSet::new();
        for (id, clause) in problem.iter() {
            let literals = clause.literals();
            if literals.iter().filter(|literal| literal.expects()).count() < 2 {
                continue;
            }
            let mut waits = false;
            for literal in literals.iter().filter(|literal| literal.is_negative()) {
                if let Some(list) = choices.get_mut(literal.solvable().index()) {
                    list.push(id);
                    waits = true;
                }
            }
            if !waits {
                pending.insert(id);
            }
        }
        Self { choices, pending, satisfied: Vec::new(), queued: 0 }
    }

    /// Adds the choices that the assignments of `trail` made since the last call wake.
    fn queue(&mut self, trail: &[Lit]) {
        for literal in trail.get(self.queued..).unwrap_or(&[]) {
            if literal.expects()
                && let Some(choices) = self.choices.get(literal.solvable().index())
            {
                self.pending.extend(choices);
            }
        }
        self.queued = trail.len();
    }

    /// Takes back the choices examined above `level`, once the trail is cut to `trail_len`.
    fn backtrack_to(&mut self, level: u32, trail_len: usize) {
        while let Some((_, id)) = self.satisfied.pop_if(|(examined_at, _)| *examined_at > level) {
            self.pending.insert(id);
        }
        self.queued = self.queued.min(trail_len);
    }
}

/// A conflict-driven clause-learning solver.
#[derive(Debug)]
pub(crate) struct Solver<'p> {
    problem: &'p Problem,
    /// Clauses learned during search, appended after the problem's own.
    learned: Vec<Learned>,
    values: Vec<Value>,
    /// Decision level at which each candidate was assigned.
    levels: Vec<u32>,
    /// The clause that forced each assignment, or `None` for a decision.
    reasons: Vec<Option<ClauseId>>,
    /// Assignment order, for conflict analysis and backtracking.
    trail: Vec<Lit>,
    /// Index into `trail` where each decision level began.
    level_starts: Vec<usize>,
    /// For each literal (by `watch_index`), the clauses watching it. A clause is filed under
    /// the negation of each watched literal, so it is visited when that literal becomes false.
    watches: Vec<Vec<ClauseId>>,
    /// For each clause of two or more literals, the positions of its two watched literals.
    /// The clause's own literal order is never changed, because [`Solver::decide`] reads it
    /// as `resolvedep` preference order.
    watched: Vec<[usize; 2]>,
    /// Next unpropagated position in `trail`.
    propagated: usize,
    /// Empty until [`Self::solve`], because [`Self::refuted`] makes no choice.
    agenda: Agenda,
    conflicts: usize,
    #[cfg(test)]
    examined: usize,
    limits: Limits,
}

impl<'p> Solver<'p> {
    /// Prepares a solver for `problem`.
    #[must_use]
    pub fn new(problem: &'p Problem, limits: Limits) -> Self {
        let solvables = problem.solvables();
        Self {
            problem,
            learned: Vec::new(),
            values: vec![Value::Unassigned; solvables],
            levels: vec![0; solvables],
            reasons: vec![None; solvables],
            trail: Vec::new(),
            level_starts: Vec::new(),
            watches: vec![Vec::new(); solvables.saturating_mul(2)],
            watched: vec![[0, 1]; problem.len()],
            propagated: 0,
            agenda: Agenda::default(),
            conflicts: 0,
            #[cfg(test)]
            examined: 0,
            limits,
        }
    }

    /// Searches for a selection satisfying every clause.
    ///
    /// # Errors
    ///
    /// [`Error::SolveBudgetExhausted`] if the search exceeds
    /// [`crate::Limits::solve_max_conflicts`]. [`Error::SolveInconsistent`] if the selection
    /// breaks a clause, which is a defect in the solver.
    pub fn solve(mut self) -> Result<Outcome> {
        if let Some(conflict) = self.attach_all() {
            return Ok(Outcome::Unsatisfiable(Unsatisfiable { core: self.core_from(conflict) }));
        }
        self.agenda = Agenda::new(self.problem);

        loop {
            if let Some(conflict) = self.propagate() {
                if self.decision_level() == 0 {
                    return Ok(Outcome::Unsatisfiable(Unsatisfiable {
                        core: self.core_from(conflict),
                    }));
                }
                self.conflicts = self.conflicts.saturating_add(1);
                if self.conflicts > self.limits.solve_max_conflicts {
                    return Err(Error::SolveBudgetExhausted {
                        max: self.limits.solve_max_conflicts,
                    });
                }
                if !self.analyze_and_backjump(conflict) {
                    return Ok(Outcome::Unsatisfiable(Unsatisfiable {
                        core: self.core_from(conflict),
                    }));
                }
                continue;
            }

            match self.decide() {
                Some(literal) => {
                    self.level_starts.push(self.trail.len());
                    self.assign(literal, None);
                }
                None => return self.finish().map(Outcome::Satisfied),
            }
        }
    }

    /// The keys of the `groups` of which no literal can be true, as unit propagation alone proves.
    ///
    /// A group absent from the answer can still be impossible: that takes a search. A group in it
    /// is false in every solution. The answer is empty when the problem itself contradicts before
    /// any decision, because a group is then no part of the reason.
    pub fn refuted<'g, K>(mut self, groups: impl IntoIterator<Item = (K, &'g [Lit])>) -> Vec<K> {
        if self.attach_all().is_some() || self.propagate().is_some() {
            return Vec::new();
        }
        groups
            .into_iter()
            .filter(|(_, group)| group.iter().all(|literal| self.refutes(*literal)))
            .map(|(key, _)| key)
            .collect()
    }

    /// Whether propagating `literal` contradicts a clause. Leaves the assignment as it was.
    ///
    /// Called at level 0, with every consequence already propagated.
    fn refutes(&mut self, literal: Lit) -> bool {
        match self.value_of(literal) {
            Value::True => false,
            Value::False => true,
            Value::Unassigned => {
                self.level_starts.push(self.trail.len());
                self.assign(literal, None);
                let refuted = self.propagate().is_some();
                self.backtrack_to(0);
                refuted
            }
        }
    }

    /// Registers every problem clause in the watch lists. Seeds units, and detects up front a
    /// clause that is already false: an empty one, or a unit that an earlier unit contradicts.
    ///
    /// Returns the id of that clause, if there is one. It makes the problem unsatisfiable before
    /// the search begins.
    fn attach_all(&mut self) -> Option<ClauseId> {
        for (id, clause) in self.problem.iter() {
            match clause.literals() {
                [] => return Some(id),
                [unit] => {
                    let unit = *unit;
                    // A level-0 assignment: true in every solution, or an immediate
                    // contradiction with an earlier unit over the same candidate.
                    if self.value_of(unit) == Value::False {
                        return Some(id);
                    }
                    if self.value_of(unit) == Value::Unassigned {
                        self.assign(unit, Some(id));
                    }
                }
                literals => self.watch(id, literals, [0, 1]),
            }
        }
        None
    }

    /// Watches the literals at `positions` in a clause of two or more literals.
    fn watch(&mut self, id: ClauseId, literals: &[Lit], positions: [usize; 2]) {
        for position in positions {
            let Some(literal) = literals.get(position) else { continue };
            if let Some(list) = self.watches.get_mut(literal.negate().watch_index()) {
                list.push(id);
            }
        }
        match self.watched.get_mut(id.index()) {
            Some(slot) => *slot = positions,
            None => self.watched.push(positions),
        }
    }

    /// The literals of a clause, whether it came from the problem or from learning.
    fn literals_of(&self, id: ClauseId) -> &[Lit] {
        let count = self.problem.len();
        if id.index() < count {
            return self.problem.literals_of(id);
        }
        self.learned_clause(id).map_or(&[], |clause| clause.literals.as_slice())
    }

    /// The learned clause `id` names, or `None` for a clause of the problem.
    fn learned_clause(&self, id: ClauseId) -> Option<&Learned> {
        self.learned.get(id.index().checked_sub(self.problem.len())?)
    }

    /// The current value of a literal: `True` if it is satisfied under the assignment.
    fn value_of(&self, literal: Lit) -> Value {
        match self.values.get(literal.solvable().index()).copied() {
            Some(Value::Unassigned) | None => Value::Unassigned,
            Some(Value::True) => {
                if literal.expects() {
                    Value::True
                } else {
                    Value::False
                }
            }
            Some(Value::False) => {
                if literal.expects() {
                    Value::False
                } else {
                    Value::True
                }
            }
        }
    }

    fn decision_level(&self) -> u32 {
        u32::try_from(self.level_starts.len()).unwrap_or(u32::MAX)
    }

    /// Records `literal` as true, with the clause that forced it (or `None` for a decision).
    fn assign(&mut self, literal: Lit, reason: Option<ClauseId>) {
        let index = literal.solvable().index();
        let level = self.decision_level();
        if let Some(slot) = self.values.get_mut(index) {
            *slot = if literal.expects() { Value::True } else { Value::False };
        }
        if let Some(slot) = self.levels.get_mut(index) {
            *slot = level;
        }
        if let Some(slot) = self.reasons.get_mut(index) {
            *slot = reason;
        }
        self.trail.push(literal);
    }

    /// Propagates every consequence of the current assignment.
    ///
    /// Returns the first clause found to be false, if any.
    fn propagate(&mut self) -> Option<ClauseId> {
        while let Some(literal) = self.trail.get(self.propagated).copied() {
            self.propagated = self.propagated.saturating_add(1);

            // Clauses watching the literal that just became false. The list is moved out,
            // not cloned. `visit_watch` needs `&mut self`, and cloning would be quadratic on
            // a real problem, where a popular literal is watched by thousands of clauses.
            //
            // Conflict analysis may append to this same list, because a learned clause starts
            // watching its own literals. So whatever arrived while it was taken is merged
            // back, not dropped.
            let Some(slot) = self.watches.get_mut(literal.watch_index()) else { continue };
            let watching = std::mem::take(slot);
            let mut kept = Vec::with_capacity(watching.len());

            let mut conflict = None;
            let mut pending = watching.into_iter();
            for id in pending.by_ref() {
                match self.visit_watch(id, literal.negate()) {
                    Visit::Moved => {}
                    Visit::Kept => kept.push(id),
                    Visit::Conflict => {
                        kept.push(id);
                        conflict = Some(id);
                        break;
                    }
                }
            }
            kept.extend(pending);

            if let Some(slot) = self.watches.get_mut(literal.watch_index()) {
                kept.append(slot);
                *slot = kept;
            }
            if conflict.is_some() {
                return conflict;
            }
        }
        None
    }

    /// Re-examines a watched clause after its watched literal `falsified` became false.
    ///
    /// The two-watched-literal invariant: a clause's two watches are its last two literals to
    /// become false. So a clause is false, or forces its last literal, only after a watch
    /// becomes false, and this visit sees it. The false watch moves to another literal that is
    /// not false. If there is none, the other watch is forced, or the clause is false.
    ///
    /// Moving the watch is what keeps a clause of three or more literals honest. A clause
    /// that kept its first two watches forever would never be visited again once both were
    /// false, whatever became of the rest.
    fn visit_watch(&mut self, id: ClauseId, falsified: Lit) -> Visit {
        let Some(&[first, second]) = self.watched.get(id.index()) else { return Visit::Kept };
        let literals = self.literals_of(id);
        let (moving, other) = if literals.get(first) == Some(&falsified) {
            (first, second)
        } else if literals.get(second) == Some(&falsified) {
            (second, first)
        } else {
            return Visit::Kept;
        };
        let Some(other_literal) = literals.get(other).copied() else { return Visit::Kept };
        let other_value = self.value_of(other_literal);
        if other_value == Value::True {
            return Visit::Kept;
        }

        let replacement = literals
            .iter()
            .enumerate()
            .find(|(position, literal)| {
                *position != first
                    && *position != second
                    && self.value_of(**literal) != Value::False
            })
            .map(|(position, literal)| (position, *literal));
        if let Some((position, literal)) = replacement {
            if let Some(list) = self.watches.get_mut(literal.negate().watch_index()) {
                list.push(id);
            }
            if let Some(slot) = self.watched.get_mut(id.index()) {
                *slot = if moving == first { [position, second] } else { [first, position] };
            }
            return Visit::Moved;
        }

        match other_value {
            Value::Unassigned => {
                self.assign(other_literal, Some(id));
                Visit::Kept
            }
            Value::False | Value::True => Visit::Conflict,
        }
    }

    /// Chooses the next candidate to select: the first unassigned literal of the first clause that
    /// is not satisfied yet.
    ///
    /// [`Problem`] holds requirements in `resolvedep` preference order, and [`Agenda`] gives the
    /// clauses in clause order, so this reproduces libalpm's greedy choice exactly.
    ///
    /// Called once propagation is complete. Returns `None` when every clause is satisfied. That is
    /// the answer.
    fn decide(&mut self) -> Option<Lit> {
        self.agenda.queue(&self.trail);
        let mut decision = None;
        while let Some(id) = self.agenda.pending.first().copied() {
            #[cfg(test)]
            {
                self.examined = self.examined.saturating_add(1);
            }
            decision = self.open_literal(id);
            if decision.is_some() {
                break;
            }
            self.agenda.pending.remove(&id);
            self.agenda.satisfied.push((self.decision_level(), id));
        }
        #[cfg(test)]
        assert_eq!(decision, self.first_open_literal(), "the agenda misses a clause");
        decision
    }

    /// The literal to select for the clause `id`, or `None` if the clause is satisfied.
    ///
    /// An unassigned candidate defaults to "not selected". So a negative literal over one is
    /// already true under the interpretation [`Self::finish`] applies.
    fn open_literal(&self, id: ClauseId) -> Option<Lit> {
        let mut candidate = None;
        for literal in self.literals_of(id) {
            match self.value_of(*literal) {
                Value::True => return None,
                Value::Unassigned if literal.is_negative() => return None,
                Value::Unassigned => candidate = candidate.or(Some(*literal)),
                Value::False => {}
            }
        }
        candidate
    }

    /// What [`Self::decide`] must return, from a scan of every clause.
    #[cfg(test)]
    fn first_open_literal(&self) -> Option<Lit> {
        self.problem.iter().find_map(|(id, _)| self.open_literal(id))
    }

    /// Derives a learned clause from `conflict` by 1UIP resolution, then backjumps.
    ///
    /// Returns `false` if the conflict resolves to a clause false at level 0. That means the
    /// problem is unsatisfiable.
    fn analyze_and_backjump(&mut self, conflict: ClauseId) -> bool {
        let level = self.decision_level();
        let mut seen = vec![false; self.values.len()];
        let mut learned: Vec<Lit> = Vec::new();
        let mut antecedents: Vec<ClauseId> = Vec::new();
        let mut settled: Vec<SolvableId> = Vec::new();
        let mut at_level = 0_usize;
        let mut index = self.trail.len();
        let mut reason = Some(conflict);
        let mut pivot: Option<Lit> = None;

        loop {
            if let Some(id) = reason {
                antecedents.push(id);
                for literal in self.literals_of(id).to_vec() {
                    if pivot.is_some_and(|p| p.solvable() == literal.solvable()) {
                        continue;
                    }
                    let slot = literal.solvable().index();
                    if seen.get(slot).copied().unwrap_or(true) {
                        continue;
                    }
                    if let Some(flag) = seen.get_mut(slot) {
                        *flag = true;
                    }
                    let literal_level = self.levels.get(slot).copied().unwrap_or(0);
                    if literal_level >= level {
                        at_level = at_level.saturating_add(1);
                    } else if literal_level > 0 {
                        learned.push(literal);
                    } else {
                        settled.push(literal.solvable());
                    }
                }
            }

            // Walk back down the trail to the most recent seen assignment at this level.
            let mut current = None;
            while index > 0 {
                index = index.saturating_sub(1);
                let Some(literal) = self.trail.get(index).copied() else { continue };
                if seen.get(literal.solvable().index()).copied().unwrap_or(false) {
                    current = Some(literal);
                    break;
                }
            }
            let Some(literal) = current else { return false };

            at_level = at_level.saturating_sub(1);
            if at_level == 0 {
                // `literal` is the unique implication point: negate it to form the clause.
                learned.push(literal.negate());
                break;
            }
            reason = self.reasons.get(literal.solvable().index()).copied().flatten();
            pivot = Some(literal);
        }

        // The asserting literal must come first so the clause propagates after the backjump.
        // The second watch must be the literal assigned deepest, which the backjump keeps
        // false. It becomes unassigned first on a later backtrack, before any other one.
        let last = learned.len().saturating_sub(1);
        learned.swap(0, last);
        let deepest = learned
            .iter()
            .enumerate()
            .skip(1)
            .max_by_key(|(_, literal)| self.levels.get(literal.solvable().index()).copied())
            .map_or(0, |(position, _)| position);
        if deepest > 1 {
            learned.swap(1, deepest);
        }

        let backjump = learned
            .iter()
            .skip(1)
            .map(|literal| self.levels.get(literal.solvable().index()).copied().unwrap_or(0))
            .max()
            .unwrap_or(0);

        self.backtrack_to(backjump);

        let Some(asserting) = learned.first().copied() else { return false };
        let id = self.add_learned(Learned {
            literals: learned,
            antecedents: antecedents.into_boxed_slice(),
            settled: settled.into_boxed_slice(),
        });
        self.assign(asserting, Some(id));
        true
    }

    /// Stores a learned clause and starts watching it.
    fn add_learned(&mut self, clause: Learned) -> ClauseId {
        let id = ClauseId::from_raw(
            u32::try_from(self.problem.len().saturating_add(self.learned.len()))
                .unwrap_or(u32::MAX),
        );
        if clause.literals.len() >= 2 {
            self.watch(id, &clause.literals, [0, 1]);
        } else {
            self.watched.push([0, 1]);
        }
        self.learned.push(clause);
        id
    }

    /// Undoes every assignment made above `level`.
    fn backtrack_to(&mut self, level: u32) {
        let target = level as usize;
        while self.level_starts.len() > target {
            let Some(start) = self.level_starts.pop() else { break };
            while self.trail.len() > start {
                let Some(literal) = self.trail.pop() else { break };
                let slot = literal.solvable().index();
                if let Some(value) = self.values.get_mut(slot) {
                    *value = Value::Unassigned;
                }
                if let Some(reason) = self.reasons.get_mut(slot) {
                    *reason = None;
                }
            }
        }
        self.propagated = self.trail.len();
        self.agenda.backtrack_to(level, self.trail.len());
    }

    /// The problem clauses that together prove `conflict`, a clause false at level 0.
    ///
    /// The walk follows the refutation back. Each candidate leads to the clause that forced it,
    /// and that clause to its other candidates. A learned clause is a derived fact, not something
    /// a user could act on, so the clauses it was resolved from take its place.
    fn core_from(&self, conflict: ClauseId) -> Vec<ClauseId> {
        let mut core = Vec::new();
        // The guards gate the expansion. A clause forces a literal whose reason is that same
        // clause, so without them the walk does not end.
        let mut seen_clauses = vec![false; self.problem.len().saturating_add(self.learned.len())];
        let mut seen_candidates = vec![false; self.values.len()];

        let candidates_of = |id| self.literals_of(id).iter().map(|literal| literal.solvable());
        let mut clauses = vec![conflict];
        let mut candidates: Vec<SolvableId> = candidates_of(conflict).collect();
        loop {
            if let Some(id) = clauses.pop() {
                if !first_visit(&mut seen_clauses, id.index()) {
                    continue;
                }
                match self.learned_clause(id) {
                    None => core.push(id),
                    Some(learned) => {
                        clauses.extend(&learned.antecedents);
                        candidates.extend(&learned.settled);
                    }
                }
            } else if let Some(candidate) = candidates.pop() {
                if first_visit(&mut seen_candidates, candidate.index())
                    && let Some(reason) = self.reasons.get(candidate.index()).copied().flatten()
                {
                    clauses.push(reason);
                    candidates.extend(candidates_of(reason));
                }
            } else {
                break;
            }
        }

        core.sort_unstable();
        core
    }

    /// Collects the selected candidates once every clause is satisfied.
    ///
    /// Checks the selection against every problem clause before returning it, with an
    /// unassigned candidate read as not selected. A plan is installed as root, so a selection
    /// that breaks a clause is refused rather than trusted.
    ///
    /// # Errors
    ///
    /// [`Error::SolveInconsistent`] if a problem clause does not hold.
    fn finish(self) -> Result<Solution> {
        let holds = |literal: &Lit| match self.value_of(*literal) {
            Value::True => true,
            Value::False => false,
            Value::Unassigned => literal.is_negative(),
        };
        if let Some((id, _)) =
            self.problem.iter().find(|(_, clause)| !clause.literals().iter().any(holds))
        {
            return Err(Error::SolveInconsistent { clause: id.index() });
        }

        let mut selected: Vec<SolvableId> = self
            .values
            .iter()
            .enumerate()
            .filter(|(_, value)| **value == Value::True)
            .filter_map(|(index, _)| u32::try_from(index).ok().map(SolvableId::from_raw))
            .collect();
        selected.sort_unstable();
        Ok(Solution {
            selected,
            #[cfg(test)]
            conflicts: self.conflicts,
            #[cfg(test)]
            examined: self.examined,
        })
    }
}

/// Marks `slot` in `seen`, and returns whether it was not marked yet.
fn first_visit(seen: &mut [bool], slot: usize) -> bool {
    seen.get_mut(slot).is_some_and(|flag| !std::mem::replace(flag, true))
}

/// What a visit to a watched clause did with the watch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Visit {
    /// The clause still watches the literal that became false.
    Kept,
    /// The watch moved to another literal, which is not false.
    Moved,
    /// Every literal of the clause is false.
    Conflict,
}

/// Kinds of clause a core is made of.
#[cfg(test)]
#[must_use]
pub(crate) fn core_kinds(
    problem: &Problem,
    core: &[ClauseId],
) -> Vec<crate::solve::clause::ClauseKind> {
    core.iter().filter_map(|id| problem.get(*id).map(|clause| clause.kind())).collect()
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;
    use crate::solve::clause::ClauseKind;

    /// `1` needs `0`, `2` needs `1`, and `0` is excluded, so neither can be true. `3` needs `0`
    /// or `4`, and `4` is free. Each answer leaves the solver ready for the next group.
    #[test]
    fn propagation_refutes_a_whole_chain_and_nothing_with_a_way_out() {
        let kind = |raw| ClauseKind::Excluded { excluded: id(raw) };
        let negative = |raw| Lit::negative(id(raw));
        let mut problem = Problem::new(5);
        problem.add([negative(0)], kind(0));
        problem.add([negative(1), pos(0)], kind(1));
        problem.add([negative(2), pos(1)], kind(2));
        problem.add([negative(3), pos(0), pos(4)], kind(3));
        let groups = [vec![pos(3)], vec![pos(2)], vec![pos(1)], vec![pos(4)], vec![pos(2), pos(3)]];

        let refuted = Solver::new(&problem, Limits::default())
            .refuted(groups.iter().enumerate().map(|(index, group)| (index, group.as_slice())));
        assert_eq!(refuted, [1, 2], "a group with one possible literal is not refuted");

        problem.add([pos(0)], kind(0));
        let refuted = Solver::new(&problem, Limits::default())
            .refuted(groups.iter().enumerate().map(|(index, group)| (index, group.as_slice())));
        assert!(refuted.is_empty(), "the problem contradicts itself, whatever the group");
    }

    fn id(raw: u32) -> SolvableId {
        SolvableId::from_raw(raw)
    }

    fn pos(raw: u32) -> Lit {
        Lit::positive(id(raw))
    }

    fn neg(raw: u32) -> Lit {
        Lit::negative(id(raw))
    }

    /// A `Requires`-tagged clause; the tag is irrelevant to solving, only to explaining.
    fn requires(problem: &mut Problem, dependent: u32, literals: impl IntoIterator<Item = Lit>) {
        problem.add(literals, ClauseKind::Requires { dependent: id(dependent), dependency: 0 });
    }

    fn solve(problem: &Problem) -> Outcome {
        Solver::new(problem, Limits::default()).solve().unwrap()
    }

    fn selected(problem: &Problem) -> Vec<u32> {
        match solve(problem) {
            Outcome::Satisfied(solution) => solution.selected().iter().map(|id| id.get()).collect(),
            Outcome::Unsatisfiable(_) => panic!("expected a solution"),
        }
    }

    #[test]
    fn an_empty_problem_selects_nothing() {
        let problem = Problem::new(4);
        assert_eq!(selected(&problem), Vec::<u32>::new());
    }

    /// Nothing is installed unless something requires it. The default polarity is "not
    /// selected", which stops the solver from installing the whole repository.
    #[test]
    fn candidates_no_clause_mentions_are_left_unselected() {
        let mut problem = Problem::new(5);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        assert_eq!(selected(&problem), [0]);
    }

    #[test]
    fn a_unit_target_pulls_its_single_dependency() {
        let mut problem = Problem::new(3);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        requires(&mut problem, 0, [neg(0), pos(1)]);
        assert_eq!(selected(&problem), [0, 1]);
    }

    #[test]
    fn dependencies_are_followed_transitively() {
        let mut problem = Problem::new(4);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        requires(&mut problem, 0, [neg(0), pos(1)]);
        requires(&mut problem, 1, [neg(1), pos(2)]);
        requires(&mut problem, 2, [neg(2), pos(3)]);
        assert_eq!(selected(&problem), [0, 1, 2, 3]);
    }

    /// A chain of `n` packages where each one needs the next, or a spare that nothing selects. The
    /// clauses run from the end of the chain to its start, so the one a decision wakes always comes
    /// before those already examined.
    #[test]
    fn a_decision_examines_only_the_clauses_it_wakes() {
        let links = 500_u32;
        let mut problem = Problem::new(1001);
        for link in (0..links).rev() {
            requires(&mut problem, link, [neg(link), pos(link + 1), pos(link + 1 + links)]);
        }
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });

        let Outcome::Satisfied(solution) = solve(&problem) else { panic!("expected a solution") };
        let chosen: Vec<u32> = solution.selected().iter().map(|id| id.get()).collect();
        assert_eq!(chosen, (0..=links).collect::<Vec<_>>());
        assert!(solution.examined <= 1000, "{} clauses examined", solution.examined);
    }

    /// The heart of the fidelity claim. With several providers and no conflict, the solver
    /// chooses the first listed one. The search never backtracks.
    #[test]
    fn the_first_listed_provider_wins_without_any_backtracking() {
        let mut problem = Problem::new(4);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        requires(&mut problem, 0, [neg(0), pos(1), pos(2), pos(3)]);

        match solve(&problem) {
            Outcome::Satisfied(solution) => {
                assert_eq!(
                    solution.selected().iter().map(|id| id.get()).collect::<Vec<_>>(),
                    [0, 1]
                );
                assert_eq!(solution.conflicts(), 0, "a greedy descent must resolve no conflicts");
            }
            Outcome::Unsatisfiable(_) => panic!("expected a solution"),
        }
    }

    /// The case libalpm cannot handle. The first provider conflicts with something already
    /// required, so the solver must back out and take the second.
    #[test]
    fn a_conflicting_first_choice_is_backed_out_of() {
        let mut problem = Problem::new(4);
        // target 0 requires (1 or 2); target 3 is also required; 1 conflicts with 3.
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        problem.add([pos(3)], ClauseKind::Target { target: id(3) });
        requires(&mut problem, 0, [neg(0), pos(1), pos(2)]);
        problem.add([neg(1), neg(3)], ClauseKind::Conflicts { declarer: id(1), other: id(3) });

        match solve(&problem) {
            Outcome::Satisfied(solution) => {
                let chosen: Vec<_> = solution.selected().iter().map(|id| id.get()).collect();
                assert_eq!(chosen, [0, 2, 3], "must fall back to the second provider");
            }
            Outcome::Unsatisfiable(_) => panic!("expected the solver to find the fallback"),
        }
    }

    #[test]
    fn a_dependency_with_no_satisfier_is_unsatisfiable() {
        let mut problem = Problem::new(2);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        // An empty requirement clause: the encoder found no candidate at all.
        requires(&mut problem, 0, []);

        match solve(&problem) {
            Outcome::Unsatisfiable(unsat) => assert!(!unsat.core().is_empty()),
            Outcome::Satisfied(_) => panic!("expected unsatisfiable"),
        }
    }

    #[test]
    fn two_targets_that_directly_conflict_are_unsatisfiable() {
        let mut problem = Problem::new(2);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        problem.add([pos(1)], ClauseKind::Target { target: id(1) });
        problem.add([neg(0), neg(1)], ClauseKind::Conflicts { declarer: id(0), other: id(1) });

        match solve(&problem) {
            Outcome::Unsatisfiable(unsat) => {
                let kinds = core_kinds(&problem, unsat.core());
                assert!(
                    kinds.iter().any(|kind| matches!(kind, ClauseKind::Conflicts { .. })),
                    "the core must name the conflict: {kinds:?}"
                );
            }
            Outcome::Satisfied(_) => panic!("expected unsatisfiable"),
        }
    }

    /// Two versions of one package cannot both be selected, and a target forces which.
    #[test]
    fn at_most_one_candidate_per_name_is_enforced() {
        let mut problem = Problem::new(3);
        problem.add_at_most_one(&[id(0), id(1)]);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        problem.add([neg(1), pos(2)], ClauseKind::Requires { dependent: id(1), dependency: 0 });

        let chosen = selected(&problem);
        assert!(chosen.contains(&0));
        assert!(!chosen.contains(&1), "both versions must not be selected: {chosen:?}");
    }

    /// A chain whose far end conflicts with the target is rejected *without* backtracking. Unit
    /// propagation runs the implication backwards from the conflict at level 0.
    ///
    /// libalpm cannot do this. `_alpm_resolvedeps` would take the first provider (1), pull 3, then
    /// pull 4. It would discover only at `_alpm_sync_prepare`'s conflict step that 4 cannot coexist
    /// with the target, a hard `ALPM_ERR_CONFLICTING_DEPS`.
    #[test]
    fn a_chain_that_conflicts_with_the_target_is_rejected_by_propagation_alone() {
        let mut problem = Problem::new(8);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        // 0 requires (1 or 2). Choosing 1 would force 3, which forces 4, which conflicts
        // with 0. So ¬4, ¬3 and ¬1 are all forced before any decision is taken.
        requires(&mut problem, 0, [neg(0), pos(1), pos(2)]);
        requires(&mut problem, 1, [neg(1), pos(3)]);
        requires(&mut problem, 3, [neg(3), pos(4)]);
        problem.add([neg(4), neg(0)], ClauseKind::Conflicts { declarer: id(4), other: id(0) });

        match solve(&problem) {
            Outcome::Satisfied(solution) => {
                let chosen: Vec<_> = solution.selected().iter().map(|id| id.get()).collect();
                assert_eq!(chosen, [0, 2], "must reject the whole 1 -> 3 -> 4 chain");
                assert_eq!(solution.conflicts(), 0, "propagation alone suffices here");
            }
            Outcome::Unsatisfiable(_) => panic!("expected the solver to find the alternative"),
        }
    }

    /// A case propagation genuinely cannot settle. Two independent choices have first-listed
    /// options that are incompatible, so the search must retract a decision and backjump.
    #[test]
    fn an_incompatible_first_choice_forces_a_real_backjump() {
        let mut problem = Problem::new(8);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        // Two open choices: nothing is forced at level 0, so a decision has to be made.
        requires(&mut problem, 0, [neg(0), pos(1), pos(2)]);
        requires(&mut problem, 0, [neg(0), pos(5), pos(6)]);
        // Taking 1 rules out both ways of satisfying the second choice.
        problem.add([neg(1), neg(5)], ClauseKind::Conflicts { declarer: id(1), other: id(5) });
        problem.add([neg(1), neg(6)], ClauseKind::Conflicts { declarer: id(1), other: id(6) });

        match solve(&problem) {
            Outcome::Satisfied(solution) => {
                let chosen: Vec<_> = solution.selected().iter().map(|id| id.get()).collect();
                assert!(chosen.contains(&0));
                assert!(chosen.contains(&2), "must fall back to the second provider: {chosen:?}");
                assert!(!chosen.contains(&1), "1 is incompatible with both: {chosen:?}");
                assert!(solution.conflicts() > 0, "this genuinely requires backtracking");
            }
            Outcome::Unsatisfiable(_) => panic!("expected the solver to unwind and recover"),
        }
    }

    /// A cyclic dependency is ordinary for a solver. Only the *ordering* step has to care
    /// about it, and libalpm treats a cycle as a warning, not an error.
    #[test]
    fn a_dependency_cycle_solves_without_trouble() {
        let mut problem = Problem::new(3);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        requires(&mut problem, 0, [neg(0), pos(1)]);
        requires(&mut problem, 1, [neg(1), pos(0)]);
        assert_eq!(selected(&problem), [0, 1]);
    }

    /// Termination is guaranteed by the budget, not by the learning scheme being correct.
    /// The problem needs a real backjump, so a zero budget is exhausted on the first
    /// conflict, and a budget of exactly the conflicts the search needs still solves it.
    #[test]
    fn the_conflict_budget_is_enforced() {
        let mut problem = Problem::new(8);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        requires(&mut problem, 0, [neg(0), pos(1), pos(2)]);
        requires(&mut problem, 0, [neg(0), pos(5), pos(6)]);
        problem.add([neg(1), neg(5)], ClauseKind::Conflicts { declarer: id(1), other: id(5) });
        problem.add([neg(1), neg(6)], ClauseKind::Conflicts { declarer: id(1), other: id(6) });

        let needed = match solve(&problem) {
            Outcome::Satisfied(solution) => solution.conflicts(),
            Outcome::Unsatisfiable(_) => panic!("the problem is satisfiable"),
        };
        assert!(needed > 0, "the budget is only tested if the search meets a conflict");

        let exhausted = Limits { solve_max_conflicts: 0, ..Limits::default() };
        assert!(matches!(
            Solver::new(&problem, exhausted).solve(),
            Err(Error::SolveBudgetExhausted { max: 0 })
        ));

        let enough = Limits { solve_max_conflicts: needed, ..Limits::default() };
        assert!(matches!(Solver::new(&problem, enough).solve(), Ok(Outcome::Satisfied(_))));
    }

    #[test]
    fn a_conflict_between_two_optional_providers_does_not_make_it_unsatisfiable() {
        let mut problem = Problem::new(4);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        requires(&mut problem, 0, [neg(0), pos(1), pos(2)]);
        requires(&mut problem, 0, [neg(0), pos(3)]);
        problem.add([neg(1), neg(3)], ClauseKind::Conflicts { declarer: id(1), other: id(3) });

        let chosen = selected(&problem);
        assert_eq!(chosen, [0, 2, 3]);
    }

    /// A requirement of four literals whose first two watches become false before the rest.
    ///
    /// Candidates: 0 = `d`, 1 = `z`, 2 = `w`, 3 = `v`, 4 = `u`, 5..=7 = `p1`..`p3`. `d` needs
    /// one of `p1`..`p3`. Deciding `z` rules out `p1`, and deciding `v` rules out `p2` and
    /// `p3`, so the requirement is false with its first two watches (`¬d`, `p1`) false long
    /// before its last literal is. Only a watch that moves to `p2`, then `p3`, sees it.
    #[test]
    fn a_requirement_whose_watches_fell_first_is_still_enforced() {
        let mut problem = Problem::new(8);
        problem.add([pos(0)], ClauseKind::Target { target: id(0) });
        requires(&mut problem, 0, [pos(1), pos(2)]);
        problem.add([neg(1), neg(5)], ClauseKind::Conflicts { declarer: id(1), other: id(5) });
        requires(&mut problem, 0, [pos(3), pos(4)]);
        problem.add([neg(3), neg(6)], ClauseKind::Conflicts { declarer: id(3), other: id(6) });
        problem.add([neg(3), neg(7)], ClauseKind::Conflicts { declarer: id(3), other: id(7) });
        requires(&mut problem, 0, [neg(0), pos(5), pos(6), pos(7)]);

        let chosen = selected(&problem);
        assert!(
            [5, 6, 7].iter().any(|provider| chosen.contains(provider)),
            "the requirement of 0 must have a provider: {chosen:?}"
        );
        assert_holds(&problem, &chosen);
    }

    /// Every clause holds under `chosen`, with a candidate not listed read as not selected.
    fn assert_holds(problem: &Problem, chosen: &[u32]) {
        for (clause, content) in problem.iter() {
            let holds = content
                .literals()
                .iter()
                .any(|literal| chosen.contains(&literal.solvable().get()) == literal.expects());
            assert!(holds, "clause {clause:?} is broken by {chosen:?}");
        }
    }

    /// The solver against an exhaustive search, over random clause sets small enough to
    /// enumerate. A selection it returns must satisfy every clause. It may report no solution
    /// only when no selection exists, and the clauses of its core alone must already allow none.
    #[test]
    fn the_answer_agrees_with_an_exhaustive_search() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            u32::try_from(state % bound).unwrap()
        };

        let mut satisfied = 0;
        let mut refused = 0;
        for _ in 0..20_000 {
            let solvables = 2 + next(7);
            let mut problem = Problem::new(solvables as usize);
            for _ in 0..1 + next(14) {
                let literals: Vec<Lit> = (0..1 + next(5))
                    .map(|_| {
                        let candidate = next(u64::from(solvables));
                        if next(3) == 0 { neg(candidate) } else { pos(candidate) }
                    })
                    .collect();
                requires(&mut problem, 0, literals);
            }

            let exists = |among: &dyn Fn(ClauseId) -> bool| {
                (0..1_u32 << solvables).any(|mask| {
                    problem.iter().filter(|(id, _)| among(*id)).all(|(_, clause)| {
                        clause.literals().iter().any(|literal| {
                            (mask & (1 << literal.solvable().get()) != 0) == literal.expects()
                        })
                    })
                })
            };

            match solve(&problem) {
                Outcome::Satisfied(solution) => {
                    let chosen: Vec<u32> = solution.selected().iter().map(|id| id.get()).collect();
                    assert_holds(&problem, &chosen);
                    satisfied += 1;
                }
                Outcome::Unsatisfiable(unsat) => {
                    assert!(!exists(&|_| true), "a solution exists for {problem:?}");
                    let core = unsat.core();
                    assert!(
                        !exists(&|id| core.contains(&id)),
                        "the core {core:?} allows a solution for {problem:?}"
                    );
                    refused += 1;
                }
            }
        }
        assert!(satisfied > 1_000 && refused > 1_000, "{satisfied} satisfied, {refused} refused");
    }
}
