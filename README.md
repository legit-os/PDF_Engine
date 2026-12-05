# A PDF Engine that allows you to do almost everything with pdfs.

### List of things that you can do with this project:
1. Upload Images, PDFs, PPTs as many as you want and convert or merge them to a single pdf.
2. Reorder, Rotate or Compress any page in the pdf.
3. Extract text from pdf pages if possible without ocr.
4. Use models like PaddleOCR, GLM-OCR and Deepseek-OCR with ollama to convert images or handwritten PDFs to Searchable PDFs.
5. You can split the pdf pages that are in "two page view" to "one page view".
6. Download the PDF file (and optionally compress it to whatever size it is possible to compress).
7. Build a searchable page index from PDF text/layout and create or import a table of contents.

## Requirements: 
1. Ensure [UV](https://github.com/astral-sh/uv) is installed on your PC
2. Ensure you have docker engine since it is required by PaddleOCR
3. Poppler
   
   For Windows:
   ```PowerShell
   winget install -e --id oschwartz10612.Poppler
   ```
   For Linux:
   ```bash
   sudo apt-get update
   sudo apt-get install poppler-utils
   ```

The PDF index core is written in Rust and built with Maturin and PDFium. The **Index** page can extract text/layout from the working PDF, suggest a TOC, import uploaded PDF bookmarks, edit entries, and search extracted page text. GitHub Actions builds the native extension for Windows, Linux, Apple Silicon macOS, and Intel macOS, then commits those binaries into `src/package/_native` on `main`. At runtime, Python selects the binary for the current OS and CPU. Users do not need Rust installed.

Every push to `main` and every pull request builds the extension for the supported platforms. After a push to `main`, the workflow automatically commits the generated binaries. Wait for that bot commit to appear before installing the latest source.

## How to Use

3. Install the app with UV (Python 3.14):

   ```bash
   uv tool install --python 3.14 git+https://github.com/legit-os/PDF_Engine.git -U
   ```

   Then run:
   ```bash
   pdfui
   ```

The first main-branch push also needs GitHub Actions permission to write generated native files back to the repository. In **Settings → Actions → General → Workflow permissions**, allow read and write permissions for `GITHUB_TOKEN`. If main is protected, allow this workflow to push the generated commit or merge the generated `_native` files manually.

4. Manually: (it may have problems)
   ### First Clone the repo:

    ```bash
    git clone https://github.com/legit-os/PDF_Engine.git
    cd PDF_Engine
    uv sync
    ```
    ---
    For Windows :

    Run this script in terminal and clone it

    ```bash
    setx PATH "%cd%\scripts;%PATH%"
    ```
    Now reopen the terminal and run: 
    ```bash
    pdfui
    ```

    ---
    For Linux :

    ```bash
    echo 'export PATH="$PWD/scripts:$PATH"' >> ~/.bashrc
    source ~/.bashrc
    ```
    Open new terminal and run:
    ```bash
    pdfui
    ```
    
