//! Clean-room Tarjan Strongly Connected Components (SCC) Stratifier for Stage 3 Datalog rules.
//!
//! Rejects any program containing a cycle through a negated predicate (`RuleError::NegativeCycle`)
//! and returns evaluation strata in bottom-up topological order.

use crate::stage3::ast::{BodyLiteral, DatalogProgram, HornRule, RuleError};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct Stratum {
    pub predicates: Vec<String>,
    pub rules: Vec<HornRule>,
}

/// Stratifies `program` via Tarjan's SCC algorithm over the predicate dependency graph.
pub fn stratify(program: &DatalogProgram) -> Result<Vec<Stratum>, RuleError> {
    let mut nodes: BTreeSet<String> = BTreeSet::new();
    // head_pred -> Vec<(dep_pred, is_negative)>
    let mut adj: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new();

    for rule in &program.rules {
        nodes.insert(rule.head.predicate.clone());
        let entry = adj.entry(rule.head.predicate.clone()).or_default();
        for lit in &rule.body {
            match lit {
                BodyLiteral::Positive(a) => {
                    nodes.insert(a.predicate.clone());
                    entry.push((a.predicate.clone(), false));
                }
                BodyLiteral::Negative(a) => {
                    nodes.insert(a.predicate.clone());
                    entry.push((a.predicate.clone(), true));
                }
                BodyLiteral::Virtual(_) => {}
            }
        }
    }

    let node_list: Vec<String> = nodes.into_iter().collect();
    let idx_of: HashMap<&str, usize> = node_list
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();

    let n = node_list.len();
    let mut graph: Vec<Vec<(usize, bool)>> = vec![Vec::new(); n];
    for (head, deps) in &adj {
        let u = idx_of[head.as_str()];
        for (dep, neg) in deps {
            let v = idx_of[dep.as_str()];
            graph[u].push((v, *neg));
        }
    }

    // Tarjan's SCC (produces components in reverse topological order: dependencies first!)
    struct Tarjan<'a> {
        graph: &'a [Vec<(usize, bool)>],
        index: usize,
        indices: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        sccs: Vec<Vec<usize>>,
    }

    impl<'a> Tarjan<'a> {
        fn strongconnect(&mut self, v: usize) {
            self.indices[v] = Some(self.index);
            self.lowlink[v] = self.index;
            self.index += 1;
            self.stack.push(v);
            self.on_stack[v] = true;

            for &(w, _) in &self.graph[v] {
                if self.indices[w].is_none() {
                    self.strongconnect(w);
                    self.lowlink[v] = self.lowlink[v].min(self.lowlink[w]);
                } else if self.on_stack[w] {
                    self.lowlink[v] = self.lowlink[v].min(self.indices[w].unwrap());
                }
            }

            if self.lowlink[v] == self.indices[v].unwrap() {
                let mut comp = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack[w] = false;
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                self.sccs.push(comp);
            }
        }
    }

    let mut tarjan = Tarjan {
        graph: &graph,
        index: 0,
        indices: vec![None; n],
        lowlink: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    for v in 0..n {
        if tarjan.indices[v].is_none() {
            tarjan.strongconnect(v);
        }
    }

    // Verify no SCC contains a negative internal edge.
    let mut strata = Vec::new();
    for comp in tarjan.sccs {
        let comp_set: HashSet<usize> = comp.iter().copied().collect();
        for &u in &comp {
            for &(v, is_neg) in &graph[u] {
                if is_neg && comp_set.contains(&v) {
                    return Err(RuleError::NegativeCycle {
                        predicate: node_list[u].clone(),
                    });
                }
            }
        }
        let pred_names: Vec<String> = comp.iter().map(|&u| node_list[u].clone()).collect();
        let pred_set: HashSet<&str> = pred_names.iter().map(String::as_str).collect();
        let rules: Vec<HornRule> = program
            .rules
            .iter()
            .filter(|r| pred_set.contains(r.head.predicate.as_str()))
            .cloned()
            .collect();
        if !rules.is_empty() {
            strata.push(Stratum {
                predicates: pred_names,
                rules,
            });
        }
    }

    Ok(strata)
}
