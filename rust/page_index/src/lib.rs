//! Data model and first-pass TOC inference for text-based PDF indexing.
//! PDF extraction is intentionally outside this crate: callers provide ordered
//! text blocks with whatever geometry and font metadata their extractor finds.

use pdfium_bundled::pdfium_render::prelude::Pdfium;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::OnceLock;

pub type PageNumber = u32; // User-facing, 1-based.

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfDocument {
    pub id: String,
    pub page_count: PageNumber,
    pub pages: Vec<PageRecord>,
    pub toc: Vec<TocNode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageRecord {
    pub number: PageNumber,
    pub width: f32,
    pub height: f32,
    pub rotation: u16,
    pub blocks: Vec<TextBlock>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    pub id: String,
    pub text: String,
    pub bbox: Rect,
    pub reading_order: u32,
    pub spans: Vec<TextSpan>,
    pub role: ClassifiedRole,
    /// Vertical whitespace before the block, normalized to page height.
    pub whitespace_before: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextSpan {
    pub text: String,
    pub bbox: Rect,
    pub font_name: Option<String>,
    pub font_size: Option<f32>,
    pub bold: bool,
    pub italic: bool,
    /// Device-independent RGB components, each in 0.0..=1.0.
    pub color: Option<[f32; 3]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClassifiedRole {
    Title,
    Heading { level: u8, confidence: f32 },
    Paragraph,
    HeaderFooter,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TocNode {
    pub id: String,
    pub title: String,
    pub level: u8,
    pub start_page: PageNumber,
    pub end_page: PageNumber,
    pub parent_id: Option<String>,
    pub source: TocSource,
    pub confidence: Option<f32>,
    pub heading_block_id: Option<String>,
    pub keywords: Vec<String>,
    pub children: Vec<TocNode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TocSource {
    PdfOutline,
    Suggested,
    UserCreated,
}

#[derive(Debug)]
pub enum IndexError {
    Io(io::Error),
    Json(serde_json::Error),
    Invalid(String),
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "index I/O error: {error}"),
            Self::Json(error) => write!(f, "index JSON error: {error}"),
            Self::Invalid(message) => write!(f, "invalid index: {message}"),
        }
    }
}

impl std::error::Error for IndexError {}

impl From<io::Error> for IndexError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for IndexError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// Validate page ordering and the hierarchical TOC invariants before saving.
pub fn validate_document(document: &PdfDocument) -> Result<(), IndexError> {
    if document.page_count == 0 {
        return Err(IndexError::Invalid(
            "page_count must be greater than zero".into(),
        ));
    }
    let mut previous = 0;
    for page in &document.pages {
        if page.number == 0 || page.number > document.page_count || page.number <= previous {
            return Err(IndexError::Invalid(
                "pages must have unique, ascending numbers within page_count".into(),
            ));
        }
        previous = page.number;
    }
    let mut ids = std::collections::HashSet::new();
    validate_nodes(&document.toc, None, 0, document.page_count, &mut ids)
}

fn validate_nodes(
    nodes: &[TocNode],
    parent_id: Option<&str>,
    parent_level: u8,
    page_count: PageNumber,
    ids: &mut std::collections::HashSet<String>,
) -> Result<(), IndexError> {
    for node in nodes {
        if node.id.trim().is_empty() || !ids.insert(node.id.clone()) {
            return Err(IndexError::Invalid(
                "TOC node IDs must be non-empty and unique".into(),
            ));
        }
        if node.title.trim().is_empty() {
            return Err(IndexError::Invalid(format!(
                "TOC node '{}' has an empty title",
                node.id
            )));
        }
        if node.level == 0 || (parent_id.is_some() && node.level <= parent_level) {
            return Err(IndexError::Invalid(format!(
                "TOC node '{}' has an invalid hierarchy level",
                node.id
            )));
        }
        if node.parent_id.as_deref() != parent_id {
            return Err(IndexError::Invalid(format!(
                "TOC node '{}' has inconsistent parent_id",
                node.id
            )));
        }
        if node.start_page == 0 || node.start_page > node.end_page || node.end_page > page_count {
            return Err(IndexError::Invalid(format!(
                "TOC node '{}' has an invalid page range",
                node.id
            )));
        }
        if let Some(confidence) = node.confidence {
            if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
                return Err(IndexError::Invalid(format!(
                    "TOC node '{}' has invalid confidence",
                    node.id
                )));
            }
        }
        validate_nodes(&node.children, Some(&node.id), node.level, page_count, ids)?;
    }
    Ok(())
}

/// Persist a validated index as JSON using a temporary file and atomic rename.
pub fn save_document(path: impl AsRef<Path>, document: &PdfDocument) -> Result<(), IndexError> {
    validate_document(document)?;
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp_path = path.with_extension("json.tmp");
    let mut file = File::create(&temp_path)?;
    serde_json::to_writer_pretty(&mut file, document)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(temp_path, path)?;
    Ok(())
}

/// Load a JSON index and reject malformed or internally inconsistent data.
pub fn load_document(path: impl AsRef<Path>) -> Result<PdfDocument, IndexError> {
    let document: PdfDocument = serde_json::from_reader(File::open(path)?)?;
    validate_document(&document)?;
    Ok(document)
}

/// Validate a serialized index from Python, returning a useful Python ValueError on failure.
#[pyfunction]
fn validate_index_json(index_json: &str) -> PyResult<bool> {
    let document: PdfDocument = serde_json::from_str(index_json)
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
    validate_document(&document).map_err(|error| PyValueError::new_err(error.to_string()))?;
    Ok(true)
}

/// Build the suggested TOC from serialized Rust PageRecord values.
#[pyfunction]
fn suggest_toc_json(pages_json: &str) -> PyResult<String> {
    let mut pages: Vec<PageRecord> = serde_json::from_str(pages_json)
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
    classify_document_blocks(&mut pages);
    let toc = build_suggested_toc(&pages);
    serde_json::to_string(&toc).map_err(|error| PyValueError::new_err(error.to_string()))
}

#[derive(Debug, Deserialize)]
struct SearchDocument {
    page_number: PageNumber,
    text: String,
    #[serde(default)]
    title: String,
}

#[derive(Debug, Serialize)]
struct SearchHit {
    page_number: PageNumber,
    score: f32,
    bm25_score: f32,
    similarity_score: f32,
    title_score: f32,
    matched_text: String,
}

/// Rank page text with BM25 and Jaro-Winkler phrase/word similarity.
/// Every required keyword phrase must occur in a page before it can be returned.
#[pyfunction]
fn rank_text_search_json(
    documents_json: &str,
    query: &str,
    required_keywords_json: &str,
    limit: usize,
) -> PyResult<String> {
    let documents: Vec<SearchDocument> = serde_json::from_str(documents_json)
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
    let required_keywords: Vec<String> = serde_json::from_str(required_keywords_json)
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
    let query_tokens = search_tokens(query);
    if query_tokens.is_empty() {
        return Err(PyValueError::new_err(
            "Search query must contain a letter or number.",
        ));
    }

    let required_phrases: Vec<Vec<String>> = required_keywords
        .iter()
        .map(|keyword| search_tokens(keyword))
        .filter(|tokens| !tokens.is_empty())
        .collect();
    let tokenized: Vec<Vec<String>> = documents
        .iter()
        .map(|document| search_tokens(&document.text))
        .collect();
    let title_tokens: Vec<Vec<String>> = documents
        .iter()
        .map(|document| search_tokens(&document.title))
        .collect();
    let eligible: Vec<usize> = tokenized
        .iter()
        .enumerate()
        .filter(|(_, tokens)| {
            required_phrases
                .iter()
                .all(|phrase| contains_token_phrase(tokens, phrase))
        })
        .map(|(index, _)| index)
        .collect();
    if eligible.is_empty() || limit == 0 {
        return Ok("[]".to_owned());
    }

    let average_length = eligible
        .iter()
        .map(|index| tokenized[*index].len())
        .sum::<usize>() as f32
        / eligible.len() as f32;
    let average_length = average_length.max(1.0);
    let mut document_frequency: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for index in &eligible {
        let unique: std::collections::HashSet<&str> =
            tokenized[*index].iter().map(String::as_str).collect();
        for term in unique {
            *document_frequency.entry(term).or_default() += 1;
        }
    }

    let corpus_size = eligible.len() as f32;
    let mut raw_scores = Vec::with_capacity(eligible.len());
    let mut max_bm25 = 0.0_f32;
    for index in eligible {
        let tokens = &tokenized[index];
        let mut term_frequency: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for token in tokens {
            *term_frequency.entry(token.as_str()).or_default() += 1;
        }
        let mut bm25 = 0.0_f32;
        for term in &query_tokens {
            let tf = *term_frequency.get(term.as_str()).unwrap_or(&0) as f32;
            if tf == 0.0 {
                continue;
            }
            let df = *document_frequency.get(term.as_str()).unwrap_or(&0) as f32;
            let idf = (1.0 + (corpus_size - df + 0.5) / (df + 0.5)).ln();
            let k1 = 1.5;
            let b = 0.75;
            let denominator = tf + k1 * (1.0 - b + b * tokens.len() as f32 / average_length);
            bm25 += idf * (tf * (k1 + 1.0)) / denominator;
        }
        max_bm25 = max_bm25.max(bm25);
        raw_scores.push((index, bm25));
    }

    let single_term_query = query_tokens.len() == 1;
    let mut hits = Vec::new();
    for (index, bm25_score) in raw_scores {
        let (similarity_score, matched_text) =
            best_search_similarity(&query_tokens, &tokenized[index]);
        let title_score = best_search_similarity(&query_tokens, &title_tokens[index]).0;
        if bm25_score == 0.0 && similarity_score < 0.78 && title_score < 0.78 {
            continue;
        }
        let normalized_bm25 = if max_bm25 > 0.0 {
            bm25_score / max_bm25
        } else {
            0.0
        };
        let content_score = if single_term_query {
            normalized_bm25 * 0.55 + similarity_score * 0.45
        } else {
            normalized_bm25 * 0.75 + similarity_score * 0.25
        };
        let score = content_score + title_score * 0.5;
        hits.push(SearchHit {
            page_number: documents[index].page_number,
            score,
            bm25_score,
            similarity_score,
            title_score,
            matched_text,
        });
    }
    hits.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.page_number.cmp(&right.page_number))
    });
    hits.truncate(limit);
    serde_json::to_string(&hits).map_err(|error| PyValueError::new_err(error.to_string()))
}

