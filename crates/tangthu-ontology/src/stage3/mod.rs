//! Stage 3 Reasoner: Clean-room dynamic Horn-clause Datalog compiler & executor on `datafrog`
//! (`MIT OR Apache-2.0`) with Tarjan SCC stratification, Magic Sets rewriting, and Virtual Predicates.

pub mod ast;
pub mod executor;
pub mod magic_sets;
pub mod stratifier;

pub use ast::{parse_goal, parse_program, Atom, BodyLiteral, DatalogProgram, HornRule, RuleError, Term, VirtualAtom};
pub use executor::{
    evaluate_query, FactStore, QueryResult, StaticSymbolProvider, Tuple3, VirtualPredicateProvider,
};
pub use magic_sets::{rewrite_magic_sets, MagicRewriteResult};
pub use stratifier::{stratify, Stratum};
