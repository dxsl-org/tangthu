//! Clean-room `datafrog` (`MIT OR Apache-2.0`) Fixpoint Executor with Virtual Predicates
//! (`*fts_match`, `*vec_similar`) for Stage 3 dynamic graph rules.

use crate::stage3::ast::{
    bind_and_validate, bind_atom, parse_goal, parse_program, Atom, BodyLiteral, HornRule,
    RuleError, Term, VirtualAtom,
};
use crate::stage3::magic_sets::rewrite_magic_sets;
use crate::stage3::stratifier::stratify;
use datafrog::{Iteration, Relation, Variable};
use std::collections::{BTreeSet, HashMap};
use tangthu_types::SymbolId;

/// Canonical 3-slot tuple key stored inside `datafrog::Relation` (unused columns padded with `0`).
/// Supports predicates of arity 1, 2, or 3 uniformly with zero heap allocation per fact.
pub type Tuple3 = (u32, u32, u32);

/// Callback bridge letting Stage 3 Datalog rules invoke external FTS5 and vector search indices.
pub trait VirtualPredicateProvider {
    fn resolve_symbol(&self, name: &str) -> Option<SymbolId>;
    fn fts_match(&self, query: &str, top_k: usize) -> Vec<SymbolId>;
    fn vec_similar(&self, seed: &Term, top_k: usize) -> Vec<SymbolId>;
}

/// No-op virtual provider backed by a simple symbol lookup table (useful for pure graph tests).
#[derive(Default)]
pub struct StaticSymbolProvider {
    pub symbols: HashMap<String, SymbolId>,
    pub fts_results: HashMap<String, Vec<SymbolId>>,
    pub vec_results: HashMap<String, Vec<SymbolId>>,
}

impl VirtualPredicateProvider for StaticSymbolProvider {
    fn resolve_symbol(&self, name: &str) -> Option<SymbolId> {
        self.symbols.get(name).copied()
    }

    fn fts_match(&self, query: &str, top_k: usize) -> Vec<SymbolId> {
        self.fts_results
            .get(query)
            .map(|v| v.iter().copied().take(top_k).collect())
            .unwrap_or_default()
    }

    fn vec_similar(&self, seed: &Term, top_k: usize) -> Vec<SymbolId> {
        let key = match seed {
            Term::StrLit(s) | Term::SymbolName(s) => s.clone(),
            Term::Sym(sym) => sym.0.to_string(),
            _ => return Vec::new(),
        };
        self.vec_results
            .get(&key)
            .map(|v| v.iter().copied().take(top_k).collect())
            .unwrap_or_default()
    }
}

/// In-memory EDB fact store passed into the Stage 3 executor.
#[derive(Clone, Debug, Default)]
pub struct FactStore {
    /// Predicate name -> sorted tuples (arity 1..=3 encoded as `(a, b, c)`).
    pub relations: HashMap<String, Vec<Tuple3>>,
}

impl FactStore {
    pub fn insert_1(&mut self, pred: &str, a: SymbolId) {
        self.relations
            .entry(pred.to_string())
            .or_default()
            .push((a.0, 0, 0));
    }

    pub fn insert_2(&mut self, pred: &str, a: SymbolId, b: SymbolId) {
        self.relations
            .entry(pred.to_string())
            .or_default()
            .push((a.0, b.0, 0));
    }

    pub fn insert_3(&mut self, pred: &str, a: SymbolId, b: SymbolId, c: SymbolId) {
        self.relations
            .entry(pred.to_string())
            .or_default()
            .push((a.0, b.0, c.0));
    }
}

/// Result of executing a Stage 3 Datalog query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<SymbolId>>,
}