fn search_tokens(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn contains_token_phrase(tokens: &[String], phrase: &[String]) -> bool {
    !phrase.is_empty()
        && tokens
            .windows(phrase.len())
            .any(|window| window.iter().zip(phrase).all(|(left, right)| left == right))
}

fn best_search_similarity(query: &[String], document: &[String]) -> (f32, String) {
    if query.is_empty() || document.is_empty() {
        return (0.0, String::new());
    }
    if query.len() == 1 {
        return document
            .iter()
            .map(|token| (jaro_winkler(&query[0], token), token.clone()))
            .max_by(|left, right| left.0.total_cmp(&right.0))
            .unwrap_or((0.0, String::new()));
    }
    if document.len() < query.len() {
        return (0.0, String::new());
    }
    let query_phrase = query.join(" ");
    document
        .windows(query.len())
        .map(|window| {
            let phrase = window.join(" ");
            (jaro_winkler(&query_phrase, &phrase), phrase)
        })
        .max_by(|left, right| left.0.total_cmp(&right.0))
        .unwrap_or((0.0, String::new()))
}

fn jaro_winkler(left: &str, right: &str) -> f32 {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    if left == right {
        return 1.0;
    }
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }

    let match_distance = (left.len().max(right.len()) / 2).saturating_sub(1);
    let mut left_matches = vec![false; left.len()];
    let mut right_matches = vec![false; right.len()];
    let mut matches = 0_usize;
    for (left_index, left_character) in left.iter().enumerate() {
        let start = left_index.saturating_sub(match_distance);
        let end = (left_index + match_distance + 1).min(right.len());
        if let Some(right_index) =
            (start..end).find(|index| !right_matches[*index] && right[*index] == *left_character)
        {
            left_matches[left_index] = true;
            right_matches[right_index] = true;
            matches += 1;
        }
    }
    if matches == 0 {
        return 0.0;
    }

    let matched_left: Vec<char> = left
        .iter()
        .zip(&left_matches)
        .filter_map(|(character, matched)| (*matched).then_some(*character))
        .collect();
    let matched_right: Vec<char> = right
        .iter()
        .zip(&right_matches)
        .filter_map(|(character, matched)| (*matched).then_some(*character))
        .collect();
    let transpositions = matched_left
        .iter()
        .zip(&matched_right)
        .filter(|(left_character, right_character)| left_character != right_character)
        .count() as f32
        / 2.0;
    let matches = matches as f32;
    let jaro = (matches / left.len() as f32
        + matches / right.len() as f32
        + (matches - transpositions) / matches)
        / 3.0;
    let prefix = left
        .iter()
        .zip(&right)
        .take_while(|(left_character, right_character)| left_character == right_character)
        .count()
        .min(4) as f32;
    if jaro > 0.7 {
        jaro + prefix * 0.1 * (1.0 - jaro)
    } else {
        jaro
    }
}

