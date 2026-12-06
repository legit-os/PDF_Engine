"""Python-facing convenience wrappers for the Rust PDF index core."""

import json
from typing import Any
from io import BytesIO

from pypdf import PdfReader

from package.native_loader import load_page_index_extension


_page_index = load_page_index_extension()


def validate_index(document: dict[str, Any]) -> bool:
    """Validate a JSON-compatible PDF index using the Rust data model."""
    return _page_index.validate_index_json(json.dumps(document))


def suggest_toc(pages: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Classify extracted page blocks and return a nested suggested TOC."""
    return json.loads(_page_index.suggest_toc_json(json.dumps(pages)))


def extract_pdf_document(pdf_bytes: bytes) -> dict[str, Any]:
    """Extract per-page text/layout and suggested TOC from the original PDF bytes."""
    return json.loads(_page_index.extract_pdf_document(pdf_bytes))


def rank_text_pages(
    extracted_pages: list[dict[str, Any]],
    query: str,
    required_keywords: list[str] | None = None,
    limit: int = 50,
    page_titles: dict[int, list[str]] | None = None,
) -> list[dict[str, Any]]:
    """Rank extracted page text with Rust BM25 and Jaro-Winkler similarity."""
    documents = [
        {
            "page_number": int(page.get("number", 0)),
            "text": "\n".join(
                str(block.get("text", "")) for block in page.get("blocks", [])
            ),
            "title": " ".join((page_titles or {}).get(int(page.get("number", 0)), [])),
        }
        for page in extracted_pages
    ]
    return json.loads(
        _page_index.rank_text_search_json(
            json.dumps(documents, ensure_ascii=False),
            query,
            json.dumps(required_keywords or [], ensure_ascii=False),
            limit,
        )
    )


def extract_pdf_bookmarks(pdf_bytes: bytes, page_offset: int = 0) -> list[dict[str, Any]]:
    """Read existing PDF bookmarks as flat TOC rows using 1-based working page numbers."""
    reader = PdfReader(BytesIO(pdf_bytes))
    rows: list[dict[str, Any]] = []

    def visit(items: list[Any], level: int = 1) -> None:
        for item in items:
            if isinstance(item, list):
                visit(item, level + 1)
                continue
            page_index = reader.get_destination_page_number(item)
            if page_index is None or page_index < 0:
                continue
            rows.append({
                "title": str(item.title).strip(),
                "level": level,
                "start_page": page_offset + page_index + 1,
                "end_page": page_offset + page_index + 1,
                "keywords": "",
            })

    visit(reader.outline)
    return rows
