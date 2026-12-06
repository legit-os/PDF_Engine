from __future__ import annotations

import html
import json
import uuid

import streamlit as st

from package.page_index import extract_pdf_bookmarks, extract_pdf_document, rank_text_pages, validate_index
from package.utils import merge_pdf_pages
from package.utils.pdf_to_image import pdf_page_to_image


st.set_page_config(layout="wide")
st.title("PDF Index")
st.caption("Extract the PDF text, create a suggested table of contents, then add sections yourself.")

pages = st.session_state.get("pages", [])
if not pages:
    st.info("Upload a PDF or create pages first.")
    st.stop()

page_count = len(pages)
page_ids = tuple(str(page["page_id"]) for page in pages)
st.caption(f"Working document · {page_count} pages")


@st.cache_data(show_spinner=False, max_entries=64)
def render_search_page(pdf_bytes: bytes):
    """Render a source page on demand and cache its small preview image."""
    rendered = pdf_page_to_image(pdf_bytes, dpi=110)
    if not rendered:
        raise ValueError("No page image was produced.")
    return rendered[0]


def flatten_nodes(nodes: list[dict], rows: list[dict] | None = None) -> list[dict]:
    rows = [] if rows is None else rows
    for node in nodes:
        rows.append({
            "title": node["title"],
            "level": int(node["level"]),
            "start_page": int(node["start_page"]),
            "end_page": int(node["end_page"]),
            "keywords": ", ".join(node.get("keywords", [])),
        })
        flatten_nodes(node.get("children", []), rows)
    return rows


def make_toc_tree(rows: list[dict]) -> list[dict]:
    roots: list[dict] = []
    stack: list[dict] = []
    ordered_rows = sorted(
        enumerate(rows, start=1),
        key=lambda item: (int(item[1].get("start_page", 1)), item[0]),
    )
    for index, row in ordered_rows:
        title = str(row.get("title", "")).strip()
        if not title:
            continue
        level = int(row.get("level", 1))
        start_page = int(row.get("start_page", 1))
        end_page = int(row.get("end_page", page_count))
        if level < 1 or start_page < 1 or end_page < start_page or end_page > page_count:
            raise ValueError(f"Invalid TOC row for '{title}'. Check its level and page range.")

        while stack and int(stack[-1]["level"]) >= level:
            stack.pop()
        parent = stack[-1] if stack else None
        if parent and start_page < int(parent["start_page"]):
            raise ValueError(f"'{title}' starts before its parent section.")

        node = {
            "id": f"toc-{index}-{uuid.uuid4().hex[:8]}",
            "title": title,
            "level": level,
            "start_page": start_page,
            "end_page": end_page,
            "parent_id": parent["id"] if parent else None,
            "source": "UserCreated",
            "confidence": None,
            "heading_block_id": None,
            "keywords": [word.strip() for word in str(row.get("keywords", "")).split(",") if word.strip()],
            "children": [],
        }
        (parent["children"] if parent else roots).append(node)
        stack.append(node)
    return roots


def render_toc(nodes: list[dict]) -> str:
    items = []
    for node in nodes:
        title = html.escape(node["title"])
        start = int(node["start_page"])
        end = int(node["end_page"])
        page_label = f"p. {start}" if start == end else f"pp. {start}–{end}"
        children = render_toc(node["children"])
        row = (f'<span class="toc-title">{title}</span>'
               f'<span class="toc-pages">{page_label}</span>')
        if children:
            items.append(f'<li><details><summary>{row}</summary>{children}</details></li>')
        else:
            items.append(f'<li><div class="toc-row">{row}</div></li>')
    if not items:
        return ""
    return '<ul class="toc-list">' + "".join(items) + "</ul>"


def flatten_toc_options(
    nodes: list[dict],
    index_path: tuple[int, ...] = (),
    title_path: tuple[str, ...] = (),
) -> list[tuple[str, str, dict]]:
    options: list[tuple[str, str, dict]] = []
    for position, node in enumerate(nodes):
        path = index_path + (position,)
        titles = title_path + (str(node["title"]),)
        start = int(node["start_page"])
        end = int(node["end_page"])
        page_label = f"p. {start}" if start == end else f"pp. {start}–{end}"
        options.append(("/".join(map(str, path)), " › ".join(titles) + f" · {page_label}", node))
        options.extend(flatten_toc_options(node.get("children", []), path, titles))
    return options