/// Compiles (`parse` -> `bind` -> `Magic Sets` -> `Tarjan SCC stratify`) and executes a dynamic
/// Horn-clause Datalog query using `datafrog`.
pub fn evaluate_query<P: VirtualPredicateProvider>(
    program_src: &str,
    goal_src: &str,
    base_facts: &FactStore,
    provider: &P,
) -> Result<QueryResult, RuleError> {
    let parsed_prog = parse_program(program_src)?;
    let parsed_goal = parse_goal(goal_src)?;

    let bound_prog = bind_and_validate(&parsed_prog, |name| provider.resolve_symbol(name))?;
    let bound_goal = bind_atom(&parsed_goal, &mut |name| provider.resolve_symbol(name))?;

    // Magic Sets optimization
    let magic = rewrite_magic_sets(&bound_prog, &bound_goal);

    // Stratification (rejects negative cycles via Tarjan SCC)
    let strata = stratify(&magic.program)?;

    // Materialized finished relations across strata
    let mut store: HashMap<String, Relation<Tuple3>> = base_facts
        .relations
        .iter()
        .map(|(k, v)| (k.clone(), Relation::from_vec(v.clone())))
        .collect();

    // Seed magic demand predicates
    for (magic_pred, seed_terms) in &magic.magic_seeds {
        let mut tuple = (0u32, 0u32, 0u32);
        if let Some(Term::Sym(s)) = seed_terms.first() {
            tuple.0 = s.0;
        }
        if let Some(Term::Sym(s)) = seed_terms.get(1) {
            tuple.1 = s.0;
        }
        if let Some(Term::Sym(s)) = seed_terms.get(2) {
            tuple.2 = s.0;
        }
        let mut vec = store
            .get(magic_pred)
            .map(|r| r.elements.clone())
            .unwrap_or_default();
        vec.push(tuple);
        store.insert(magic_pred.clone(), Relation::from_vec(vec));
    }

    // Execute each stratum to fixpoint using `datafrog::Iteration`
    for stratum in strata {
        let mut iteration = Iteration::new();
        let mut vars: HashMap<String, Variable<Tuple3>> = HashMap::new();

        for pred in &stratum.predicates {
            let var = iteration.variable::<Tuple3>(pred);
            if let Some(existing) = store.get(pred) {
                var.insert(existing.clone());
            }
            vars.insert(pred.clone(), var);
        }

        // Pre-evaluate virtual predicates once per stratum (immutable external search indices)
        let virtual_cache = materialize_virtuals(&stratum.rules, provider);

        // Move any pre-seeded tuples into `recent` before pass 0.
        let _ = iteration.changed();

        // Fixpoint loop: evaluates pass 0 unconditionally (so rules driven solely by lower
        // strata / virtual predicates fire), then iterates until `iteration.changed()` is false.
        loop {
            // Snapshot current tuples of stratum variables for multi-way body joins
            let mut snapshot: HashMap<String, Vec<Tuple3>> = HashMap::new();
            for (pred, var) in &vars {
                let mut rows = Vec::new();
                for rel in var.stable.borrow().iter() {
                    rows.extend_from_slice(&rel.elements);
                }
                rows.extend_from_slice(&var.recent.borrow().elements);
                rows.sort_unstable();
                rows.dedup();
                snapshot.insert(pred.clone(), rows);
            }

            let mut derived: HashMap<String, Vec<Tuple3>> = HashMap::new();
            for (rule_idx, rule) in stratum.rules.iter().enumerate() {
                let new_tuples = eval_rule_step(
                    rule,
                    rule_idx,
                    &store,
                    &snapshot,
                    &virtual_cache,
                );
                if !new_tuples.is_empty() {
                    derived
                        .entry(rule.head.predicate.clone())
                        .or_default()
                        .extend(new_tuples);
                }
            }

            for (pred, tuples) in derived {
                if let Some(var) = vars.get(&pred) {
                    var.insert(Relation::from_vec(tuples));
                }
            }

            if !iteration.changed() {
                break;
            }
        }

        for (pred, var) in vars {
            store.insert(pred, var.complete());
        }
    }

    // Project final goal relation
    let mut columns = Vec::new();
    let mut var_positions = Vec::new();
    for (idx, term) in magic.goal.terms.iter().enumerate() {
        if let Term::Var(v) = term {
            if v != "_" {
                columns.push(v.clone());
                var_positions.push(idx);
            }
        }
    }

    let mut rows_set: BTreeSet<Vec<SymbolId>> = BTreeSet::new();
    if let Some(rel) = store.get(&magic.goal.predicate) {
        for &(a, b, c) in &rel.elements {
            let vals = [a, b, c];
            let mut matches = true;
            for (idx, term) in magic.goal.terms.iter().enumerate() {
                if let Term::Sym(expected) = term {
                    if vals[idx] != expected.0 {
                        matches = false;
                        break;
                    }
                }
            }
            if matches {
                let row: Vec<SymbolId> = var_positions.iter().map(|&p| SymbolId(vals[p])).collect();
                rows_set.insert(row);
            }
        }
    }

    Ok(QueryResult {
        columns,
        rows: rows_set.into_iter().collect(),
    })
}

