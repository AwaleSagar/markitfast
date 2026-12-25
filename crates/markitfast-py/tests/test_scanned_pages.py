"""Scanned-page warnings and opt-in OCR (markitfast extensions to MarkItDown)."""

import io
import shutil
import subprocess
import sys
import warnings
import zipfile
from pathlib import Path

import pytest

import markitfast
from markitfast import DocumentConverterResult, MarkItDown, ScannedPageWarning
from markitfast._native import HAS_BUILTIN_OCR

FIXTURES = Path(__file__).resolve().parents[3] / "tests" / "fixtures"
SCANNED = FIXTURES / "pdf" / "sample_scanned_image.pdf"
PROSE = FIXTURES / "pdf" / "sample_prose.pdf"
MESSAGE = "page 1: no text layer (scanned or image-only page); enable OCR to extract its text"
HAVE_TESSERACT = shutil.which("tesseract") is not None


def convert_recording(md, source, **kwargs):
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        result = md.convert(source, **kwargs)
    return result, [w for w in caught if issubclass(w.category, ScannedPageWarning)]


def test_defaults_are_unchanged_and_silent():
    result, caught = convert_recording(MarkItDown(), str(SCANNED))
    assert result.markdown == ""
    assert result.warnings == []
    assert caught == []


def test_opt_in_warning_uses_warnings_module_and_result_attribute():
    result, caught = convert_recording(MarkItDown(warn_on_scanned_pages=True), str(SCANNED))
    assert result.markdown == ""
    assert result.warnings == [MESSAGE]
    assert [str(w.message) for w in caught] == [MESSAGE]


def test_per_call_keyword_overrides_constructor():
    # pdf_backend="rust" keeps per-call opt-in valid when pdfminer is installed.
    md = MarkItDown(pdf_backend="rust")
    result, caught = convert_recording(md, str(SCANNED), warn_on_scanned_pages=True)
    assert result.warnings == [MESSAGE] and len(caught) == 1
    md = MarkItDown(warn_on_scanned_pages=True)
    result, caught = convert_recording(md, str(SCANNED), warn_on_scanned_pages=False)
    assert result.warnings == [] and caught == []


def test_warning_from_streams_and_the_python_dispatch_path():
    data = SCANNED.read_bytes()
    md = MarkItDown(warn_on_scanned_pages=True)
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        result = md.convert_stream(io.BytesIO(data))
    assert result.warnings == [MESSAGE] and len(caught) == 1

    # An llm_client sends conversions through the Python converter loop.
    md = MarkItDown(warn_on_scanned_pages=True, llm_client=object(), llm_model="m")
    result, caught = convert_recording(md, str(SCANNED))
    assert result.markdown == ""
    assert result.warnings == [MESSAGE] and len(caught) == 1


def test_text_pdfs_never_warn():
    result, caught = convert_recording(MarkItDown(warn_on_scanned_pages=True), str(PROSE))
    assert "MarkItFast Technical Whitepaper" in result.markdown
    assert result.warnings == [] and caught == []


def test_zip_members_warn_with_their_name(tmp_path):
    archive = tmp_path / "scans.zip"
    with zipfile.ZipFile(archive, "w") as zf:
        zf.writestr("inner/page.pdf", SCANNED.read_bytes())
    result, caught = convert_recording(MarkItDown(warn_on_scanned_pages=True), str(archive))
    assert result.warnings == [f"inner/page.pdf: {MESSAGE}"]
    assert [str(w.message) for w in caught] == result.warnings


def test_strict_mode_with_a_warnings_filter():
    md = MarkItDown(warn_on_scanned_pages=True)
    with warnings.catch_warnings():
        warnings.simplefilter("error", ScannedPageWarning)
        with pytest.raises(ScannedPageWarning, match="page 1: no text layer"):
            md.convert(str(SCANNED))


def test_result_warnings_default_to_an_empty_list():
    assert DocumentConverterResult("x").warnings == []
    assert DocumentConverterResult("x", warnings=["w"]).warnings == ["w"]
    assert "ScannedPageWarning" not in markitfast.__all__  # upstream __all__ is kept
    assert issubclass(ScannedPageWarning, UserWarning)


def test_ocr_option_is_validated():
    for bad in ("llm", "paddle", True):
        with pytest.raises(ValueError, match="ocr must be None, 'tesseract' or 'builtin'"):
            MarkItDown(ocr=bad)
    with pytest.raises(ValueError, match="pdf_backend"):
        MarkItDown(ocr="tesseract", pdf_backend="python")
    with pytest.raises(ValueError, match="ocr must be"):
        MarkItDown().convert(str(SCANNED), ocr="llm")


