//! Well-known bootstrap Meta-Ontology node IDs (reserved namespace `0x01..0xFF`).
//!
//! Every constant here is stored as an ordinary row in `nodes` (and metadata in `claims`)
//! during vault bootstrap — zero hardcoded business SQL tables.

use tangthu_types::ObjectId;

// Meta-Types (`0x01..0x0F`)
pub const TYPE: ObjectId = ObjectId(0x01);
pub const DOMAIN: ObjectId = ObjectId(0x02);
pub const CONCEPT: ObjectId = ObjectId(0x03);
pub const PREDICATE: ObjectId = ObjectId(0x04);
pub const SLOT: ObjectId = ObjectId(0x05);
pub const FRAME: ObjectId = ObjectId(0x06);
pub const RULE: ObjectId = ObjectId(0x07);
pub const DOCUMENT: ObjectId = ObjectId(0x08);
pub const SKILL: ObjectId = ObjectId(0x09);
pub const ENTITY: ObjectId = ObjectId(0x0A);
pub const CHUNK: ObjectId = ObjectId(0x0B);

// OWL 2 RL / Ontology Meta-Predicates (`0x10..0x1F`)
pub const INSTANCE_OF: ObjectId = ObjectId(0x10);
pub const SUB_CONCEPT_OF: ObjectId = ObjectId(0x11);
pub const SUB_PREDICATE_OF: ObjectId = ObjectId(0x12);
pub const DISJOINT_WITH: ObjectId = ObjectId(0x13);
pub const INVERSE_OF: ObjectId = ObjectId(0x14);
pub const TRANSITIVE: ObjectId = ObjectId(0x15);
pub const SYMMETRIC: ObjectId = ObjectId(0x16);
pub const CHAIN_RULE: ObjectId = ObjectId(0x17);
pub const REQUIRED_SLOT: ObjectId = ObjectId(0x18);

// Bootstrap Domains (`0x20..0x2F`)
pub const DOMAIN_CORE: ObjectId = ObjectId(0x20);
pub const DOMAIN_GENERAL: ObjectId = ObjectId(0x21);
pub const DOMAIN_PERSONAL: ObjectId = ObjectId(0x22);
pub const DOMAIN_WORK: ObjectId = ObjectId(0x23);
pub const DOMAIN_HEALTH: ObjectId = ObjectId(0x24);

// Core Data & Provenance Predicates (`0x30..0x4F`)
pub const PROP_LABEL: ObjectId = ObjectId(0x30);
pub const PROP_GLOSS: ObjectId = ObjectId(0x31);
pub const PROP_NOT_MEANING: ObjectId = ObjectId(0x32);
pub const PROP_FILE_PATH: ObjectId = ObjectId(0x33);
pub const PROP_CONTENT_SHA256: ObjectId = ObjectId(0x34);
pub const PROP_LINKS_TO: ObjectId = ObjectId(0x35);
pub const PROP_TAG: ObjectId = ObjectId(0x36);
pub const PROP_TERM: ObjectId = ObjectId(0x37);
pub const PROP_DESCRIPTION: ObjectId = ObjectId(0x38);
pub const PROP_PARENT_DOMAIN: ObjectId = ObjectId(0x39);
pub const PROP_DISPUTES: ObjectId = ObjectId(0x3A);
pub const PROP_SUPPORTED_BY: ObjectId = ObjectId(0x3B);
pub const PROP_CONFIRMED_BY: ObjectId = ObjectId(0x3C);
pub const PROP_HAS_FRAME: ObjectId = ObjectId(0x3D);
pub const PROP_RULE_AST: ObjectId = ObjectId(0x3E);
pub const PROP_GATE_STATUS: ObjectId = ObjectId(0x3F);
pub const PROP_CONCEPT_VERSION: ObjectId = ObjectId(0x40);
pub const PROP_MIME_KIND: ObjectId = ObjectId(0x41);
pub const PROP_SKILL_BODY: ObjectId = ObjectId(0x42);
pub const PROP_BOUNDARY_CRITERIA: ObjectId = ObjectId(0x43);
pub const PROP_EXAMPLES: ObjectId = ObjectId(0x44);
pub const PROP_ACL_JSON: ObjectId = ObjectId(0x45);
pub const PROP_PAGE_RANGE: ObjectId = ObjectId(0x46);
pub const PROP_CHUNK_ORD: ObjectId = ObjectId(0x47);
pub const PROP_CHUNK_OWNER: ObjectId = ObjectId(0x48);

