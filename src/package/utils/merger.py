from io import BytesIO
from pypdf import PdfReader, PdfWriter

from .pdfpage_Class import PDFPage

def merge_pdf_pages(pages:list[PDFPage]):
    """
    pages: list of dicts with key 'pdf_bytes'
    returns: bytes (merged PDF)
    """
    merger = PdfWriter()

    for page in pages:
        merger.append(BytesIO(page['pdf_bytes']))

    output = BytesIO()
    merger.write(output)
    merger.close()

    output.seek(0)
    return output.read()


def add_toc_bookmarks(
    pdf_bytes: bytes,
    toc: list[dict],
    source_page_ids: list[str] | tuple[str, ...],
    selected_page_ids: list[str] | tuple[str, ...],
) -> bytes:
    """Add saved TOC entries as PDF bookmarks, remapping selected pages."""
    source_positions = {page_id: index for index, page_id in enumerate(source_page_ids)}
    selected_positions = {
        source_positions[page_id]: output_index
        for output_index, page_id in enumerate(selected_page_ids)
        if page_id in source_positions
    }
    if not toc or not selected_positions:
        return pdf_bytes

    reader = PdfReader(BytesIO(pdf_bytes))
    writer = PdfWriter()
    writer.append(reader)

    def add_nodes(nodes: list[dict], parent_ref=None) -> None:
        for node in nodes:
            start = int(node.get("start_page", 1)) - 1
            end = int(node.get("end_page", start + 1)) - 1
            candidates = [position for position in selected_positions if start <= position <= end]
            if start in selected_positions:
                output_page = selected_positions[start]
            elif candidates:
                output_page = selected_positions[min(candidates)]
            else:
                output_page = None

            next_parent = parent_ref
            if output_page is not None:
                next_parent = writer.add_outline_item(
                    str(node.get("title", "Section")), output_page, parent=parent_ref
                )
            add_nodes(node.get("children", []), next_parent)

    add_nodes(toc)
    output = BytesIO()
    writer.write(output)
    writer.close()
    return output.getvalue()