fn shared_pdfium() -> PyResult<&'static Pdfium> {
    static PDFIUM: OnceLock<Result<Pdfium, String>> = OnceLock::new();
    PDFIUM
        .get_or_init(|| pdfium_bundled::bind_bundled().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| PyValueError::new_err(format!("Could not initialize PDFium: {error}")))
}

/// Extract page text and character layout/style data from a complete PDF byte buffer.
/// The result contains both classified pages and a suggested nested TOC.
#[pyfunction]
fn extract_pdf_document(pdf_bytes: Vec<u8>) -> PyResult<String> {
    let pdfium = shared_pdfium()?;
    let document = pdfium
        .load_pdf_from_byte_vec(pdf_bytes, None)
        .map_err(|error| PyValueError::new_err(format!("Could not read PDF: {error}")))?;

    let mut pages = Vec::with_capacity(document.pages().len() as usize);
    for (page_index, page) in document.pages().iter().enumerate() {
        let page_number = page_index as u32 + 1;
        let width = page.width().value;
        let height = page.height().value;
        let text_page = page.text().map_err(|error| {
            PyValueError::new_err(format!("Could not read page {page_number}: {error}"))
        })?;
        let chars = text_page.chars();
        let mut lines: Vec<Vec<ExtractedChar>> = Vec::new();

        for ch in chars.iter() {
            let Some(text) = ch.unicode_string() else {
                continue;
            };
            if text.is_empty() || text == "\r" || text == "\n" {
                continue;
            }
            let Ok(bounds) = ch.loose_bounds() else {
                continue;
            };
            let left = bounds.left().value;
            let right = bounds.right().value;
            let bottom = bounds.bottom().value;
            let top = bounds.top().value;
            let font_size = ch.unscaled_font_size().value.max(0.0);
            let center_y = (top + bottom) / 2.0;
            let font_name = ch.font_name();
            let font_style = font_name.to_ascii_lowercase();
            let bold = ["bold", "black", "heavy", "demi", "semibold"]
                .iter()
                .any(|marker| font_style.contains(marker));
            let italic = ch.font_is_italic();
            let color = ch.fill_color().ok().map(|color| {
                [
                    color.red() as f32 / 255.0,
                    color.green() as f32 / 255.0,
                    color.blue() as f32 / 255.0,
                ]
            });
            let extracted = ExtractedChar {
                text,
                rect: Rect {
                    x: left,
                    y: (height - top).max(0.0),
                    width: (right - left).max(0.0),
                    height: (top - bottom).max(0.0),
                },
                center_y,
                font_name: if font_name.is_empty() {
                    None
                } else {
                    Some(font_name)
                },
                font_size: if font_size > 0.0 {
                    Some(font_size)
                } else {
                    None
                },
                bold,
                italic,
                color,
            };

            let line_tolerance = (font_size * 0.45).max(2.0);
            if let Some(line) = lines.iter_mut().find(|line| {
                let avg_y = line.iter().map(|item| item.center_y).sum::<f32>() / line.len() as f32;
                (avg_y - center_y).abs() <= line_tolerance
            }) {
                line.push(extracted);
            } else {
                lines.push(vec![extracted]);
            }
        }

        for line in &mut lines {
            line.sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
        }
        lines.sort_by(|a, b| {
            let ay = a.iter().map(|c| c.center_y).sum::<f32>() / a.len() as f32;
            let by = b.iter().map(|c| c.center_y).sum::<f32>() / b.len() as f32;
            by.total_cmp(&ay)
        });

        // PDFium can return characters from multiple columns on the same baseline.
        // Split a visual line at unusually large horizontal gaps before making blocks.
        let mut fragments: Vec<Vec<ExtractedChar>> = Vec::new();
        for line in lines {
            let mut fragment: Vec<ExtractedChar> = Vec::new();
            for ch in line {
                let split_here = fragment.last().is_some_and(|previous| {
                    let gap = ch.rect.x - (previous.rect.x + previous.rect.width);
                    let font_size = previous.font_size.unwrap_or(10.0);
                    gap > (font_size * 1.8).max(width * 0.02)
                });
                if split_here {
                    fragments.push(std::mem::take(&mut fragment));
                }
                fragment.push(ch);
            }
            if !fragment.is_empty() {
                fragments.push(fragment);
            }
        }
        fragments.sort_by(|a, b| {
            let ay = a.iter().map(|c| c.center_y).sum::<f32>() / a.len() as f32;
            let by = b.iter().map(|c| c.center_y).sum::<f32>() / b.len() as f32;
            by.total_cmp(&ay).then_with(|| {
                a.iter()
                    .map(|c| c.rect.x)
                    .fold(f32::INFINITY, f32::min)
                    .total_cmp(&b.iter().map(|c| c.rect.x).fold(f32::INFINITY, f32::min))
            })
        });

        let mut blocks = Vec::with_capacity(fragments.len());
        let mut previous_bottom = 0.0_f32;
        for (line_index, line) in fragments.into_iter().enumerate() {
            let min_x = line.iter().map(|c| c.rect.x).fold(f32::INFINITY, f32::min);
            let max_x = line
                .iter()
                .map(|c| c.rect.x + c.rect.width)
                .fold(f32::NEG_INFINITY, f32::max);
            let min_y = line.iter().map(|c| c.rect.y).fold(f32::INFINITY, f32::min);
            let max_y = line
                .iter()
                .map(|c| c.rect.y + c.rect.height)
                .fold(f32::NEG_INFINITY, f32::max);
            let spans: Vec<TextSpan> = line
                .iter()
                .map(|c| TextSpan {
                    text: c.text.clone(),
                    bbox: c.rect,
                    font_name: c.font_name.clone(),
                    font_size: c.font_size,
                    bold: c.bold,
                    italic: c.italic,
                    color: c.color,
                })
                .collect();
            let mut line_text = String::new();
            for (index, ch) in line.iter().enumerate() {
                if index > 0 {
                    let previous = &line[index - 1];
                    let horizontal_gap = ch.rect.x - (previous.rect.x + previous.rect.width);
                    let font_size = previous.font_size.unwrap_or(10.0);
                    if horizontal_gap > (font_size * 0.16).max(0.8)
                        && !previous.text.chars().all(char::is_whitespace)
                        && !ch.text.chars().all(char::is_whitespace)
                    {
                        line_text.push(' ');
                    }
                }
                line_text.push_str(&ch.text);
            }
            let gap = (min_y - previous_bottom).max(0.0) / height.max(1.0);
            blocks.push(TextBlock {
                id: format!("p{page_number}-line{line_index}"),
                text: line_text,
                bbox: Rect {
                    x: min_x,
                    y: min_y,
                    width: (max_x - min_x).max(0.0),
                    height: (max_y - min_y).max(0.0),
                },
                reading_order: line_index as u32,
                spans,
                role: ClassifiedRole::Unknown,
                whitespace_before: gap,
            });
            previous_bottom = previous_bottom.max(max_y);
        }

        pages.push(PageRecord {
            number: page_number,
            width,
            height,
            rotation: 0,
            blocks,
        });
    }

    classify_document_blocks(&mut pages);
    let toc = build_suggested_toc(&pages);
    serde_json::to_string(&serde_json::json!({"pages": pages, "toc": toc}))
        .map_err(|error| PyValueError::new_err(error.to_string()))
}