def collect_section_pages(node: dict, selected_pages: set[int] | None = None) -> set[int]:
    selected_pages = set() if selected_pages is None else selected_pages
    start = max(1, int(node.get("start_page", 1)))
    end = min(page_count, int(node.get("end_page", page_count)))
    selected_pages.update(range(start, end + 1))
    for child in node.get("children", []):
        collect_section_pages(child, selected_pages)
    return selected_pages


def titles_by_page(nodes: list[dict]) -> dict[int, list[str]]:
    titles: dict[int, list[str]] = {}
    def visit(items: list[dict], ancestors: tuple[str, ...] = ()) -> None:
        for node in items:
            path = ancestors + (str(node["title"]),)
            for number in range(max(1, int(node["start_page"])), min(page_count, int(node["end_page"])) + 1):
                titles.setdefault(number, []).extend(path)
            visit(node.get("children", []), path)
    visit(nodes)
    return titles


def find_title_matches(nodes: list[dict], query: str, title_path: tuple[str, ...] = ()) -> list[dict]:
    matches: list[dict] = []
    query_folded = query.casefold()
    for node in nodes:
        titles = title_path + (str(node["title"]),)
        if query_folded in str(node["title"]).casefold():
            matches.append({
                "path": " › ".join(titles),
                "start_page": int(node["start_page"]),
                "end_page": int(node["end_page"]),
            })
        matches.extend(find_title_matches(node.get("children", []), query, titles))
    return matches


def get_document_toc(pdf_bytes: bytes) -> list[dict]:
    """Prefer original upload bookmarks, which survive page splitting in session state."""
    page_number_by_id = {str(page["page_id"]): number for number, page in enumerate(pages, start=1)}
    saved_bookmarks = st.session_state.get("pdf_bookmarks", [])
    rows = []
    for bookmark in saved_bookmarks:
        page_number = page_number_by_id.get(str(bookmark.get("page_id", "")))
        title = str(bookmark.get("title", "")).strip()
        if page_number is None or not title:
            continue
        rows.append({
            "title": title,
            "level": max(1, int(bookmark.get("level", 1))),
            "start_page": page_number,
            "end_page": page_number,
            "keywords": "",
        })
    return rows or extract_pdf_bookmarks(pdf_bytes)


st.subheader("1. Extract text")
if st.button("Extract Text", type="primary", use_container_width=True):
    try:
        with st.spinner("Extracting text and layout from PDF pages..."):
            pdf_bytes = merge_pdf_pages(pages)
            extracted = extract_pdf_document(pdf_bytes)
            extracted["source_toc"] = get_document_toc(pdf_bytes)
        st.session_state["page_index_extraction"] = extracted
        st.session_state["page_index_page_ids"] = page_ids
        st.session_state.pop("page_index_created", None)
        st.session_state.pop("page_index_source_page_ids", None)
        st.session_state.pop("page_index_search_results", None)
        st.success(f"Extracted text from {len(extracted.get('pages', []))} pages.")
        st.rerun()
    except Exception as exc:
        st.error(f"Text extraction failed: {exc}")

extraction = st.session_state.get("page_index_extraction")
extraction_is_current = extraction is not None and st.session_state.get("page_index_page_ids") == page_ids
if extraction:
    extracted_pages = extraction.get("pages", [])
    source_toc = extraction.get("source_toc", [])
    text_block_count = sum(len(page.get("blocks", [])) for page in extracted_pages)
    st.caption(f"Ready · {len(extracted_pages)} pages · {text_block_count} text lines")
    if source_toc:
        st.success(f"Detected an existing PDF table of contents with {len(source_toc)} entries.")
        if st.button("Use detected PDF table of contents", disabled=not extraction_is_current):
            st.session_state["page_index_toc_rows"] = source_toc
            st.session_state.pop("page_index_saved_toc", None)
            st.session_state.pop("page_index_search_results", None)
            st.session_state["page_index_created"] = True
            st.session_state["page_index_source_page_ids"] = page_ids
            st.rerun()
    else:
        st.info("No embedded PDF table of contents was detected. Auto Index can build one from headings.")
    with st.expander("Preview extracted text"):
        preview_pages = extracted_pages[:3]
        for page in preview_pages:
            text = "\n".join(block.get("text", "") for block in page.get("blocks", []))
            st.markdown(f"**Page {page['number']}**")
            st.text(text[:3000] or "No selectable text found on this page.")
        if len(extracted_pages) > 3:
            st.caption("Showing the first three pages.")