// Core Frame / Rule Roles (`0x50..0x5F`)
pub const ROLE_STEP_1: ObjectId = ObjectId(0x50);
pub const ROLE_STEP_2: ObjectId = ObjectId(0x51);
pub const ROLE_LEGAL_BASIS: ObjectId = ObjectId(0x52);
pub const ROLE_CONDITION: ObjectId = ObjectId(0x53);
pub const ROLE_HEAD: ObjectId = ObjectId(0x54);
pub const ROLE_INPUT: ObjectId = ObjectId(0x55);
pub const ROLE_SUPPORT_UNIT: ObjectId = ObjectId(0x56);
pub const ROLE_TARGET: ObjectId = ObjectId(0x57);

/// Specification of one bootstrap node inserted into `nodes` during initial ledger creation.
#[derive(Clone, Copy, Debug)]
pub struct BootstrapNodeSpec {
    pub id: ObjectId,
    pub kind_id: ObjectId,
    pub domain_id: ObjectId,
    pub slug: &'static str,
    pub label: &'static str,
}

/// Complete idempotent Meta-Ontology bootstrap specification (`0x01..0x57`).
pub fn bootstrap_specs() -> &'static [BootstrapNodeSpec] {
    &[
        // Meta-Types
        BootstrapNodeSpec { id: TYPE, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "type", label: "Type" },
        BootstrapNodeSpec { id: DOMAIN, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "domain", label: "Domain" },
        BootstrapNodeSpec { id: CONCEPT, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "concept", label: "Concept" },
        BootstrapNodeSpec { id: PREDICATE, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "predicate", label: "Predicate" },
        BootstrapNodeSpec { id: SLOT, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "slot", label: "Slot" },
        BootstrapNodeSpec { id: FRAME, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "frame", label: "Frame" },
        BootstrapNodeSpec { id: RULE, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "rule", label: "Rule" },
        BootstrapNodeSpec { id: DOCUMENT, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "document", label: "Document" },
        BootstrapNodeSpec { id: SKILL, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "skill", label: "Skill" },
        BootstrapNodeSpec { id: ENTITY, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "entity", label: "Entity" },
        BootstrapNodeSpec { id: CHUNK, kind_id: TYPE, domain_id: DOMAIN_CORE, slug: "chunk", label: "Chunk" },
        // OWL 2 RL Meta-Predicates
        BootstrapNodeSpec { id: INSTANCE_OF, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "instance_of", label: "Instance Of" },
        BootstrapNodeSpec { id: SUB_CONCEPT_OF, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "sub_concept_of", label: "Sub-Concept Of" },
        BootstrapNodeSpec { id: SUB_PREDICATE_OF, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "sub_predicate_of", label: "Sub-Predicate Of" },
        BootstrapNodeSpec { id: DISJOINT_WITH, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "disjoint_with", label: "Disjoint With" },
        BootstrapNodeSpec { id: INVERSE_OF, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "inverse_of", label: "Inverse Of" },
        BootstrapNodeSpec { id: TRANSITIVE, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "transitive", label: "Transitive" },
        BootstrapNodeSpec { id: SYMMETRIC, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "symmetric", label: "Symmetric" },
        BootstrapNodeSpec { id: CHAIN_RULE, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "chain_rule", label: "Chain Rule" },
        BootstrapNodeSpec { id: REQUIRED_SLOT, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "required_slot", label: "Required Slot" },
        // Seed Domains
        BootstrapNodeSpec { id: DOMAIN_CORE, kind_id: DOMAIN, domain_id: DOMAIN_CORE, slug: "core", label: "Lõi Ontology" },
        BootstrapNodeSpec { id: DOMAIN_GENERAL, kind_id: DOMAIN, domain_id: DOMAIN_CORE, slug: "general", label: "Chung" },
        BootstrapNodeSpec { id: DOMAIN_PERSONAL, kind_id: DOMAIN, domain_id: DOMAIN_CORE, slug: "personal", label: "Cá nhân" },
        BootstrapNodeSpec { id: DOMAIN_WORK, kind_id: DOMAIN, domain_id: DOMAIN_CORE, slug: "work", label: "Công việc" },
        BootstrapNodeSpec { id: DOMAIN_HEALTH, kind_id: DOMAIN, domain_id: DOMAIN_CORE, slug: "health", label: "Sức khỏe" },
        // Core Property Predicates
        BootstrapNodeSpec { id: PROP_LABEL, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "label", label: "Label" },
        BootstrapNodeSpec { id: PROP_GLOSS, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "gloss", label: "Gloss" },
        BootstrapNodeSpec { id: PROP_NOT_MEANING, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "not_meaning", label: "Not Meaning" },
        BootstrapNodeSpec { id: PROP_FILE_PATH, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "file_path", label: "File Path" },
        BootstrapNodeSpec { id: PROP_CONTENT_SHA256, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "content_sha256", label: "Content SHA-256" },
        BootstrapNodeSpec { id: PROP_LINKS_TO, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "links_to", label: "Links To" },
        BootstrapNodeSpec { id: PROP_TAG, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "tag", label: "Tag" },
        BootstrapNodeSpec { id: PROP_TERM, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "term", label: "Term" },
        BootstrapNodeSpec { id: PROP_DESCRIPTION, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "description", label: "Description" },
        BootstrapNodeSpec { id: PROP_PARENT_DOMAIN, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "parent_domain", label: "Parent Domain" },
        BootstrapNodeSpec { id: PROP_DISPUTES, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "disputes", label: "Disputes" },
        BootstrapNodeSpec { id: PROP_SUPPORTED_BY, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "supported_by", label: "Supported By" },
        BootstrapNodeSpec { id: PROP_CONFIRMED_BY, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "confirmed_by", label: "Confirmed By" },
        BootstrapNodeSpec { id: PROP_HAS_FRAME, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "has_frame", label: "Has Frame" },
        BootstrapNodeSpec { id: PROP_RULE_AST, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "rule_ast", label: "Rule AST" },
        BootstrapNodeSpec { id: PROP_GATE_STATUS, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "gate_status", label: "Gate Status" },
        BootstrapNodeSpec { id: PROP_CONCEPT_VERSION, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "concept_version", label: "Concept Version" },
        BootstrapNodeSpec { id: PROP_MIME_KIND, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "mime_kind", label: "MIME Kind" },
        BootstrapNodeSpec { id: PROP_SKILL_BODY, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "skill_body", label: "Skill Body" },
        BootstrapNodeSpec { id: PROP_BOUNDARY_CRITERIA, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "boundary_criteria", label: "Boundary Criteria" },
        BootstrapNodeSpec { id: PROP_EXAMPLES, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "examples", label: "Examples" },
        BootstrapNodeSpec { id: PROP_ACL_JSON, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "acl_json", label: "ACL Policy" },
        BootstrapNodeSpec { id: PROP_PAGE_RANGE, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "page_range", label: "Page Range" },
        BootstrapNodeSpec { id: PROP_CHUNK_ORD, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "chunk_ord", label: "Chunk Ordinal" },
        BootstrapNodeSpec { id: PROP_CHUNK_OWNER, kind_id: PREDICATE, domain_id: DOMAIN_CORE, slug: "chunk_owner", label: "Chunk Owner" },
        // Core Roles
        BootstrapNodeSpec { id: ROLE_STEP_1, kind_id: SLOT, domain_id: DOMAIN_CORE, slug: "step_1", label: "Step 1" },
        BootstrapNodeSpec { id: ROLE_STEP_2, kind_id: SLOT, domain_id: DOMAIN_CORE, slug: "step_2", label: "Step 2" },
        BootstrapNodeSpec { id: ROLE_LEGAL_BASIS, kind_id: SLOT, domain_id: DOMAIN_CORE, slug: "legal_basis", label: "Legal Basis" },
        BootstrapNodeSpec { id: ROLE_CONDITION, kind_id: SLOT, domain_id: DOMAIN_CORE, slug: "condition", label: "Condition" },
        BootstrapNodeSpec { id: ROLE_HEAD, kind_id: SLOT, domain_id: DOMAIN_CORE, slug: "head", label: "Head" },
        BootstrapNodeSpec { id: ROLE_INPUT, kind_id: SLOT, domain_id: DOMAIN_CORE, slug: "input", label: "Input" },
        BootstrapNodeSpec { id: ROLE_SUPPORT_UNIT, kind_id: SLOT, domain_id: DOMAIN_CORE, slug: "support_unit", label: "Support Unit" },
        BootstrapNodeSpec { id: ROLE_TARGET, kind_id: SLOT, domain_id: DOMAIN_CORE, slug: "target", label: "Target" },
    ]
}