struct ExtractedChar {
    text: String,
    rect: Rect,
    center_y: f32,
    font_name: Option<String>,
    font_size: Option<f32>,
    bold: bool,
    italic: bool,
    color: Option<[f32; 3]>,
}

#[pymodule]
fn _page_index(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(validate_index_json, module)?)?;
    module.add_function(wrap_pyfunction!(suggest_toc_json, module)?)?;
    module.add_function(wrap_pyfunction!(rank_text_search_json, module)?)?;
    module.add_function(wrap_pyfunction!(extract_pdf_document, module)?)?;
    Ok(())
}

/// Classify heading candidates using whole-document numbering patterns and layout.
/// Numbered clauses take their level from their numeric depth; other headings use
/// document-wide font-size ranks so page-to-page body variation does not reset levels.
pub fn classify_document_blocks(pages: &mut [PageRecord]) {
    #[derive(Clone, Copy)]
    struct Candidate {
        page: usize,
        block: usize,
        size: f32,
        confidence: f32,
        numbered_level: Option<u8>,
        numbered_candidate: bool,
        style_candidate: bool,
        bold_left: bool,
        centered_phrase: bool,
    }

    for page in pages.iter_mut() {
        for block in &mut page.blocks {
            if block.role != ClassifiedRole::HeaderFooter {
                block.role = ClassifiedRole::Unknown;
            }
        }
    }

    let mut candidates = Vec::new();
    let mut numbered_prefixes = std::collections::HashSet::new();

    for (page_index, page) in pages.iter().enumerate() {
        let (content_left, content_right) = page_content_bounds(page);
        for (block_index, block) in page.blocks.iter().enumerate() {
            if block.text.trim().is_empty() || block.role == ClassifiedRole::HeaderFooter {
                continue;
            }

            let bold_ratio = if block.spans.is_empty() {
                0.0
            } else {
                block.spans.iter().filter(|span| span.bold).count() as f32
                    / block.spans.len() as f32
            };
            let is_bold = bold_ratio >= 0.5;
            let centered = is_centered(block, page.width);
            let left_aligned = is_left_aligned(block, page);
            let justified = is_justified(block, content_left, content_right);
            let caption_or_table = is_caption_or_table(&block.text);
            let list_item = is_list_item(&block.text);
            let has_letters = block.text.chars().any(char::is_alphabetic);
            let numbering = numbering_info(&block.text);
            let acceptable_numbering = numbering.as_ref().is_some_and(|(_, level)| {
                *level > 1
                    || is_bold
                    || is_mostly_uppercase_after_number(&block.text)
                    || looks_title_case_after_number(&block.text)
            });

            let numbered_candidate = !list_item
                && !caption_or_table
                && (left_aligned || justified)
                && acceptable_numbering;
            let bold_left = is_bold && left_aligned;
            let style_heading = !list_item
                && has_letters
                && !caption_or_table
                && (centered || justified || bold_left);
            if !numbered_candidate && !style_heading {
                continue;
            }

            if numbered_candidate {
                if let Some((prefix, _)) = &numbering {
                    numbered_prefixes.insert(prefix.clone());
                }
            }
            let size = average_font_size(block);
            candidates.push(Candidate {
                page: page_index,
                block: block_index,
                size,
                confidence: if numbered_candidate {
                    if is_bold { 0.96 } else { 0.86 }
                } else if centered {
                    0.88
                } else if is_bold && left_aligned {
                    0.84
                } else {
                    0.76
                },
                numbered_level: numbering.map(|(_, level)| level),
                numbered_candidate,
                style_candidate: style_heading,
                bold_left,
                centered_phrase: centered && block.text.split_whitespace().count() >= 3,
            });
        }
    }

    // A numbering scheme must repeat across distinct section prefixes. When one
    // exists, use it as this document's heading signal and ignore centered figure,
    // table, and illustration labels. Unnumbered books use the style rules instead.
    let dotted_number_count = numbered_prefixes
        .iter()
        .filter(|prefix| prefix.contains('.'))
        .count();
    let top_level_number_count = numbered_prefixes
        .iter()
        .filter(|prefix| !prefix.contains('.'))
        .count();
    let has_numbering_pattern =
        numbered_prefixes.len() >= 2 && (dotted_number_count >= 2 || top_level_number_count >= 3);
    candidates.retain(|candidate| {
        if has_numbering_pattern {
            candidate.numbered_candidate || candidate.bold_left || candidate.centered_phrase
        } else {
            candidate.style_candidate
        }
    });

    let mut size_levels: Vec<f32> = candidates
        .iter()
        .filter(|candidate| candidate.size > 0.0 && (pages.len() <= 1 || candidate.page > 0))
        .map(|candidate| candidate.size)
        .collect();
    size_levels.sort_by(|a, b| b.total_cmp(a));
    size_levels.dedup_by(|a, b| (*a - *b).abs() < 0.75);

    for candidate in candidates {
        let page = &mut pages[candidate.page];
        let block = &mut page.blocks[candidate.block];
        let numeric_level = if has_numbering_pattern && candidate.numbered_candidate {
            candidate.numbered_level
        } else {
            None
        };
        let level = numeric_level.unwrap_or_else(|| {
            size_levels
                .iter()
                .position(|size| (*size - candidate.size).abs() < 0.75)
                .unwrap_or(0)
                .min(5) as u8
                + 1
        });
        block.role = ClassifiedRole::Heading {
            level,
            confidence: candidate.confidence,
        };
    }
}