st.subheader("2. Create index")
manual_col, auto_col = st.columns(2)
with manual_col:
    st.caption("Start with a blank table of contents and add sections yourself.")
    if st.button("Create Index Manually", use_container_width=True):
        st.session_state["page_index_toc_rows"] = []
        st.session_state.pop("page_index_saved_toc", None)
        st.session_state["page_index_created"] = True
        st.session_state["page_index_source_page_ids"] = page_ids
        st.session_state.pop("page_index_search_results", None)
        st.success("Blank index created. Add sections below.")

with auto_col:
    st.caption("Use extracted text to suggest section titles and page ranges.")
    if st.button("Auto Index the PDF", disabled=not extraction_is_current, use_container_width=True):
        suggested_rows = flatten_nodes(extraction.get("toc", []))
        st.session_state["page_index_toc_rows"] = suggested_rows
        st.session_state.pop("page_index_saved_toc", None)
        st.session_state["page_index_created"] = True
        st.session_state["page_index_source_page_ids"] = page_ids
        st.session_state.pop("page_index_search_results", None)
        if suggested_rows:
            st.success(f"Auto index created with {len(suggested_rows)} suggested sections. Review or edit them below.")
        else:
            st.info("Text extraction is ready, but no headings were detected. Add sections manually below.")

if extraction is not None and not extraction_is_current:
    st.warning("Pages have changed since text extraction. Extract text again before creating an index.")

index_is_current = st.session_state.get("page_index_created") and st.session_state.get("page_index_source_page_ids") == page_ids
if st.session_state.get("page_index_created") and not index_is_current:
    st.warning("The page set or order changed since this index was created. Create a new index to continue.")