fn materialize_virtuals<P: VirtualPredicateProvider>(
    rules: &[HornRule],
    provider: &P,
) -> HashMap<(usize, usize), Vec<SymbolId>> {
    let mut out = HashMap::new();
    for (r_idx, rule) in rules.iter().enumerate() {
        for (l_idx, lit) in rule.body.iter().enumerate() {
            if let BodyLiteral::Virtual(v) = lit {
                let syms = match v {
                    VirtualAtom::FtsMatch { query, top_k, .. } => {
                        provider.fts_match(query, *top_k)
                    }
                    VirtualAtom::VecSimilar { seed, top_k, .. } => {
                        provider.vec_similar(seed, *top_k)
                    }
                };
                out.insert((r_idx, l_idx), syms);
            }
        }
    }
    out
}

/// Evaluates one Horn rule body using `datafrog` `from_join` and `from_antijoin` primitives.
fn eval_rule_step(
    rule: &HornRule,
    rule_idx: usize,
    lower_store: &HashMap<String, Relation<Tuple3>>,
    stratum_snapshot: &HashMap<String, Vec<Tuple3>>,
    virtual_cache: &HashMap<(usize, usize), Vec<SymbolId>>,
) -> Vec<Tuple3> {
    // Collect active variable bindings as a vector of maps `(var_name -> u32)`.
    let mut bindings: Vec<HashMap<String, u32>> = vec![HashMap::new()];

    // Step A: Join positive and virtual literals using datafrog-indexed hash/sort joins.
    for (lit_idx, lit) in rule.body.iter().enumerate() {
        match lit {
            BodyLiteral::Virtual(v) => {
                let out_var = match v {
                    VirtualAtom::FtsMatch { out_var, .. }
                    | VirtualAtom::VecSimilar { out_var, .. } => out_var,
                };
                let syms = virtual_cache
                    .get(&(rule_idx, lit_idx))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                bindings = join_unary_var(bindings, out_var, syms);
            }
            BodyLiteral::Positive(atom) => {
                let tuples = lookup_tuples(&atom.predicate, lower_store, stratum_snapshot);
                bindings = join_atom_datafrog(bindings, atom, tuples);
            }
            BodyLiteral::Negative(_) => {}
        }
        if bindings.is_empty() {
            return Vec::new();
        }
    }

    // Step B: Apply stratified negative literals via `datafrog::from_antijoin`.
    for lit in &rule.body {
        if let BodyLiteral::Negative(neg) = lit {
            let excluded = lower_store
                .get(&neg.predicate)
                .cloned()
                .unwrap_or_else(|| Relation::from_vec(Vec::new()));
            bindings = antijoin_atom_datafrog(bindings, neg, &excluded);
            if bindings.is_empty() {
                return Vec::new();
            }
        }
    }

    // Step C: Project head tuple `(a, b, c)`
    let mut heads = Vec::with_capacity(bindings.len());
    for env in bindings {
        let mut out = [0u32; 3];
        let mut ok = true;
        for (idx, term) in rule.head.terms.iter().enumerate() {
            match term {
                Term::Sym(s) => out[idx] = s.0,
                Term::Var(v) => {
                    if let Some(&val) = env.get(v) {
                        out[idx] = val;
                    } else {
                        ok = false;
                        break;
                    }
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            heads.push((out[0], out[1], out[2]));
        }
    }
    heads
}

fn lookup_tuples<'a>(
    pred: &str,
    lower_store: &'a HashMap<String, Relation<Tuple3>>,
    stratum_snapshot: &'a HashMap<String, Vec<Tuple3>>,
) -> &'a [Tuple3] {
    if let Some(v) = stratum_snapshot.get(pred) {
        v.as_slice()
    } else if let Some(rel) = lower_store.get(pred) {
        rel.elements.as_slice()
    } else {
        &[]
    }
}

fn join_unary_var(
    bindings: Vec<HashMap<String, u32>>,
    var_name: &str,
    syms: &[SymbolId],
) -> Vec<HashMap<String, u32>> {
    let mut next = Vec::new();
    for env in bindings {
        if let Some(&existing) = env.get(var_name) {
            if syms.iter().any(|s| s.0 == existing) {
                next.push(env);
            }
        } else {
            for &s in syms {
                let mut cloned = env.clone();
                cloned.insert(var_name.to_string(), s.0);
                next.push(cloned);
            }
        }
    }
    next
}