/// Keep the older single-page API useful for Python supplied page records.
pub fn classify_page_blocks(page: &mut PageRecord) {
    classify_document_blocks(std::slice::from_mut(page));
}

fn average_font_size(block: &TextBlock) -> f32 {
    let sizes: Vec<f32> = block
        .spans
        .iter()
        .filter_map(|span| span.font_size)
        .filter(|size| size.is_finite() && *size > 0.0)
        .collect();
    if sizes.is_empty() {
        0.0
    } else {
        sizes.iter().sum::<f32>() / sizes.len() as f32
    }
}

fn page_content_bounds(page: &PageRecord) -> (f32, f32) {
    let has_long_lines = page
        .blocks
        .iter()
        .any(|block| block.text.split_whitespace().count() >= 4);
    let mut left_edges: Vec<f32> = page
        .blocks
        .iter()
        .filter(|block| {
            !block.text.trim().is_empty()
                && (!has_long_lines || block.text.split_whitespace().count() >= 4)
        })
        .map(|block| block.bbox.x)
        .filter(|x| x.is_finite())
        .collect();
    let mut right_edges: Vec<f32> = page
        .blocks
        .iter()
        .filter(|block| {
            !block.text.trim().is_empty()
                && (!has_long_lines || block.text.split_whitespace().count() >= 4)
        })
        .map(|block| block.bbox.x + block.bbox.width)
        .filter(|x| x.is_finite())
        .collect();
    if left_edges.is_empty() || right_edges.is_empty() {
        return (0.0, page.width.max(0.0));
    }
    left_edges.sort_by(f32::total_cmp);
    right_edges.sort_by(f32::total_cmp);
    let left = left_edges[left_edges.len() / 10];
    let right = right_edges[(right_edges.len() * 9 / 10).min(right_edges.len() - 1)];
    (left, right.max(left))
}