toc_tree: list[dict] = []
if index_is_current:
    st.subheader("3. Add and edit sections")
    with st.form("add_index_section", clear_on_submit=True):
        title_col, level_col, start_col, end_col = st.columns([4, 1, 1, 1])
        title = title_col.text_input("Section title")
        level = level_col.number_input("Level", min_value=1, max_value=6, value=1)
        start_page = start_col.number_input("Start page", min_value=1, max_value=page_count, value=1)
        end_page = end_col.number_input("End page", min_value=1, max_value=page_count, value=page_count)
        keywords = st.text_input("Keywords (optional, comma-separated)")
        add_section = st.form_submit_button("Add section")
        if add_section:
            if not title.strip():
                st.error("Enter a section title.")
            elif end_page < start_page:
                st.error("End page must be greater than or equal to start page.")
            else:
                rows = st.session_state["page_index_toc_rows"]
                new_row = {
                    "title": title.strip(), "level": int(level), "start_page": int(start_page),
                    "end_page": int(end_page), "keywords": keywords,
                }
                insert_at = next(
                    (i for i, row in enumerate(rows) if int(row["start_page"]) > int(start_page)),
                    len(rows),
                )
                rows.insert(insert_at, new_row)
                st.session_state.pop("page_index_saved_toc", None)
                st.session_state.pop("page_index_search_results", None)
                st.rerun()

    st.subheader("Table of contents")
    rows = st.session_state.get("page_index_toc_rows", [])
    try:
        toc_tree = make_toc_tree(rows)
        if toc_tree:
            toc_html = render_toc(toc_tree)
            st.html(
                "<style>"
                ".pdf-index{--toc-line:rgba(128,128,128,.22);--toc-surface:rgba(128,128,128,.07);"
                "--toc-hover:rgba(128,128,128,.14);font-family:inherit;}"
                ".pdf-index .toc-list{list-style:none;padding:0;margin:0;}"
                ".pdf-index .toc-list .toc-list{margin:.15rem 0 .35rem .85rem;padding-left:.8rem;"
                "border-left:1px solid var(--toc-line);}"
                ".pdf-index li{list-style:none;margin:.25rem 0;}"
                ".pdf-index details,.pdf-index .toc-row{border:1px solid var(--toc-line);"
                "border-radius:.65rem;background:var(--toc-surface);overflow:hidden;}"
                ".pdf-index summary{display:flex;align-items:center;gap:.8rem;padding:.75rem .9rem;"
                "cursor:pointer;list-style:none;transition:background .15s ease;}"
                ".pdf-index summary::-webkit-details-marker{display:none;}"
                ".pdf-index summary::marker{content:'';}"
                ".pdf-index summary:hover,.pdf-index .toc-row:hover{background:var(--toc-hover);}"
                ".pdf-index summary::after{content:'⌄';margin-left:0;width:1.5rem;flex:none;"
                "text-align:right;font-size:1.15rem;line-height:1;color:inherit;opacity:.7;"
                "transition:transform .15s ease;}"
                ".pdf-index details[open]>summary::after{transform:rotate(180deg);}"
                ".pdf-index .toc-row::after{content:'';width:1.5rem;flex:none;}"
                ".pdf-index .toc-row{display:flex;align-items:center;gap:.8rem;padding:.7rem .9rem;}"
                ".pdf-index .toc-title{font-weight:550;line-height:1.4;}"
                ".pdf-index .toc-pages{margin-left:auto;white-space:nowrap;color:inherit;opacity:.68;"
                "font-size:.88rem;}"
                ".pdf-index details[open]>summary .toc-title{font-weight:650;}"
                "</style>"
                f'<div class="pdf-index">{toc_html}</div>'
            )
        else:
            st.info("No sections yet. Add a section using the form above.")

        index_document = {
            "id": st.session_state.setdefault("page_index_document_id", str(uuid.uuid4())),
            "page_count": page_count,
            "pages": extraction.get("pages", []) if extraction else [],
            "toc": toc_tree,
        }
        validate_index(index_document)
        if st.button("Save TOC for final PDF", disabled=not toc_tree):
            st.session_state["page_index_saved_toc"] = {
                "page_ids": page_ids,
                "toc": json.loads(json.dumps(toc_tree, ensure_ascii=False)),
            }
            st.success("TOC saved. It can now be added as PDF bookmarks in the Export page.")
        saved_toc = st.session_state.get("page_index_saved_toc")
        if saved_toc and tuple(saved_toc.get("page_ids", ())) == page_ids:
            st.caption("A TOC for this page set is saved for PDF export.")
        st.download_button(
            "Download PDF index JSON",
            data=json.dumps(index_document, ensure_ascii=False, indent=2),
            file_name="pdf_index.json",
            mime="application/json",
        )
    except (TypeError, ValueError) as exc:
        st.warning(f"Check the section levels and page ranges: {exc}")

