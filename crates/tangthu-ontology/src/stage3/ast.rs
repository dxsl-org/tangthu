//! Clean-room Horn-clause Datalog AST, parser, and range-restriction safety checker
//! for Stage 3 dynamic graph rules (`MIT OR Apache-2.0`).
//!
//! Boundary with Cortex (`docs/06-tri-architecture-haily-cortex-tangthu.md` §3.1):
//! Strictly 2-valued closed-world graph query & candidate filtering over `SymbolId(u32)` —
//! never replaces Cortex's 3-valued normative case-splitting kernel.

use std::collections::{HashMap, HashSet};
use tangthu_types::SymbolId;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RuleError {
    #[error("parse error: {0}")]
    Parse(String),
    #[error("unsafe rule '{rule}': variable '{var}' is not bound by any positive body literal")]
    UnboundVariable { rule: String, var: String },
    #[error("unsupported predicate arity {arity} for '{predicate}' (supported: 1..=3)")]
    UnsupportedArity { predicate: String, arity: usize },
    #[error("unresolved symbol constant ':{0}'")]
    UnresolvedSymbol(String),
    #[error("unstratifiable program: negative cycle through predicate '{predicate}'")]
    NegativeCycle { predicate: String },
}

/// Term inside an atom: either a logical variable or an interned constant symbol / literal string.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Term {
    Var(String),
    Sym(SymbolId),
    SymbolName(String),
    StrLit(String),
    IntLit(i64),
}

/// Regular positive or negated predicate atom (`pred(t1, t2)` or `!pred(t1, t2)`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Atom {
    pub predicate: String,
    pub terms: Vec<Term>,
}