fn is_centered(block: &TextBlock, page_width: f32) -> bool {
    if page_width <= 0.0 || block.bbox.width <= 0.0 || block.bbox.width >= page_width * 0.68 {
        return false;
    }
    let center = block.bbox.x + block.bbox.width / 2.0;
    let tolerance = (average_font_size(block) * 1.5).max(page_width * 0.025);
    (center - page_width / 2.0).abs() <= tolerance
}

fn is_list_item(text: &str) -> bool {
    let trimmed = text.trim_start();
    ["•", "▪", "◦", "‣", "⁃", "– ", "- ", "* "]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

fn is_left_aligned(block: &TextBlock, page: &PageRecord) -> bool {
    if page.width <= 0.0 {
        return false;
    }
    let tolerance = page.width * 0.018;
    let anchors: Vec<f32> = page
        .blocks
        .iter()
        .filter(|line| {
            line.text.split_whitespace().count() >= 3 && line.bbox.width >= page.width * 0.12
        })
        .map(|line| line.bbox.x)
        .collect();
    if anchors.is_empty() {
        return (block.bbox.x - content_min_x(page)).abs() <= page.width * 0.025;
    }
    anchors
        .iter()
        .any(|anchor| (block.bbox.x - anchor).abs() <= tolerance)
}

fn content_min_x(page: &PageRecord) -> f32 {
    let min_x = page
        .blocks
        .iter()
        .filter(|block| !block.text.trim().is_empty())
        .map(|block| block.bbox.x)
        .fold(f32::INFINITY, f32::min);
    if min_x.is_finite() { min_x } else { 0.0 }
}

fn is_justified(block: &TextBlock, content_left: f32, content_right: f32) -> bool {
    let words = block.text.split_whitespace().count();
    let content_width = content_right - content_left;
    if words < 3 || content_width <= 0.0 || block.bbox.width < content_width * 0.88 {
        return false;
    }
    if (block.bbox.x - content_left).abs() > content_width * 0.035
        || ((block.bbox.x + block.bbox.width) - content_right).abs() > content_width * 0.035
    {
        return false;
    }

    let space_widths: Vec<f32> = block
        .spans
        .iter()
        .filter(|span| span.text.chars().all(char::is_whitespace))
        .map(|span| span.bbox.width)
        .filter(|width| width.is_finite() && *width > 0.0)
        .collect();
    if space_widths.len() < 2 {
        return false;
    }
    let mean = space_widths.iter().sum::<f32>() / space_widths.len() as f32;
    let variance = space_widths
        .iter()
        .map(|width| (width - mean).powi(2))
        .sum::<f32>()
        / space_widths.len() as f32;
    mean > 0.0 && variance.sqrt() / mean <= 0.35
}

fn numbering_info(text: &str) -> Option<(String, u8)> {
    let trimmed = text.trim_start();
    let end = trimmed
        .char_indices()
        .take_while(|(_, ch)| ch.is_ascii_digit() || *ch == '.')
        .map(|(index, ch)| index + ch.len_utf8())
        .last()?;
    let number = trimmed[..end].trim_end_matches('.');
    let remainder = trimmed[end..].trim_start();
    let parts: Vec<&str> = number.split('.').collect();
    let separator = trimmed[end..].chars().next()?;
    if parts.is_empty()
        || parts.len() > 6
        || !separator.is_whitespace()
        || parts[0].parse::<u32>().ok()? == 0
        || remainder.is_empty()
        || !remainder.chars().any(char::is_alphabetic)
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some((number.to_owned(), parts.len() as u8))
}

fn is_caption_or_table(text: &str) -> bool {
    let normalized = text.trim_start().to_ascii_uppercase();
    [
        "FIG.", "FIG ", "FIGURE ", "FLO.", "TABLE ", "CLAUSE ", "CLAUSES ", "(CLAUSE", "(CLAUSES",
        "ICLAUSE",
    ]
    .iter()
    .any(|prefix| normalized.starts_with(prefix))
}

fn numbering_key(text: &str) -> Option<Vec<u32>> {
    let (prefix, _) = numbering_info(text)?;
    prefix
        .split('.')
        .map(|part| part.parse::<u32>().ok())
        .collect()
}

fn is_mostly_uppercase_after_number(text: &str) -> bool {
    let Some((prefix, _)) = numbering_info(text) else {
        return false;
    };
    let title = text.trim_start().get(prefix.len()..).unwrap_or("");
    let letters: Vec<char> = title.chars().filter(|ch| ch.is_alphabetic()).collect();
    !letters.is_empty()
        && letters.iter().filter(|ch| ch.is_uppercase()).count() as f32 / letters.len() as f32
            >= 0.75
}

fn looks_title_case_after_number(text: &str) -> bool {
    let Some((prefix, _)) = numbering_info(text) else {
        return false;
    };
    let title = text.trim_start().get(prefix.len()..).unwrap_or("");
    let words: Vec<&str> = title
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphabetic))
        .collect();
    !words.is_empty()
        && words.len() <= 10
        && words
            .iter()
            .filter(|word| {
                word.chars()
                    .find(|ch| ch.is_alphabetic())
                    .is_some_and(|ch| ch.is_uppercase())
            })
            .count() as f32
            / words.len() as f32
            >= 0.6
}