if index_is_current or extraction_is_current:
    st.subheader("4. Search")
    search_scope = st.radio(
        "Search scope",
        ["Index only", "Selected sections", "Full search"],
        horizontal=True,
        key="page_index_search_scope",
    )
    section_options = flatten_toc_options(toc_tree) if index_is_current else []
    page_title_map = titles_by_page(toc_tree) if index_is_current else {}
    section_labels = {key: label for key, label, _ in section_options}
    section_nodes = {key: node for key, _, node in section_options}
    selected_sections: list[str] = []
    if search_scope == "Selected sections":
        st.caption("Selecting a section includes all of its subsections.")
        selected_sections = st.multiselect(
            "Sections to search",
            options=list(section_labels),
            format_func=lambda key: section_labels.get(key, key),
            key="page_index_search_sections",
        )

    search_query = st.text_input("Search text", key="page_index_search_query")
    required_keywords: list[str] = []
    result_limit = 10
    if search_scope != "Index only":
        required_keyword_text = st.text_input(
            "Required keywords (comma-separated)",
            help="Every listed word or phrase must appear on a result page.",
            key="page_index_search_required_keywords",
        )
        required_keywords = [
            keyword.strip() for keyword in required_keyword_text.split(",") if keyword.strip()
        ]
        result_limit = st.number_input(
            "Maximum result pages", min_value=1, max_value=20, value=10, step=1,
            key="page_index_search_result_limit",
        )
        st.caption("Text results are ranked with BM25 and spelling or phrase similarity.")
    if st.button("Search", type="primary", use_container_width=True):
        st.session_state.pop("page_index_search_results", None)
        query = search_query.strip()
        if not query:
            st.warning("Enter text to search for.")
        elif search_scope == "Index only":
            if not index_is_current:
                st.warning("Create a current index before searching its titles.")
            else:
                st.session_state["page_index_search_results"] = {
                    "scope": search_scope,
                    "query": query,
                    "matches": find_title_matches(toc_tree, query),
                }
        elif search_scope == "Selected sections":
            if not index_is_current:
                st.warning("Create a current index before choosing sections.")
            elif not extraction_is_current:
                st.warning("Extract text from the current pages before searching sections.")
            elif not selected_sections:
                st.warning("Select at least one section to search.")
            else:
                included_pages: set[int] = set()
                for section_key in selected_sections:
                    collect_section_pages(section_nodes[section_key], included_pages)
                scoped_pages = [
                    page for page in extraction.get("pages", [])
                    if int(page.get("number", 0)) in included_pages
                ]
                st.session_state["page_index_search_results"] = {
                    "scope": search_scope,
                    "query": query,
                    "matches": rank_text_pages(
                        scoped_pages, query, required_keywords, int(result_limit), page_title_map
                    ),
                }
        elif not extraction_is_current:
            st.warning("Extract text from the current pages before running a full search.")
        else:
            st.session_state["page_index_search_results"] = {
                "scope": search_scope,
                "query": query,
                "matches": rank_text_pages(
                    extraction.get("pages", []), query, required_keywords, int(result_limit), page_title_map
                ),
            }

    search_results = st.session_state.get("page_index_search_results")
    if search_results:
        matches = search_results["matches"]
        st.markdown(f"**{search_results['scope']} results for:** {search_results['query']}")
        if not matches:
            st.info("No matches found.")
        elif search_results["scope"] == "Index only":
            st.caption(f"{len(matches)} matching titles")
            for match in matches:
                st.write(match["path"])
                start = int(match["start_page"])
                end = int(match["end_page"])
                st.caption(f"p. {start}" if start == end else f"pp. {start}–{end}")
        else:
            st.caption(f"Showing the top {len(matches)} relevance-ranked pages")
            for match in matches:
                page_number = int(match["page_number"])
                if not 1 <= page_number <= len(pages):
                    continue
                source_page = pages[page_number - 1]
                page = next(
                    (item for item in extracted_pages if int(item.get("number", 0)) == page_number),
                    None,
                )
                query_terms = [term.casefold() for term in search_results["query"].split()]
                snippets = [
                    str(block.get("text", "")).strip()
                    for block in (page or {}).get("blocks", [])
                    if any(term in str(block.get("text", "")).casefold() for term in query_terms)
                ]
                with st.expander(f"Page {page_number} · relevance {match['score']:.3f}", expanded=True):
                    st.caption(
                        f"BM25 {match['bm25_score']:.3f} · "
                        f"similarity {match['similarity_score']:.3f} · "
                        f"title {match['title_score']:.3f} · "
                        f"closest text: {match['matched_text']}"
                    )
                    preview_col, text_col = st.columns([1, 1])
                    with preview_col:
                        try:
                            st.image(
                                render_search_page(source_page["pdf_bytes"]),
                                caption=f"PDF page {page_number}",
                                use_container_width=True,
                            )
                        except Exception as exc:
                            st.warning(f"Could not render this PDF page: {exc}")
                    with text_col:
                        st.markdown("**Matching text**")
                        for snippet in (snippets or [match["matched_text"]])[:20]:
                            st.text(snippet[:1000])
else:
    st.info("Extract the PDF text or create an index to enable search.")