/// Built-in Virtual Predicate invoking external search indices inside a Stage 3 rule body.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum VirtualAtom {
    /// `*fts_match(OutVar, "query", top_k)`
    FtsMatch {
        out_var: String,
        query: String,
        top_k: usize,
    },
    /// `*vec_similar(OutVar, "query_or_slug", top_k)`
    VecSimilar {
        out_var: String,
        seed: Term,
        top_k: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BodyLiteral {
    Positive(Atom),
    Negative(Atom),
    Virtual(VirtualAtom),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HornRule {
    pub head: Atom,
    pub body: Vec<BodyLiteral>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DatalogProgram {
    pub rules: Vec<HornRule>,
}

/// Parses a multi-rule Datalog program. Each rule ends with `.`:
/// `reachable(X, Y) :- edge(X, :links_to, Y), !archived(Y).`
/// `hit(X) :- *fts_match(X, "hợp đồng", 10), reachable(X, :target).`
pub fn parse_program(source: &str) -> Result<DatalogProgram, RuleError> {
    let mut rules = Vec::new();
    let statements = split_rules(source)?;
    for raw in statements {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        rules.push(parse_rule(trimmed)?);
    }
    Ok(DatalogProgram { rules })
}

/// Parses a single goal atom such as `reachable(:node_a, Y)` or `? :- reachable(:node_a, Y).`.
pub fn parse_goal(source: &str) -> Result<Atom, RuleError> {
    let trimmed = source.trim().trim_end_matches('.').trim();
    let atom_str = trimmed
        .strip_prefix("?-")
        .or_else(|| trimmed.strip_prefix("? :-"))
        .unwrap_or(trimmed)
        .trim();
    parse_atom(atom_str)
}

/// Binds `:slug` symbol constants via `resolver` and validates range-restriction safety.
pub fn bind_and_validate<F>(program: &DatalogProgram, mut resolver: F) -> Result<DatalogProgram, RuleError>
where
    F: FnMut(&str) -> Option<SymbolId>,
{
    let mut bound_rules = Vec::with_capacity(program.rules.len());
    for rule in &program.rules {
        let head = bind_atom(&rule.head, &mut resolver)?;
        check_arity(&head)?;

        let mut body = Vec::with_capacity(rule.body.len());
        let mut positive_vars = HashSet::new();

        for lit in &rule.body {
            match lit {
                BodyLiteral::Positive(a) => {
                    let bound = bind_atom(a, &mut resolver)?;
                    check_arity(&bound)?;
                    for t in &bound.terms {
                        if let Term::Var(v) = t {
                            positive_vars.insert(v.clone());
                        }
                    }
                    body.push(BodyLiteral::Positive(bound));
                }
                BodyLiteral::Negative(a) => {
                    let bound = bind_atom(a, &mut resolver)?;
                    check_arity(&bound)?;
                    body.push(BodyLiteral::Negative(bound));
                }
                BodyLiteral::Virtual(v) => {
                    let bound = match v {
                        VirtualAtom::FtsMatch { out_var, query, top_k } => {
                            positive_vars.insert(out_var.clone());
                            VirtualAtom::FtsMatch {
                                out_var: out_var.clone(),
                                query: query.clone(),
                                top_k: *top_k,
                            }
                        }
                        VirtualAtom::VecSimilar { out_var, seed, top_k } => {
                            positive_vars.insert(out_var.clone());
                            let seed_bound = bind_term(seed, &mut resolver)?;
                            VirtualAtom::VecSimilar {
                                out_var: out_var.clone(),
                                seed: seed_bound,
                                top_k: *top_k,
                            }
                        }
                    };
                    body.push(BodyLiteral::Virtual(bound));
                }
            }
        }

        // Range restriction: every head var and negated var must be grounded in a positive literal.
        for t in &head.terms {
            if let Term::Var(v) = t {
                if !positive_vars.contains(v) {
                    return Err(RuleError::UnboundVariable {
                        rule: head.predicate.clone(),
                        var: v.clone(),
                    });
                }
            }
        }
        for lit in &body {
            if let BodyLiteral::Negative(neg) = lit {
                for t in &neg.terms {
                    if let Term::Var(v) = t {
                        if !positive_vars.contains(v) {
                            return Err(RuleError::UnboundVariable {
                                rule: head.predicate.clone(),
                                var: v.clone(),
                            });
                        }
                    }
                }
            }
        }

        bound_rules.push(HornRule { head, body });
    }
    Ok(DatalogProgram { rules: bound_rules })
}

pub fn bind_atom<F>(atom: &Atom, resolver: &mut F) -> Result<Atom, RuleError>
where
    F: FnMut(&str) -> Option<SymbolId>,
{
    let mut terms = Vec::with_capacity(atom.terms.len());
    for t in &atom.terms {
        terms.push(bind_term(t, resolver)?);
    }
    Ok(Atom {
        predicate: atom.predicate.clone(),
        terms,
    })
}

fn bind_term<F>(term: &Term, resolver: &mut F) -> Result<Term, RuleError>
where
    F: FnMut(&str) -> Option<SymbolId>,
{
    match term {
        Term::SymbolName(name) => {
            let sym = resolver(name).ok_or_else(|| RuleError::UnresolvedSymbol(name.clone()))?;
            Ok(Term::Sym(sym))
        }
        other => Ok(other.clone()),
    }
}

fn check_arity(atom: &Atom) -> Result<(), RuleError> {
    if atom.terms.is_empty() || atom.terms.len() > 3 {
        return Err(RuleError::UnsupportedArity {
            predicate: atom.predicate.clone(),
            arity: atom.terms.len(),
        });
    }
    Ok(())
}

fn split_rules(source: &str) -> Result<Vec<String>, RuleError> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut in_comment = false;
    let mut escaped = false;

    for ch in source.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            continue;
        }
        if in_str {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '%' | '#' => in_comment = true,
            '"' => {
                in_str = true;
                cur.push(ch);
            }
            '.' => {
                out.push(std::mem::take(&mut cur));
            }
            other => cur.push(other),
        }
    }
    if in_str {
        return Err(RuleError::Parse("unterminated string literal".to_string()));
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    Ok(out)
}

fn parse_rule(stmt: &str) -> Result<HornRule, RuleError> {
    let (head_str, body_str) = stmt
        .split_once(":-")
        .ok_or_else(|| RuleError::Parse(format!("expected ':-' in rule '{stmt}'")))?;
    let head = parse_atom(head_str.trim())?;
    let raw_lits = split_top_level(body_str, ',')?;
    if raw_lits.is_empty() {
        return Err(RuleError::Parse(format!("empty body in rule '{stmt}'")));
    }
    let mut body = Vec::with_capacity(raw_lits.len());
    for raw_lit in raw_lits {
        let lit = raw_lit.trim();
        if lit.is_empty() {
            continue;
        }
        if let Some(rest) = lit.strip_prefix('*') {
            body.push(BodyLiteral::Virtual(parse_virtual(rest.trim())?));
        } else if let Some(rest) = lit
            .strip_prefix('!')
            .or_else(|| lit.strip_prefix("not "))
        {
            body.push(BodyLiteral::Negative(parse_atom(rest.trim())?));
        } else {
            body.push(BodyLiteral::Positive(parse_atom(lit)?));
        }
    }
    Ok(HornRule { head, body })
}

fn parse_virtual(s: &str) -> Result<VirtualAtom, RuleError> {
    let atom = parse_atom(s)?;
    match atom.predicate.as_str() {
        "fts_match" => {
            if atom.terms.len() != 3 {
                return Err(RuleError::Parse(
                    "*fts_match requires 3 args: (OutVar, \"query\", top_k)".to_string(),
                ));
            }
            let out_var = match &atom.terms[0] {
                Term::Var(v) => v.clone(),
                _ => return Err(RuleError::Parse("*fts_match arg 1 must be a variable".to_string())),
            };
            let query = match &atom.terms[1] {
                Term::StrLit(q) => q.clone(),
                _ => return Err(RuleError::Parse("*fts_match arg 2 must be a string".to_string())),
            };
            let top_k = match &atom.terms[2] {
                Term::IntLit(n) if *n > 0 => *n as usize,
                _ => return Err(RuleError::Parse("*fts_match arg 3 must be positive int".to_string())),
            };
            Ok(VirtualAtom::FtsMatch {
                out_var,
                query,
                top_k,
            })
        }
        "vec_similar" => {
            if atom.terms.len() != 3 {
                return Err(RuleError::Parse(
                    "*vec_similar requires 3 args: (OutVar, seed, top_k)".to_string(),
                ));
            }
            let out_var = match &atom.terms[0] {
                Term::Var(v) => v.clone(),
                _ => return Err(RuleError::Parse("*vec_similar arg 1 must be a variable".to_string())),
            };
            let seed = atom.terms[1].clone();
            let top_k = match &atom.terms[2] {
                Term::IntLit(n) if *n > 0 => *n as usize,
                _ => return Err(RuleError::Parse("*vec_similar arg 3 must be positive int".to_string())),
            };
            Ok(VirtualAtom::VecSimilar {
                out_var,
                seed,
                top_k,
            })
        }
        other => Err(RuleError::Parse(format!(
            "unknown virtual predicate '*{other}'"
        ))),
    }
}

fn parse_atom(s: &str) -> Result<Atom, RuleError> {
    let open = s
        .find('(')
        .ok_or_else(|| RuleError::Parse(format!("missing '(' in atom '{s}'")))?;
    let close = s
        .rfind(')')
        .ok_or_else(|| RuleError::Parse(format!("missing ')' in atom '{s}'")))?;
    if close <= open || !s[close + 1..].trim().is_empty() {
        return Err(RuleError::Parse(format!("malformed atom '{s}'")));
    }
    let predicate = s[..open].trim().to_string();
    if predicate.is_empty() {
        return Err(RuleError::Parse(format!("empty predicate in '{s}'")));
    }
    let inner = &s[open + 1..close];
    let raw_args = split_top_level(inner, ',')?;
    let mut terms = Vec::with_capacity(raw_args.len());
    for raw in raw_args {
        terms.push(parse_term(raw.trim())?);
    }
    Ok(Atom { predicate, terms })
}

fn parse_term(s: &str) -> Result<Term, RuleError> {
    if s.is_empty() {
        return Err(RuleError::Parse("empty term".to_string()));
    }
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        let unescaped = s[1..s.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\");
        return Ok(Term::StrLit(unescaped));
    }
    if let Some(sym_name) = s.strip_prefix(':') {
        if sym_name.is_empty() {
            return Err(RuleError::Parse("empty symbol constant ':'".to_string()));
        }
        return Ok(Term::SymbolName(sym_name.to_string()));
    }
    if let Ok(int_val) = s.parse::<i64>() {
        return Ok(Term::IntLit(int_val));
    }
    if s == "_" || s.chars().next().is_some_and(|c| c.is_ascii_uppercase() || c == '?') {
        let name = s.strip_prefix('?').unwrap_or(s);
        return Ok(Term::Var(name.to_string()));
    }
    Ok(Term::SymbolName(s.to_string()))
}

fn split_top_level(input: &str, sep: char) -> Result<Vec<String>, RuleError> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;

    for ch in input.chars() {
        if in_str {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                cur.push(ch);
            }
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| RuleError::Parse("unmatched ')'".to_string()))?;
                cur.push(ch);
            }
            c if c == sep && depth == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            other => cur.push(other),
        }
    }
    if depth != 0 || in_str {
        return Err(RuleError::Parse("unbalanced parentheses or quotes".to_string()));
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    Ok(out)
}

/// Maps predicate names to their arities across a program.
pub fn predicate_arities(program: &DatalogProgram) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for rule in &program.rules {
        map.entry(rule.head.predicate.clone())
            .or_insert(rule.head.terms.len());
        for lit in &rule.body {
            match lit {
                BodyLiteral::Positive(a) | BodyLiteral::Negative(a) => {
                    map.entry(a.predicate.clone()).or_insert(a.terms.len());
                }
                BodyLiteral::Virtual(_) => {}
            }
        }
    }
    map
}
