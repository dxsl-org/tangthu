//! Layer 0 Document & PDF Library Extractor (`library/**/*`):
//! Extracts page-level text from PDFs (`lopdf` + `pdf-extract`), Markdown, and plain text files
//! into heading-aware chunks ready for `text_blobs` + `hot_index/doc_vectors.arrow`.

use crate::error::StoreError;
use ignore::WalkBuilder;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct ExtractedChunk {
    pub ord: i64,
    pub page_start: Option<i64>,
    pub page_end: Option<i64>,
    pub breadcrumb: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct ExtractedDocument {
    pub rel_path: String,
    pub title: String,
    pub mime_kind: String,
    pub pages: Vec<String>,
    pub chunks: Vec<ExtractedChunk>,
}

/// Scans `library/` for supported documents (`.pdf`, `.md`, `.txt`).
pub fn scan_library_files(library_dir: &Path) -> Vec<(String, PathBuf)> {
    if !library_dir.exists() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let walker = WalkBuilder::new(library_dir)
        .hidden(true)
        .git_ignore(true)
        .ignore(true)
        .build();
    for entry in walker.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if matches!(ext.as_deref(), Some("pdf" | "md" | "txt")) {
            if let Ok(rel) = p.strip_prefix(library_dir) {
                out.push((rel.to_string_lossy().replace('\\', "/"), p.to_path_buf()));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Extracts pages and chunks from a single library file (`.pdf`, `.md`, or `.txt`).
pub fn extract_library_document(
    rel_path: &str,
    full_path: &Path,
) -> Result<ExtractedDocument, StoreError> {
    let ext = full_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let title = full_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Document")
        .to_string();

    match ext.as_str() {
        "pdf" => {
            let pages = extract_pdf_pages(full_path)?;
            let mut chunks = Vec::new();
            let mut ord = 0i64;
            for (idx, page_text) in pages.iter().enumerate() {
                let page_no = (idx + 1) as i64;
                for piece in chunk_text_bounded(page_text, 1200) {
                    chunks.push(ExtractedChunk {
                        ord,
                        page_start: Some(page_no),
                        page_end: Some(page_no),
                        breadcrumb: format!("{title} > Trang {page_no}"),
                        text: piece,
                    });
                    ord += 1;
                }
            }
            Ok(ExtractedDocument {
                rel_path: rel_path.to_string(),
                title,
                mime_kind: "application/pdf".to_string(),
                pages,
                chunks,
            })
        }
        "md" => {
            let content = std::fs::read_to_string(full_path)?;
            let chunks = chunk_markdown_with_headings(&title, &content, 1200);
            Ok(ExtractedDocument {
                rel_path: rel_path.to_string(),
                title,
                mime_kind: "text/markdown".to_string(),
                pages: vec![content],
                chunks,
            })
        }
        _ => {
            let content = std::fs::read_to_string(full_path)?;
            let chunks: Vec<ExtractedChunk> = chunk_text_bounded(&content, 1200)
                .into_iter()
                .enumerate()
                .map(|(i, text)| ExtractedChunk {
                    ord: i as i64,
                    page_start: Some(1),
                    page_end: Some(1),
                    breadcrumb: title.clone(),
                    text,
                })
                .collect();
            Ok(ExtractedDocument {
                rel_path: rel_path.to_string(),
                title,
                mime_kind: "text/plain".to_string(),
                pages: vec![content],
                chunks,
            })
        }
    }
}

fn extract_pdf_pages(path: &Path) -> Result<Vec<String>, StoreError> {
    // Primary: per-page extraction via `lopdf`
    if let Ok(doc) = lopdf::Document::load(path) {
        let mut page_nums: Vec<u32> = doc.get_pages().keys().copied().collect();
        page_nums.sort_unstable();
        let mut pages = Vec::with_capacity(page_nums.len());
        let mut any_text = false;
        for pno in page_nums {
            let txt = doc.extract_text(&[pno]).unwrap_or_default();
            if !txt.trim().is_empty() {
                any_text = true;
            }
            pages.push(txt.trim().to_string());
        }
        if any_text && !pages.is_empty() {
            return Ok(pages);
        }
    }

    // Fallback: `pdf-extract` full document text
    match pdf_extract::extract_text(path) {
        Ok(full) => {
            let pages: Vec<String> = full
                .split('\x0c')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            if pages.is_empty() {
                Ok(vec![String::new()])
            } else {
                Ok(pages)
            }
        }
        Err(_) => Ok(vec![String::new()]),
    }
}

/// Splits Markdown into heading-breadcrumb-tagged chunks bounded by `max_chars`.
pub fn chunk_markdown_with_headings(
    doc_title: &str,
    markdown: &str,
    max_chars: usize,
) -> Vec<ExtractedChunk> {
    let mut chunks = Vec::new();
    let mut heading = doc_title.to_string();
    let mut buf = String::new();
    let mut ord = 0i64;

    let flush = |chunks: &mut Vec<ExtractedChunk>, ord: &mut i64, bc: &str, text: &mut String| {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            for piece in chunk_text_bounded(trimmed, max_chars) {
                chunks.push(ExtractedChunk {
                    ord: *ord,
                    page_start: None,
                    page_end: None,
                    breadcrumb: bc.to_string(),
                    text: piece,
                });
                *ord += 1;
            }
        }
        text.clear();
    };

    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            flush(&mut chunks, &mut ord, &heading, &mut buf);
            let h = trimmed.trim_start_matches('#').trim();
            if !h.is_empty() {
                heading = format!("{doc_title} > {h}");
            }
        } else {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    flush(&mut chunks, &mut ord, &heading, &mut buf);
    chunks
}

pub fn chunk_text_bounded(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let max_chars = max_chars.max(128);
    let mut out = Vec::new();
    let mut cur = String::new();
    for para in trimmed.split("\n\n") {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        if !cur.is_empty() && cur.chars().count() + p.chars().count() + 2 > max_chars {
            out.push(std::mem::take(&mut cur));
        }
        if p.chars().count() > max_chars {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            let chars: Vec<char> = p.chars().collect();
            for slice in chars.chunks(max_chars) {
                out.push(slice.iter().collect());
            }
        } else {
            if !cur.is_empty() {
                cur.push_str("\n\n");
            }
            cur.push_str(p);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}