/// Build a nested, suggested TOC and inclusive page ranges from classified headings.
pub fn build_suggested_toc(pages: &[PageRecord]) -> Vec<TocNode> {
    let mut headings: Vec<(PageNumber, u32, String, u8, f32, String)> = pages
        .iter()
        .flat_map(|page| {
            page.blocks.iter().filter_map(move |block| {
                if let ClassifiedRole::Heading { level, confidence } = block.role {
                    Some((
                        page.number,
                        block.reading_order,
                        block.text.trim().to_owned(),
                        level,
                        confidence,
                        block.id.clone(),
                    ))
                } else {
                    None
                }
            })
        })
        .filter(|(_, _, title, _, _, _)| !title.is_empty())
        .collect();
    headings.sort_by_key(|(page, order, ..)| (*page, *order));

    let mut flat: Vec<TocNode> = Vec::new();
    for (i, (page, _, title, level, confidence, block_id)) in headings.iter().enumerate() {
        let end_page = headings
            .iter()
            .skip(i + 1)
            .find(|(_, _, next_title, next_level, _, _)| {
                closes_heading_range(title, *level, next_title, *next_level)
            })
            .map(|(next_page, ..)| next_page.saturating_sub(1).max(*page))
            .unwrap_or_else(|| pages.iter().map(|p| p.number).max().unwrap_or(*page));
        flat.push(TocNode {
            id: format!("toc-{page}-{block_id}"),
            title: title.clone(),
            level: *level,
            start_page: *page,
            end_page,
            parent_id: None,
            source: TocSource::Suggested,
            confidence: Some(*confidence),
            heading_block_id: Some(block_id.clone()),
            keywords: Vec::new(),
            children: Vec::new(),
        });
    }
    let mut toc = nest_nodes(flat);
    sort_numbered_siblings(&mut toc);
    toc
}

fn sort_numbered_siblings(nodes: &mut [TocNode]) {
    if nodes
        .iter()
        .all(|node| numbering_key(&node.title).is_some())
    {
        nodes.sort_by(|left, right| {
            numbering_key(&left.title)
                .cmp(&numbering_key(&right.title))
                .then_with(|| left.start_page.cmp(&right.start_page))
        });
    }
    for node in nodes {
        sort_numbered_siblings(&mut node.children);
    }
}

fn nest_nodes(flat: Vec<TocNode>) -> Vec<TocNode> {
    let mut roots: Vec<TocNode> = Vec::new();
    let mut last_at_level: std::collections::BTreeMap<u8, String> =
        std::collections::BTreeMap::new();
    for mut node in flat {
        let numeric_parent =
            numbering_key(&node.title).and_then(|key| find_numbered_parent_id(&roots, &key));
        let parent_id = if numbering_key(&node.title).is_some() {
            numeric_parent
        } else {
            last_at_level
                .range(..node.level)
                .next_back()
                .map(|(_, parent_id)| parent_id.clone())
        };
        node.parent_id = parent_id.clone();
        let node_id = node.id.clone();
        let node_level = node.level;
        if let Some(parent_id) = parent_id {
            if !push_child_to_id(&mut roots, &parent_id, node.clone()) {
                roots.push(node);
            }
        } else {
            roots.push(node);
        }
        last_at_level.retain(|level, _| *level < node_level);
        last_at_level.insert(node_level, node_id);
    }
    roots
}

fn find_numbered_parent_id(nodes: &[TocNode], child_key: &[u32]) -> Option<String> {
    fn visit(nodes: &[TocNode], child_key: &[u32], best: &mut Option<(usize, String)>) {
        for node in nodes {
            if let Some(parent_key) = numbering_key(&node.title) {
                if parent_key.len() < child_key.len()
                    && child_key.starts_with(&parent_key)
                    && best
                        .as_ref()
                        .is_none_or(|(depth, _)| parent_key.len() > *depth)
                {
                    *best = Some((parent_key.len(), node.id.clone()));
                }
            }
            visit(&node.children, child_key, best);
        }
    }

    let mut best = None;
    visit(nodes, child_key, &mut best);
    best.map(|(_, id)| id)
}

fn push_child_to_id(nodes: &mut [TocNode], parent_id: &str, child: TocNode) -> bool {
    for node in nodes {
        if node.id == parent_id {
            node.children.push(child);
            return true;
        }
        if push_child_to_id(&mut node.children, parent_id, child.clone()) {
            return true;
        }
    }
    false
}

