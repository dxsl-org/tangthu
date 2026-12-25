//! Clean-room Magic Sets (Sideways Information Passing) Rewriter for Stage 3 Datalog queries.
//!
//! When a goal binds one or more arguments (e.g., `reachable(:seed, Y)`), generates
//! `magic_<pred>_<bf_mask>` demand predicates so fixpoint evaluation explores only the
//! reachable cone from the bound query constants rather than materializing the full graph.

use crate::stage3::ast::{Atom, BodyLiteral, DatalogProgram, HornRule, Term};
use std::collections::{HashSet, VecDeque};

/// Output of Magic Sets rewriting: rewritten rules + seed magic facts (`pred_name -> tuples`).
#[derive(Clone, Debug)]
pub struct MagicRewriteResult {
    pub program: DatalogProgram,
    pub goal: Atom,
    pub magic_seeds: Vec<(String, Vec<Term>)>,
}

/// Applies Magic Sets rewriting for `goal` against `program`.
///
/// If `goal` has no bound constant arguments (all variables) or references an EDB predicate
/// directly, returns the original program untouched.
pub fn rewrite_magic_sets(program: &DatalogProgram, goal: &Atom) -> MagicRewriteResult {
    let idb_preds: HashSet<&str> = program
        .rules
        .iter()
        .map(|r| r.head.predicate.as_str())
        .collect();

    if !idb_preds.contains(goal.predicate.as_str()) {
        return MagicRewriteResult {
            program: program.clone(),
            goal: goal.clone(),
            magic_seeds: Vec::new(),
        };
    }

    let goal_mask: Vec<bool> = goal
        .terms
        .iter()
        .map(|t| matches!(t, Term::Sym(_)))
        .collect();
    if !goal_mask.iter().any(|&b| b) {
        return MagicRewriteResult {
            program: program.clone(),
            goal: goal.clone(),
            magic_seeds: Vec::new(),
        };
    }

    // BFS over reachable adorned predicates `(pred_name, bound_mask)`
    let mut worklist: VecDeque<(String, Vec<bool>)> = VecDeque::new();
    let mut seen: HashSet<(String, Vec<bool>)> = HashSet::new();
    worklist.push_back((goal.predicate.clone(), goal_mask.clone()));
    seen.insert((goal.predicate.clone(), goal_mask.clone()));

    let mut rewritten_rules: Vec<HornRule> = Vec::new();
    let mut magic_seeds: Vec<(String, Vec<Term>)> = Vec::new();

    let goal_magic_pred = magic_name(&goal.predicate, &goal_mask);
    let goal_bound_terms: Vec<Term> = goal
        .terms
        .iter()
        .zip(goal_mask.iter())
        .filter(|&(_, &b)| b)
        .map(|(t, _)| t.clone())
        .collect();
    // Magic relation arity stays within 1..=3 because original predicate arity is 1..=3.
    magic_seeds.push((goal_magic_pred, goal_bound_terms));

    while let Some((pred, mask)) = worklist.pop_front() {
        let adorned_head_pred = adorned_name(&pred, &mask);
        let magic_pred = magic_name(&pred, &mask);

        for rule in program.rules.iter().filter(|r| r.head.predicate == pred) {
            if rule.head.terms.len() != mask.len() {
                continue;
            }
            // Bound variables entering from head adornment
            let mut bound_vars: HashSet<String> = HashSet::new();
            let mut magic_head_terms = Vec::new();
            for (term, &is_bound) in rule.head.terms.iter().zip(mask.iter()) {
                if is_bound {
                    magic_head_terms.push(term.clone());
                    if let Term::Var(v) = term {
                        bound_vars.insert(v.clone());
                    }
                }
            }

            let magic_guard = BodyLiteral::Positive(Atom {
                predicate: magic_pred.clone(),
                terms: magic_head_terms,
            });

            // Left-to-right SIPS propagation across positive body literals
            let mut new_body = vec![magic_guard.clone()];
            let mut prefix_lits = vec![magic_guard];

            for lit in &rule.body {
                match lit {
                    BodyLiteral::Positive(atom) => {
                        if idb_preds.contains(atom.predicate.as_str()) {
                            let child_mask: Vec<bool> = atom
                                .terms
                                .iter()
                                .map(|t| match t {
                                    Term::Sym(_) => true,
                                    Term::Var(v) => bound_vars.contains(v),
                                    _ => false,
                                })
                                .collect();
                            if child_mask.iter().any(|&b| b) {
                                let child_magic_pred =
                                    magic_name(&atom.predicate, &child_mask);
                                let child_magic_terms: Vec<Term> = atom
                                    .terms
                                    .iter()
                                    .zip(child_mask.iter())
                                    .filter(|&(_, &b)| b)
                                    .map(|(t, _)| t.clone())
                                    .collect();
                                rewritten_rules.push(HornRule {
                                    head: Atom {
                                        predicate: child_magic_pred,
                                        terms: child_magic_terms,
                                    },
                                    body: prefix_lits.clone(),
                                });

                                let adorned_child = Atom {
                                    predicate: adorned_name(&atom.predicate, &child_mask),
                                    terms: atom.terms.clone(),
                                };
                                if seen.insert((atom.predicate.clone(), child_mask.clone())) {
                                    worklist.push_back((atom.predicate.clone(), child_mask));
                                }
                                new_body.push(BodyLiteral::Positive(adorned_child.clone()));
                                prefix_lits.push(BodyLiteral::Positive(adorned_child));
                            } else {
                                // Unadorned recursive/IDB call
                                new_body.push(BodyLiteral::Positive(atom.clone()));
                                prefix_lits.push(BodyLiteral::Positive(atom.clone()));
                            }
                        } else {
                            new_body.push(BodyLiteral::Positive(atom.clone()));
                            prefix_lits.push(BodyLiteral::Positive(atom.clone()));
                        }

                        for t in &atom.terms {
                            if let Term::Var(v) = t {
                                bound_vars.insert(v.clone());
                            }
                        }
                    }
                    BodyLiteral::Virtual(v) => {
                        match v {
                            crate::stage3::ast::VirtualAtom::FtsMatch { out_var, .. }
                            | crate::stage3::ast::VirtualAtom::VecSimilar { out_var, .. } => {
                                bound_vars.insert(out_var.clone());
                            }
                        }
                        new_body.push(lit.clone());
                        prefix_lits.push(lit.clone());
                    }
                    BodyLiteral::Negative(neg) => {
                        new_body.push(BodyLiteral::Negative(neg.clone()));
                    }
                }
            }

            rewritten_rules.push(HornRule {
                head: Atom {
                    predicate: adorned_head_pred.clone(),
                    terms: rule.head.terms.clone(),
                },
                body: new_body,
            });
        }
    }

    // Preserve unadorned rules for predicates referenced unadorned (including negated predicates)
    let referenced_unadorned: HashSet<String> = rewritten_rules
        .iter()
        .flat_map(|r| r.body.iter())
        .filter_map(|lit| match lit {
            BodyLiteral::Positive(a) | BodyLiteral::Negative(a) => Some(a.predicate.clone()),
            BodyLiteral::Virtual(_) => None,
        })
        .collect();
    for rule in &program.rules {
        if referenced_unadorned.contains(&rule.head.predicate) {
            rewritten_rules.push(rule.clone());
        }
    }

    let rewritten_goal = Atom {
        predicate: adorned_name(&goal.predicate, &goal_mask),
        terms: goal.terms.clone(),
    };

    MagicRewriteResult {
        program: DatalogProgram {
            rules: rewritten_rules,
        },
        goal: rewritten_goal,
        magic_seeds,
    }
}

fn mask_suffix(mask: &[bool]) -> String {
    mask.iter().map(|&b| if b { 'b' } else { 'f' }).collect()
}

fn adorned_name(pred: &str, mask: &[bool]) -> String {
    format!("{pred}__{}", mask_suffix(mask))
}

fn magic_name(pred: &str, mask: &[bool]) -> String {
    format!("__magic_{pred}_{}", mask_suffix(mask))
}
