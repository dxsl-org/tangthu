//! Layer 0 Bidirectional Markdown Vault (`notes/**/*.md`):
//! - YAML frontmatter parser/writer via `serde-saphyr`
//! - Atomic writes (`write .tmp -> sync_all -> rename`)
//! - Fence-aware `[[wikilink]]` & `[[target|alias]]` extractor
//! - `.gitignore`-aware walker (`ignore`) and filesystem watcher (`notify`)

use crate::error::StoreError;
use ignore::WalkBuilder;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use tangthu_types::{slugify, ObjectId};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteFrontmatter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ObjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concepts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedNote {
    pub frontmatter: NoteFrontmatter,
    pub body: String,
    pub wikilinks: Vec<WikiLink>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WikiLink {
    /// Optional explicit domain prefix (`[[law:hop-dong]]` -> domain = Some("law"), target = "hop-dong").
    pub domain_override: Option<String>,
    pub target_slug: String,
    pub raw_target: String,
}

/// Splits optional leading YAML frontmatter (`---\n...\n---`) and parses wikilinks outside code blocks.
pub fn parse_markdown_note(content: &str) -> Result<ParsedNote, StoreError> {
    let normalized = content.replace("\r\n", "\n");
    let (frontmatter, body) = if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end_idx) = rest.find("\n---\n").or_else(|| rest.find("\n---")) {
            let yaml_part = &rest[..end_idx];
            let after_delim = &rest[end_idx + 4..];
            let body_part = after_delim.strip_prefix('\n').unwrap_or(after_delim);
            let fm: NoteFrontmatter = if yaml_part.trim().is_empty() {
                NoteFrontmatter::default()
            } else {
                serde_saphyr::from_str(yaml_part)
                    .map_err(|e| StoreError::Yaml(e.to_string()))?
            };
            (fm, body_part.to_string())
        } else {
            (NoteFrontmatter::default(), normalized)
        }
    } else {
        (NoteFrontmatter::default(), normalized)
    };

    let wikilinks = extract_wikilinks(&body);
    Ok(ParsedNote {
        frontmatter,
        body,
        wikilinks,
    })
}

/// Renders frontmatter + body into a clean Markdown document.
pub fn render_markdown_note(fm: &NoteFrontmatter, body: &str) -> Result<String, StoreError> {
    let yaml = serde_saphyr::to_string(fm).map_err(|e| StoreError::Yaml(e.to_string()))?;
    let trimmed_yaml = yaml.trim();
    if trimmed_yaml.is_empty() || trimmed_yaml == "{}" {
        Ok(body.to_string())
    } else {
        Ok(format!("---\n{trimmed_yaml}\n---\n\n{body}"))
    }
}

/// Extracts `[[target]]` and `[[target|alias]]` links while skipping fenced code blocks
/// (```` ``` ```` / `~~~`) and inline code spans (`` `...` ``).
pub fn extract_wikilinks(markdown: &str) -> Vec<WikiLink> {
    let mut found = BTreeSet::new();
    let mut in_fence = false;
    let mut fence_marker: Option<&str> = None;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence_marker {
            if trimmed.starts_with(marker) {
                in_fence = false;
                fence_marker = None;
            }
            continue;
        } else if trimmed.starts_with("```") {
            in_fence = true;
            fence_marker = Some("```");
            continue;
        } else if trimmed.starts_with("~~~") {
            in_fence = true;
            fence_marker = Some("~~~");
            continue;
        }
        if in_fence {
            continue;
        }

        // Scan line skipping inline `code` spans
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        let mut in_inline_code = false;
        while i < chars.len() {
            if chars[i] == '`' {
                in_inline_code = !in_inline_code;
                i += 1;
                continue;
            }
            if !in_inline_code && i + 1 < chars.len() && chars[i] == '[' && chars[i + 1] == '[' {
                // Find matching `]]`
                let start = i + 2;
                let mut j = start;
                let mut closed = None;
                while j + 1 < chars.len() {
                    if chars[j] == '`' || chars[j] == '[' {
                        break;
                    }
                    if chars[j] == ']' && chars[j + 1] == ']' {
                        closed = Some(j);
                        break;
                    }
                    j += 1;
                }
                if let Some(end) = closed {
                    let raw: String = chars[start..end].iter().collect();
                    let target_part = raw.split('|').next().unwrap_or("").trim();
                    let target_no_anchor = target_part.split('#').next().unwrap_or("").trim();
                    if !target_no_anchor.is_empty() {
                        let (domain_override, target_slug) =
                            if let Some((dom, rest)) = target_no_anchor.split_once(':') {
                                (Some(slugify(dom)), slugify(rest))
                            } else {
                                (None, slugify(target_no_anchor))
                            };
                        found.insert(WikiLink {
                            domain_override,
                            target_slug,
                            raw_target: target_no_anchor.to_string(),
                        });
                    }
                    i = end + 2;
                    continue;
                }
            }
            i += 1;
        }
    }

    found.into_iter().collect()
}

/// Infers note title from frontmatter, first `# Heading`, or filename stem.
pub fn infer_note_title(fm: &NoteFrontmatter, body: &str, rel_path: &str) -> String {
    if let Some(t) = fm.title.as_deref().map(str::trim) {
        if !t.is_empty() {
            return t.to_string();
        }
    }
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(h) = trimmed.strip_prefix("# ") {
            if !h.trim().is_empty() {
                return h.trim().to_string();
            }
        }
    }
    Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .to_string()
}

/// Atomically writes a file (`write temp -> sync_all -> rename`) so readers never see partial writes.
pub fn write_note_atomic(path: &Path, content: &str) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("note.md");
    let tmp_path = path.with_file_name(format!(".{file_name}.tangthu.tmp"));
    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Walks `notes/` honoring `.gitignore` / `.ignore` and returns relative POSIX paths of `.md` files.
pub fn scan_markdown_files(notes_dir: &Path) -> Vec<(String, PathBuf)> {
    if !notes_dir.exists() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let walker = WalkBuilder::new(notes_dir)
        .hidden(true)
        .git_ignore(true)
        .ignore(true)
        .build();
    for entry in walker.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            if let Ok(rel) = path.strip_prefix(notes_dir) {
                let posix = rel.to_string_lossy().replace('\\', "/");
                out.push((posix, path.to_path_buf()));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Starts a `notify::RecommendedWatcher` observing `notes/` and `library/` directories and
/// sending changed paths onto `tx`.
pub fn start_vault_watcher(
    notes_dir: &Path,
    library_dir: &Path,
    tx: std::sync::mpsc::Sender<PathBuf>,
) -> Result<RecommendedWatcher, StoreError> {
    std::fs::create_dir_all(notes_dir)?;
    std::fs::create_dir_all(library_dir)?;

    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        if let Ok(event) = res {
            for p in event.paths {
                let _ = tx.send(p);
            }
        }
    })
    .map_err(|e| StoreError::Watch(e.to_string()))?;

    watcher
        .watch(notes_dir, RecursiveMode::Recursive)
        .map_err(|e| StoreError::Watch(e.to_string()))?;
    watcher
        .watch(library_dir, RecursiveMode::Recursive)
        .map_err(|e| StoreError::Watch(e.to_string()))?;
    Ok(watcher)
}