def test_malformed_pdf_with_ocr_requested_fails_cleanly():
    with pytest.raises(Exception) as info:
        MarkItDown(ocr="tesseract", warn_on_scanned_pages=True).convert_stream(
            io.BytesIO(b"%PDF-1.4\nnot really a pdf"), file_extension=".pdf"
        )
    assert not isinstance(info.value, ScannedPageWarning)


@pytest.mark.skipif(not HAVE_TESSERACT, reason="tesseract is not on PATH")
def test_tesseract_reads_the_scanned_fixture():
    result, caught = convert_recording(
        MarkItDown(ocr="tesseract", ocr_language="en", warn_on_scanned_pages=True),
        str(SCANNED),
    )
    assert result.markdown == "SCANNED PAGE NO TEXT LAYER"
    assert result.warnings == [] and caught == []


def test_missing_tesseract_is_reported(monkeypatch):
    monkeypatch.setenv("PATH", "")
    with pytest.raises(Exception, match="tesseract"):
        MarkItDown(ocr="tesseract").convert(str(SCANNED))


needs_builtin = pytest.mark.skipif(not HAS_BUILTIN_OCR, reason="built without ocr-builtin")


@needs_builtin
def test_builtin_reads_the_scanned_fixture_without_any_program(monkeypatch):
    monkeypatch.setenv("PATH", "")
    result, caught = convert_recording(
        MarkItDown(ocr="builtin", ocr_language="en", warn_on_scanned_pages=True), str(SCANNED)
    )
    assert result.markdown == "SCANNED PAGE NO TEXT LAYER"
    assert result.warnings == [] and caught == []


@needs_builtin
def test_builtin_names_tesseract_for_other_scripts():
    with pytest.raises(Exception, match="ocr=tesseract"):
        MarkItDown(ocr="builtin", ocr_language="ja").convert(str(SCANNED))


@pytest.mark.skipif(HAS_BUILTIN_OCR, reason="built with ocr-builtin")
def test_builtin_needs_its_feature():
    with pytest.raises(ValueError, match="ocr-builtin"):
        MarkItDown(ocr="builtin")


@needs_builtin
def test_python_cli_builtin_ocr():
    result = run_cli("--ocr=builtin", str(SCANNED))
    assert (result.returncode, result.stdout) == (0, "SCANNED PAGE NO TEXT LAYER\n"), result.stderr


def run_cli(*args):
    return subprocess.run(
        [sys.executable, "-m", "markitfast", *args],
        capture_output=True,
        text=True,
        check=False,
    )


def test_python_cli_flags():
    quiet = run_cli(str(SCANNED))
    assert (quiet.returncode, quiet.stdout, quiet.stderr) == (0, "\n", "")

    warned = run_cli("--warn-scanned-pages", str(SCANNED))
    assert warned.returncode == 0 and warned.stdout == "\n"
    assert warned.stderr == f"markitfast: warning: {MESSAGE}\n"

    failed = run_cli("--fail-on-scanned-pages", str(SCANNED))
    assert failed.returncode == 1 and failed.stdout == ""
    assert failed.stderr.endswith("(--fail-on-scanned-pages)\n")

    llm = run_cli("--ocr", "llm", str(SCANNED))
    assert llm.returncode == 1 and "not available in the Python package" in llm.stdout


@pytest.mark.skipif(not HAVE_TESSERACT, reason="tesseract is not on PATH")
def test_python_cli_ocr_keeps_the_filename():
    result = run_cli("--ocr", str(SCANNED))
    assert result.returncode == 0, result.stderr
    assert result.stdout == "SCANNED PAGE NO TEXT LAYER\n"


def test_scanned_page_options_select_the_rust_pdf_backend(monkeypatch):
    """With the Python PDF libraries installed, opting in must not be silently ignored."""
    import markitfast._markitdown as module

    monkeypatch.setattr(module, "available", lambda *names: True)
    assert MarkItDown()._native_pdf is False
    for kwargs in ({"warn_on_scanned_pages": True}, {"ocr": "tesseract"}):
        assert MarkItDown(**kwargs)._native_pdf is True
        with pytest.raises(ValueError, match="pdf_backend"):
            MarkItDown(pdf_backend="python", **kwargs)
        with pytest.raises(ValueError, match="Rust PDF backend"):
            MarkItDown().convert(str(SCANNED), **kwargs)
    result, caught = convert_recording(MarkItDown(warn_on_scanned_pages=True), str(SCANNED))
    assert result.warnings == [MESSAGE]
    assert len(caught) == 1