fn closes_heading_range(title: &str, level: u8, next_title: &str, next_level: u8) -> bool {
    match (numbering_key(title), numbering_key(next_title)) {
        (Some(parent), Some(next)) => !(next.len() > parent.len() && next.starts_with(&parent)),
        _ => next_level <= level,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(id: &str, text: &str, size: f32, bold: bool, order: u32) -> TextBlock {
        TextBlock {
            id: id.into(),
            text: text.into(),
            bbox: Rect::default(),
            reading_order: order,
            spans: vec![TextSpan {
                text: text.into(),
                bbox: Rect::default(),
                font_name: Some("Test".into()),
                font_size: Some(size),
                bold,
                italic: false,
                color: Some([0.0, 0.0, 0.0]),
            }],
            role: ClassifiedRole::Unknown,
            whitespace_before: 0.03,
        }
    }

    #[test]
    fn identifies_bold_larger_line_as_heading() {
        let mut page = PageRecord {
            number: 1,
            width: 600.0,
            height: 800.0,
            rotation: 0,
            blocks: vec![
                block(
                    "p",
                    "Regular paragraph line with enough words",
                    10.0,
                    false,
                    0,
                ),
                block("h", "Introduction", 18.0, true, 1),
            ],
        };
        classify_page_blocks(&mut page);
        assert!(matches!(page.blocks[0].role, ClassifiedRole::Unknown));
        assert!(matches!(
            page.blocks[1].role,
            ClassifiedRole::Heading { level: 1, .. }
        ));
    }

    #[test]
    fn creates_nested_toc_with_inclusive_page_ranges() {
        let pages = vec![
            PageRecord {
                number: 1,
                width: 0.0,
                height: 0.0,
                rotation: 0,
                blocks: vec![
                    {
                        let mut b = block("a", "Chapter 1", 20.0, true, 0);
                        b.role = ClassifiedRole::Heading {
                            level: 1,
                            confidence: 0.9,
                        };
                        b
                    },
                    {
                        let mut b = block("b", "Background", 14.0, true, 1);
                        b.role = ClassifiedRole::Heading {
                            level: 2,
                            confidence: 0.8,
                        };
                        b
                    },
                ],
            },
            PageRecord {
                number: 2,
                width: 0.0,
                height: 0.0,
                rotation: 0,
                blocks: vec![],
            },
            PageRecord {
                number: 3,
                width: 0.0,
                height: 0.0,
                rotation: 0,
                blocks: vec![{
                    let mut b = block("c", "Chapter 2", 20.0, true, 0);
                    b.role = ClassifiedRole::Heading {
                        level: 1,
                        confidence: 0.9,
                    };
                    b
                }],
            },
        ];
        let toc = build_suggested_toc(&pages);
        assert_eq!(toc.len(), 2);
        assert_eq!(toc[0].title, "Chapter 1");
        assert_eq!((toc[0].start_page, toc[0].end_page), (1, 2));
        assert_eq!(toc[0].children.len(), 1);
        assert_eq!(toc[0].children[0].title, "Background");
        assert_eq!(toc[1].start_page, 3);
        assert_eq!(toc[1].end_page, 3);
        assert_eq!(
            toc[0].children[0].parent_id.as_deref(),
            Some(toc[0].id.as_str())
        );
    }

    #[test]
    fn empty_document_produces_empty_toc() {
        assert!(build_suggested_toc(&[]).is_empty());
    }

    fn sample_document() -> PdfDocument {
        PdfDocument {
            id: "doc-1".into(),
            page_count: 3,
            pages: vec![
                PageRecord {
                    number: 1,
                    width: 600.0,
                    height: 800.0,
                    rotation: 0,
                    blocks: vec![],
                },
                PageRecord {
                    number: 2,
                    width: 600.0,
                    height: 800.0,
                    rotation: 0,
                    blocks: vec![],
                },
                PageRecord {
                    number: 3,
                    width: 600.0,
                    height: 800.0,
                    rotation: 0,
                    blocks: vec![],
                },
            ],
            toc: vec![],
        }
    }

    #[test]
    fn validates_page_ranges_and_toc_hierarchy() {
        let mut document = sample_document();
        document.toc.push(TocNode {
            id: "chapter-1".into(),
            title: "Chapter 1".into(),
            level: 1,
            start_page: 1,
            end_page: 3,
            parent_id: None,
            source: TocSource::UserCreated,
            confidence: None,
            heading_block_id: None,
            keywords: vec![],
            children: vec![],
        });
        assert!(validate_document(&document).is_ok());
        document.toc[0].end_page = 4;
        assert!(validate_document(&document).is_err());
    }

    #[test]
    fn saves_and_loads_json_index() {
        let mut document = sample_document();
        document.toc.push(TocNode {
            id: "section-a".into(),
            title: "Section A".into(),
            level: 1,
            start_page: 1,
            end_page: 3,
            parent_id: None,
            source: TocSource::UserCreated,
            confidence: None,
            heading_block_id: None,
            keywords: vec!["intro".into()],
            children: vec![],
        });
        let path = std::env::temp_dir().join(format!("pdf-page-index-{}.json", std::process::id()));
        save_document(&path, &document).unwrap();
        let loaded = load_document(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(loaded, document);
    }
}