/// Joins current partial bindings with `atom` using a `datafrog::Iteration` `from_join`
/// when a shared join key exists (turning quadratic nested loops into $O(N \log N)$ merge-joins).
fn join_atom_datafrog(
    bindings: Vec<HashMap<String, u32>>,
    atom: &Atom,
    tuples: &[Tuple3],
) -> Vec<HashMap<String, u32>> {
    if tuples.is_empty() || bindings.is_empty() {
        return Vec::new();
    }

    // Find first already-bound variable in `atom` to serve as the sorted `datafrog` join key.
    let join_pos = atom.terms.iter().enumerate().find_map(|(pos, t)| match t {
        Term::Var(v) if v != "_" && bindings[0].contains_key(v) => Some((pos, v.clone())),
        _ => None,
    });

    let mut next = Vec::new();
    if let Some((pos, ref join_var)) = join_pos {
        let mut iter = Iteration::new();
        let left = iter.variable::<(u32, usize)>("left");
        let right = iter.variable::<(u32, Tuple3)>("right");
        let joined = iter.variable::<(usize, Tuple3)>("joined");

        let left_rows: Vec<(u32, usize)> = bindings
            .iter()
            .enumerate()
            .filter_map(|(i, env)| env.get(join_var).map(|&k| (k, i)))
            .collect();
        let right_rows: Vec<(u32, Tuple3)> = tuples
            .iter()
            .filter(|&&t| tuple_matches_constants(t, atom))
            .map(|&t| (tuple_col(t, pos), t))
            .collect();

        left.insert(Relation::from_vec(left_rows));
        right.insert(Relation::from_vec(right_rows));
        while iter.changed() {
            joined.from_join(&left, &right, |&_k, &env_idx, &tup| (env_idx, tup));
        }
        let pairs = joined.complete();
        for &(env_idx, tup) in &pairs.elements {
            if let Some(merged) = unify_env(&bindings[env_idx], atom, tup) {
                next.push(merged);
            }
        }
    } else {
        for &tup in tuples {
            if !tuple_matches_constants(tup, atom) {
                continue;
            }
            for env in &bindings {
                if let Some(merged) = unify_env(env, atom, tup) {
                    next.push(merged);
                }
            }
        }
    }
    next
}

/// Applies a stratified negated atom via `datafrog::Variable::from_antijoin`.
fn antijoin_atom_datafrog(
    bindings: Vec<HashMap<String, u32>>,
    neg: &Atom,
    excluded: &Relation<Tuple3>,
) -> Vec<HashMap<String, u32>> {
    if excluded.elements.is_empty() || bindings.is_empty() {
        return bindings;
    }
    let mut iter = Iteration::new();
    let cand = iter.variable::<(Tuple3, usize)>("cand");
    let kept = iter.variable::<usize>("kept");

    let mut cand_rows = Vec::with_capacity(bindings.len());
    for (idx, env) in bindings.iter().enumerate() {
        let mut key = [0u32; 3];
        for (pos, term) in neg.terms.iter().enumerate() {
            match term {
                Term::Sym(s) => key[pos] = s.0,
                Term::Var(v) => key[pos] = *env.get(v).unwrap_or(&0),
                _ => {}
            }
        }
        cand_rows.push(((key[0], key[1], key[2]), idx));
    }

    cand.insert(Relation::from_vec(cand_rows));
    while iter.changed() {
        kept.from_antijoin(&cand, excluded, |&_tup, &env_idx| env_idx);
    }
    let surviving = kept.complete();
    surviving
        .elements
        .iter()
        .map(|&idx| bindings[idx].clone())
        .collect()
}

fn tuple_col(t: Tuple3, pos: usize) -> u32 {
    match pos {
        0 => t.0,
        1 => t.1,
        _ => t.2,
    }
}

fn tuple_matches_constants(t: Tuple3, atom: &Atom) -> bool {
    let vals = [t.0, t.1, t.2];
    for (pos, term) in atom.terms.iter().enumerate() {
        if let Term::Sym(expected) = term {
            if vals[pos] != expected.0 {
                return false;
            }
        }
    }
    true
}

fn unify_env(env: &HashMap<String, u32>, atom: &Atom, tup: Tuple3) -> Option<HashMap<String, u32>> {
    let vals = [tup.0, tup.1, tup.2];
    let mut out = env.clone();
    for (pos, term) in atom.terms.iter().enumerate() {
        match term {
            Term::Sym(expected) => {
                if vals[pos] != expected.0 {
                    return None;
                }
            }
            Term::Var(v) if v == "_" => {}
            Term::Var(v) => {
                if let Some(&existing) = out.get(v) {
                    if existing != vals[pos] {
                        return None;
                    }
                } else {
                    out.insert(v.clone(), vals[pos]);
                }
            }
            _ => return None,
        }
    }
    Some(out)
}
