# The dispatch loop, registry and URI handling are adapted from Microsoft MarkItDown
# v0.1.10 (https://github.com/microsoft/markitdown), MIT License,
# Copyright (c) Microsoft Corporation. Format detection and every built-in
# conversion run in Rust; this module keeps MarkItDown's public behavior.
"""``MarkItDown``: the drop-in entry point."""

import codecs
import io
import os
import re
import shutil
import sys
import traceback
from dataclasses import dataclass
from email.message import Message
from email.utils import collapse_rfc2231_value
from importlib.metadata import entry_points
from pathlib import Path
from typing import Any, BinaryIO, Dict, Iterable, List, Optional, Union
from urllib.parse import urlparse
from warnings import warn

from . import _http, _native
from ._archive import ArchiveLimits, archive_context, inside_archive
from ._base_converter import DocumentConverter, DocumentConverterResult
from ._exceptions import (
    MissingDependencyException,
    FailedConversionAttempt,
    FileConversionException,
    ResourceLimitExceeded,
    ScannedPageWarning,
    UnsupportedFormatException,
)
from ._pdf_limits import PdfInputGuard, PdfLimits, pdf_context
from ._stream_info import StreamInfo
from ._uri_utils import file_uri_to_path, iter_data_uri
from .converters._native_converter import available
from .converters import (
    AudioConverter,
    BingSerpConverter,
    ContentUnderstandingConverter,
    CsvConverter,
    DocumentIntelligenceConverter,
    DocxConverter,
    EpubConverter,
    HtmlConverter,
    ImageConverter,
    IpynbConverter,
    OutlookMsgConverter,
    PdfConverter,
    PlainTextConverter,
    PptxConverter,
    RssConverter,
    WikipediaConverter,
    XlsConverter,
    XlsxConverter,
    YouTubeConverter,
    ZipConverter,
)

# Lower priority values are tried first.
PRIORITY_SPECIFIC_FILE_FORMAT = (
    0.0  # e.g., .docx, .pdf, .xlsx, Or specific pages, e.g., wikipedia
)
PRIORITY_GENERIC_FILE_FORMAT = (
    10.0  # Near catch-all converters for mimetypes like text/*, etc.
)

# Options the Rust session understands directly.
_NATIVE_KWARGS = {
    "keep_data_uris",
    "style_map",
    "llm_prompt",
    "strict",
    "file_extension",
    "url",
    "archive_limits",
    "pdf_limits",
    "warn_on_scanned_pages",
    "ocr",
    "ocr_language",
}

#: OCR backends accepted by ``MarkItDown(ocr=...)``.
_OCR_BACKENDS = (None, "tesseract", "builtin")


def _check_ocr(ocr: Any) -> Optional[str]:
    if ocr not in _OCR_BACKENDS:
        raise ValueError(f"ocr must be None, 'tesseract' or 'builtin', not {ocr!r}")
    if ocr == "builtin" and not _native.HAS_BUILTIN_OCR:
        raise ValueError(
            "ocr='builtin' is not available: this markitfast extension was built "
            "without the 'ocr-builtin' feature; use ocr='tesseract' or install a "
            "build with built-in OCR"
        )
    return ocr


def _buffer_input(buffer: io.BytesIO, chunks: Iterable[bytes], guard: PdfInputGuard) -> None:
    """Apply both the general input cap and PDF limits before retaining each chunk."""
    for chunk in chunks:
        if buffer.tell() + len(chunk) > _native.MAX_INPUT_BYTES:
            raise ResourceLimitExceeded(
                f"input is larger than the {_native.MAX_INPUT_BYTES}-byte limit"
            )
        guard.add(chunk)
        buffer.write(chunk)
    buffer.seek(0)


def _get_content_disposition_filename(content_disposition: str) -> Optional[str]:
    message = Message()
    message["content-disposition"] = content_disposition

    fallback_filename: Optional[str] = None
    extended_filename: Optional[str] = None
    for key, value in (
        message.get_params(header="content-disposition", unquote=True) or []
    ):
        if key != "filename":
            continue
        if isinstance(value, tuple):
            extended_filename = collapse_rfc2231_value(value)
        elif fallback_filename is None:
            fallback_filename = value

    return extended_filename or fallback_filename


def _read_charset_sample(file_stream: BinaryIO) -> bytes:
    """Read a 64 KiB sample, completing a trailing split UTF-8 character."""
    sample = file_stream.read(65536)
    if len(sample) < 65536:
        return sample

    decoder = codecs.getincrementaldecoder("utf-8")(errors="strict")
    try:
        decoder.decode(sample, final=False)
        if not decoder.getstate()[0]:
            return sample

        suffix = b""
        for _ in range(3):
            chunk = file_stream.read(1)
            if not chunk:
                break
            suffix += chunk
            decoder.decode(chunk, final=False)
            if not decoder.getstate()[0]:
                return sample + suffix
    except UnicodeDecodeError:
        # Leave invalid UTF-8 unchanged for the charset detection that follows.
        pass

    return sample


_plugins: Union[None, List[Any]] = None  # If None, plugins have not been loaded yet.


def _load_plugins() -> Union[None, List[Any]]:
    """Lazy load plugins, exiting early if already loaded."""
    global _plugins

    # Skip if we've already loaded plugins
    if _plugins is not None:
        return _plugins

    # Load plugins
    _plugins = []
    for entry_point in entry_points(group="markitdown.plugin"):
        try:
            _plugins.append(entry_point.load())
        except Exception:
            tb = traceback.format_exc()
            warn(f"Plugin '{entry_point.name}' failed to load ... skipping:\n{tb}")

    return _plugins


@dataclass(kw_only=True, frozen=True)
class ConverterRegistration:
    """A registration of a converter with its priority and other metadata."""

    converter: DocumentConverter
    priority: float


class MarkItDown:
    """An extremely simple text-based document reader, suitable for LLM use.
    This reader will convert common file-types or webpages to Markdown."""

    def __init__(
        self,
        *,
        enable_builtins: Union[None, bool] = None,
        enable_plugins: Union[None, bool] = None,
        archive_limits: Optional[ArchiveLimits] = None,
        pdf_limits: Optional[PdfLimits] = None,
        ocr: Optional[str] = None,
        ocr_language: Optional[str] = None,
        warn_on_scanned_pages: bool = False,
        **kwargs,
    ):
        """Create a converter. Arguments beyond upstream MarkItDown's:

        - ``ocr``: ``"tesseract"`` runs the ``tesseract`` program on scanned PDF
          pages (it must be installed). ``"builtin"`` uses the pure-Rust engine
          compiled into the extension (only in builds with the ``ocr-builtin``
          feature; otherwise a ``ValueError``). ``None`` (default) never runs OCR.
        - ``ocr_language``: Tesseract code (``"eng"``, ``"deu+eng"``) or BCP-47
          tag (``"en"``) for OCR.
        - ``warn_on_scanned_pages``: report PDF pages that have no text layer
          and were not recovered by OCR, with ``warnings.warn``
          (:class:`ScannedPageWarning`) and ``result.warnings``.
        """
        self._native_pdf = True
        self._ocr = _check_ocr(ocr)
        self._ocr_language = ocr_language
        self._warn_on_scanned_pages = bool(warn_on_scanned_pages)
        self._builtins_enabled = False
        self._plugins_enabled = False
        if archive_limits is not None and not isinstance(archive_limits, ArchiveLimits):
            raise TypeError("archive_limits must be an ArchiveLimits instance")
        self._archive_limits = (
            archive_limits if archive_limits is not None else ArchiveLimits()
        )
        if pdf_limits is not None and not isinstance(pdf_limits, PdfLimits):
            raise TypeError("pdf_limits must be a PdfLimits instance")
        self._pdf_limits = pdf_limits if pdf_limits is not None else PdfLimits()

        requests_session = kwargs.get("requests_session")
        if requests_session is None:
            self._requests_session = _http.new_session()
            # Signal that we prefer markdown over HTML, etc. if the server supports it.
            self._requests_session.headers.update(
                {
                    "Accept": "text/markdown, text/html;q=0.9, text/plain;q=0.8, */*;q=0.1"
                }
            )
        else:
            self._requests_session = requests_session

        self._llm_client: Any = None
        self._llm_model: Union[str, None] = None
        self._llm_prompt: Union[str, None] = None
        self._exiftool_path: Union[str, None] = None
        self._style_map: Union[str, None] = None

        # Register the converters
        self._converters: List[ConverterRegistration] = []
        # The registrations made by enable_builtins, while nothing else is registered.
        self._pristine: Optional[List[ConverterRegistration]] = None

        if (
            enable_builtins is None or enable_builtins
        ):  # Default to True when not specified
            self.enable_builtins(**kwargs)

        if enable_plugins:
            self.enable_plugins(**kwargs)

    def enable_builtins(self, **kwargs) -> None:
        """
        Enable and register built-in converters.
        Built-in converters are enabled by default.
        This method should only be called once, if built-ins were initially disabled.
        """
        if not self._builtins_enabled:
            self._llm_client = kwargs.get("llm_client")
            self._llm_model = kwargs.get("llm_model")
            self._llm_prompt = kwargs.get("llm_prompt")
            self._exiftool_path = kwargs.get("exiftool_path")
            self._style_map = kwargs.get("style_map")

            if self._exiftool_path is None:
                self._exiftool_path = os.getenv("EXIFTOOL_PATH")

            # Still none? Check well-known paths
            if self._exiftool_path is None:
                candidate = shutil.which("exiftool")
                if candidate:
                    candidate = os.path.abspath(candidate)
                    # normcase: Windows directories match in any letter case
                    candidate_dir = os.path.normcase(os.path.dirname(candidate))
                    if any(
                        os.path.normcase(d) == candidate_dir
                        for d in [
                            "/usr/bin",
                            "/usr/local/bin",
                            "/opt",
                            "/opt/bin",
                            "/opt/local/bin",
                            "/opt/homebrew/bin",
                            "C:\\Windows\\System32",
                            "C:\\Program Files",
                            "C:\\Program Files (x86)",
                        ]
                    ):
                        self._exiftool_path = candidate

            # Later registrations are tried first / take higher priority than earlier
            # registrations, so the most specific converters appear below the generic ones.
            self.register_converter(
                PlainTextConverter(), priority=PRIORITY_GENERIC_FILE_FORMAT
            )
            self.register_converter(
                ZipConverter(markitdown=self), priority=PRIORITY_GENERIC_FILE_FORMAT
            )
            self.register_converter(
                HtmlConverter.builtin(), priority=PRIORITY_GENERIC_FILE_FORMAT
            )
            self.register_converter(RssConverter.builtin())
            self.register_converter(WikipediaConverter())
            self.register_converter(YouTubeConverter())
            self.register_converter(BingSerpConverter())
            self.register_converter(DocxConverter.builtin())
            self.register_converter(XlsxConverter.builtin())
            self.register_converter(XlsConverter())
            self.register_converter(PptxConverter.builtin())
            self.register_converter(AudioConverter())
            self.register_converter(ImageConverter())
            self.register_converter(IpynbConverter.builtin())
            # A minimal wheel uses Rust. The optional PDF extra supplies the
            # Python layout and page lifecycle expected by MarkItDown plugins.
            backend = kwargs.get("pdf_backend", "auto")
            if backend not in ("auto", "rust", "python"):
                raise ValueError("pdf_backend must be auto, rust or python")
            if self._ocr is not None or self._warn_on_scanned_pages:
                # OCR and scanned-page warnings run in the Rust PDF converter.
                if backend == "python":
                    raise ValueError(
                        "ocr and warn_on_scanned_pages require pdf_backend='rust' or 'auto'"
                    )
                backend = "rust"
            self._native_pdf = backend == "rust" or not available("pdfplumber", "pdfminer")
            if backend == "python" and self._native_pdf:
                raise MissingDependencyException("Install markitfast[pdf] for the Python PDF backend")
            self.register_converter(PdfConverter.builtin() if self._native_pdf else PdfConverter())
            self.register_converter(OutlookMsgConverter.builtin())
            self.register_converter(EpubConverter())
            self.register_converter(CsvConverter())

            pristine = list(self._converters)

            # Register Document Intelligence converter at the top of the stack if endpoint is provided
            docintel_endpoint = kwargs.get("docintel_endpoint")
            if docintel_endpoint is not None:
                docintel_args: Dict[str, Any] = {}
                docintel_args["endpoint"] = docintel_endpoint

                docintel_credential = kwargs.get("docintel_credential")
                if docintel_credential is not None:
                    docintel_args["credential"] = docintel_credential

                docintel_types = kwargs.get("docintel_file_types")
                if docintel_types is not None:
                    docintel_args["file_types"] = docintel_types

                docintel_version = kwargs.get("docintel_api_version")
                if docintel_version is not None:
                    docintel_args["api_version"] = docintel_version

                docintel_model_id = kwargs.get("docintel_model_id")
                if docintel_model_id is not None:
                    docintel_args["model_id"] = docintel_model_id

                docintel_features = kwargs.get("docintel_features")
                if docintel_features is not None:
                    docintel_args["features"] = docintel_features

                docintel_query_fields = kwargs.get("docintel_query_fields")
                if docintel_query_fields is not None:
                    docintel_args["query_fields"] = docintel_query_fields

                self.register_converter(
                    DocumentIntelligenceConverter(**docintel_args),
                )

            # Register Content Understanding converter at the top of the stack if endpoint is provided
            cu_endpoint = kwargs.get("cu_endpoint")
            if cu_endpoint is not None:
                cu_args: Dict[str, Any] = {}
                cu_args["endpoint"] = cu_endpoint

                cu_credential = kwargs.get("cu_credential")
                if cu_credential is not None:
                    cu_args["credential"] = cu_credential

                cu_analyzer_id = kwargs.get("cu_analyzer_id")
                if cu_analyzer_id is not None:
                    cu_args["analyzer_id"] = cu_analyzer_id

                cu_file_types = kwargs.get("cu_file_types")
                if cu_file_types is not None:
                    cu_args["file_types"] = cu_file_types

                self.register_converter(
                    ContentUnderstandingConverter(**cu_args),
                )

            # Built-ins alone can be dispatched wholly in Rust. Other converters,
            # and options only Python understands, need the Python dispatch loop.
            if (
                len(self._converters) == len(pristine)
                and self._llm_client is None
                and not self._exiftool_path
            ):
                self._pristine = pristine
            self._builtins_enabled = True
        else:
            warn("Built-in converters are already enabled.", RuntimeWarning)

    def enable_plugins(self, **kwargs) -> None:
        """
        Enable and register converters provided by plugins.
        Plugins are disabled by default.
        This method should only be called once, if plugins were initially disabled.
        """
        if not self._plugins_enabled:
            # Load plugins
            plugins = _load_plugins()
            assert plugins is not None
            for plugin in plugins:
                try:
                    plugin.register_converters(self, **kwargs)
                except Exception:
                    tb = traceback.format_exc()
                    warn(f"Plugin '{plugin}' failed to register converters:\n{tb}")
            self._plugins_enabled = True
        else:
            warn("Plugin converters are already enabled.", RuntimeWarning)

    def convert(
        self,
        source: Union[str, Any, Path, BinaryIO],
        *,
        stream_info: Optional[StreamInfo] = None,
        **kwargs: Any,
    ) -> DocumentConverterResult:
        """
        Args:
            - source: can be a path (str or Path), url, or a requests.response object
            - stream_info: optional stream info to use for the conversion. If None, infer from source
            - kwargs: additional arguments to pass to the converter
        """

        # Local path or url
        if isinstance(source, str):
            scheme = urlparse(source.strip()).scheme.lower()
            if scheme in ("http", "https", "file", "data"):
                # Rename the url argument to mock_url
                # (Deprecated -- use stream_info)
                _kwargs = {k: v for k, v in kwargs.items()}
                if "url" in _kwargs:
                    _kwargs["mock_url"] = _kwargs["url"]
                    del _kwargs["url"]

                return self.convert_uri(source, stream_info=stream_info, **_kwargs)
            else:
                return self.convert_local(source, stream_info=stream_info, **kwargs)
        # Path object
        elif isinstance(source, Path):
            return self.convert_local(source, stream_info=stream_info, **kwargs)
        # Request response
        elif _http.is_response(source):
            return self.convert_response(source, stream_info=stream_info, **kwargs)
        # Binary stream
        elif (
            hasattr(source, "read")
            and callable(source.read)
            and not isinstance(source, io.TextIOBase)
        ):
            return self.convert_stream(source, stream_info=stream_info, **kwargs)
        else:
            raise TypeError(
                f"Invalid source type: {type(source)}. Expected str, requests.Response, BinaryIO."
            )

    def convert_local(
        self,
        path: Union[str, Path],
        *,
        stream_info: Optional[StreamInfo] = None,
        file_extension: Optional[str] = None,  # Deprecated -- use stream_info
        url: Optional[str] = None,  # Deprecated -- use stream_info
        **kwargs: Any,
    ) -> DocumentConverterResult:
        if isinstance(path, Path):
            path = str(path)

        # Build a base StreamInfo object from which to start guesses
        base_guess = StreamInfo(
            local_path=path,
            extension=os.path.splitext(path)[1],
            filename=os.path.basename(path),
        )

        # Extend the base_guess with any additional info from the arguments
        if stream_info is not None:
            base_guess = base_guess.copy_and_update(stream_info)

        if file_extension is not None:
            # Deprecated -- use stream_info
            base_guess = base_guess.copy_and_update(extension=file_extension)

        if url is not None:
            # Deprecated -- use stream_info
            base_guess = base_guess.copy_and_update(url=url)

        if self._native_dispatch_ok(kwargs):
            result = self._convert_native(base_guess, kwargs, path=path)
            if result is not None:
                return result

        with open(path, "rb") as fh:
            guesses = self._get_stream_info_guesses(
                file_stream=fh, base_guess=base_guess
            )
            return self._convert(file_stream=fh, stream_info_guesses=guesses, **kwargs)

    def convert_stream(
        self,
        stream: BinaryIO,
        *,
        stream_info: Optional[StreamInfo] = None,
        file_extension: Optional[str] = None,  # Deprecated -- use stream_info
        url: Optional[str] = None,  # Deprecated -- use stream_info
        **kwargs: Any,
    ) -> DocumentConverterResult:
        guesses: List[StreamInfo] = []

        # Do we have anything on which to base a guess?
        base_guess = None
        if stream_info is not None or file_extension is not None or url is not None:
            # Start with a non-Null base guess
            if stream_info is None:
                base_guess = StreamInfo()
            else:
                base_guess = stream_info

            if file_extension is not None:
                # Deprecated -- use stream_info
                assert base_guess is not None  # for mypy
                base_guess = base_guess.copy_and_update(extension=file_extension)

            if url is not None:
                # Deprecated -- use stream_info
                assert base_guess is not None  # for mypy
                base_guess = base_guess.copy_and_update(url=url)

        # Buffer nonseekable input in memory, checking recognized PDFs before
        # retaining each chunk so their input budget cannot be exceeded.
        if not hasattr(stream, "seekable") or not stream.seekable():
            guard = PdfInputGuard(
                base_guess or StreamInfo(), self._pdf_limits_for(kwargs)
            )
            with io.BytesIO() as buffer:
                _buffer_input(buffer, iter(lambda: stream.read(_native.CHUNK_SIZE), b""), guard)
                return self.convert_stream(buffer, stream_info=base_guess, **kwargs)

        if self._native_dispatch_ok(kwargs):
            result = self._convert_native(
                base_guess or StreamInfo(), kwargs, stream=stream
            )
            if result is not None:
                return result

        # Add guesses based on stream content
        guesses = self._get_stream_info_guesses(
            file_stream=stream, base_guess=base_guess or StreamInfo()
        )
        return self._convert(file_stream=stream, stream_info_guesses=guesses, **kwargs)

    def convert_url(
        self,
        url: str,
        *,
        stream_info: Optional[StreamInfo] = None,
        file_extension: Optional[str] = None,
        mock_url: Optional[str] = None,
        **kwargs: Any,
    ) -> DocumentConverterResult:
        """Alias for convert_uri()"""
        # convert_url will likely be deprecated in the future in favor of convert_uri
        return self.convert_uri(
            url,
            stream_info=stream_info,
            file_extension=file_extension,
            mock_url=mock_url,
            **kwargs,
        )

    def convert_uri(
        self,
        uri: str,
        *,
        stream_info: Optional[StreamInfo] = None,
        file_extension: Optional[str] = None,  # Deprecated -- use stream_info
        mock_url: Optional[
            str
        ] = None,  # Mock the request as if it came from a different URL
        **kwargs: Any,
    ) -> DocumentConverterResult:
        uri = uri.strip()
        scheme = urlparse(uri).scheme.lower()

        # File URIs
        if scheme == "file":
            netloc, path = file_uri_to_path(uri)
            if netloc and netloc != "localhost":
                raise ValueError(
                    f"Unsupported file URI: {uri}. Netloc must be empty or localhost."
                )
            return self.convert_local(
                path,
                stream_info=stream_info,
                file_extension=file_extension,
                url=mock_url,
                **kwargs,
            )
        # Data URIs
        elif scheme == "data":
            mimetype, attributes, chunks = iter_data_uri(uri)

            base_guess = StreamInfo(
                mimetype=mimetype,
                charset=attributes.get("charset"),
            )
            if stream_info is not None:
                base_guess = base_guess.copy_and_update(stream_info)

            if file_extension is not None:
                base_guess = base_guess.copy_and_update(extension=file_extension)
            guard = PdfInputGuard(base_guess, self._pdf_limits_for(kwargs))
            with io.BytesIO() as buffer:
                _buffer_input(buffer, chunks, guard)
                return self.convert_stream(
                    buffer, stream_info=base_guess, url=mock_url, **kwargs
                )
        # HTTP/HTTPS URIs
        elif scheme in ("http", "https"):
            response = self._requests_session.get(uri, stream=True)
            try:
                response.raise_for_status()
                return self.convert_response(
                    response,
                    stream_info=stream_info,
                    file_extension=file_extension,
                    url=mock_url,
                    **kwargs,
                )
            finally:
                response.close()
        else:
            raise ValueError(
                f"Unsupported URI scheme: {uri.split(':')[0]}. Supported schemes are: file:, data:, http:, https:"
            )

    def convert_response(
        self,
        response: Any,
        *,
        stream_info: Optional[StreamInfo] = None,
        file_extension: Optional[str] = None,  # Deprecated -- use stream_info
        url: Optional[str] = None,  # Deprecated -- use stream_info
        **kwargs: Any,
    ) -> DocumentConverterResult:
        # If there is a content-type header, get the mimetype and charset (if present)
        mimetype: Optional[str] = None
        charset: Optional[str] = None

        if "content-type" in response.headers:
            parts = response.headers["content-type"].split(";")
            mimetype = parts.pop(0).strip()
            for part in parts:
                if part.strip().startswith("charset="):
                    _charset = part.split("=")[1].strip()
                    if len(_charset) > 0:
                        charset = _charset

        # If there is a content-disposition header, get the filename and possibly the extension
        filename: Optional[str] = None
        extension: Optional[str] = None
        if "content-disposition" in response.headers:
            filename = _get_content_disposition_filename(
                response.headers["content-disposition"]
            )
            if filename is not None:
                _, _extension = os.path.splitext(filename)
                if len(_extension) > 0:
                    extension = _extension

        # If there is still no filename, try to read it from the url
        if filename is None:
            parsed_url = urlparse(response.url)
            _, _extension = os.path.splitext(parsed_url.path)
            if len(_extension) > 0:  # Looks like this might be a file!
                filename = os.path.basename(parsed_url.path)
                extension = _extension

        # Create an initial guess from all this information
        base_guess = StreamInfo(
            mimetype=mimetype,
            charset=charset,
            filename=filename,
            extension=extension,
            url=response.url,
        )

        # Update with any additional info from the arguments
        if stream_info is not None:
            base_guess = base_guess.copy_and_update(stream_info)
        if file_extension is not None:
            # Deprecated -- use stream_info
            base_guess = base_guess.copy_and_update(extension=file_extension)
        if url is not None:
            # Deprecated -- use stream_info
            base_guess = base_guess.copy_and_update(url=url)

        guard = PdfInputGuard(base_guess, self._pdf_limits_for(kwargs))
        with io.BytesIO() as buffer:
            _buffer_input(buffer, response.iter_content(chunk_size=_native.CHUNK_SIZE), guard)
            if self._native_dispatch_ok(kwargs):
                result = self._convert_native(base_guess, kwargs, stream=buffer)
                if result is not None:
                    return result
            guesses = self._get_stream_info_guesses(
                file_stream=buffer, base_guess=base_guess
            )
            return self._convert(
                file_stream=buffer, stream_info_guesses=guesses, **kwargs
            )

    def _pdf_limits_for(self, kwargs: Dict[str, Any]) -> PdfLimits:
        limits = kwargs.get("pdf_limits")
        if limits is None:
            return self._pdf_limits
        if not isinstance(limits, PdfLimits):
            raise TypeError("pdf_limits must be a PdfLimits instance")
        return limits

    def _native_dispatch_ok(self, kwargs: Dict[str, Any]) -> bool:
        """Whether the Rust registry alone reproduces this conversion."""
        pristine = self._pristine
        if pristine is None or self._converters != pristine:
            return False
        if kwargs.get("style_map", self._style_map):
            return False
        return _NATIVE_KWARGS.issuperset(kwargs)

    def _session_options(self, kwargs: Dict[str, Any]) -> Dict[str, Any]:
        limits = kwargs.get("archive_limits")
        if limits is not None and not isinstance(limits, ArchiveLimits):
            raise TypeError("archive_limits must be an ArchiveLimits instance")
        options: Dict[str, Any] = {
            "archive_limits": self._archive_limits if limits is None else limits,
            "pdf_limits": self._pdf_limits_for(kwargs),
            "keep_data_uris": kwargs.get("keep_data_uris", False),
            "strict": kwargs.get("strict", False),
            "native_pdf": self._native_pdf,
        }
        for key, default in (
            ("style_map", self._style_map),
            ("llm_prompt", self._llm_prompt),
        ):
            options[key] = kwargs.get(key, default)
        options.update(self._scanned_page_options(kwargs))
        return options

    def _scanned_page_options(self, kwargs: Dict[str, Any]) -> Dict[str, Any]:
        """OCR and scanned-page settings: per-call keywords override the constructor."""
        ocr = _check_ocr(kwargs.get("ocr", self._ocr))
        if not getattr(self, "_native_pdf", True) and (
            kwargs.get("ocr") is not None or kwargs.get("warn_on_scanned_pages")
        ):
            # The Python PDF backend cannot honour them; fail rather than ignore.
            raise ValueError(
                "ocr and warn_on_scanned_pages need the Rust PDF backend: pass them to "
                "MarkItDown(...) or use pdf_backend='rust'"
            )
        return {
            "warn_on_scanned_pages": kwargs.get(
                "warn_on_scanned_pages", self._warn_on_scanned_pages
            ),
            "ocr": ocr,
            "ocr_language": kwargs.get("ocr_language", self._ocr_language),
        }

    @staticmethod
    def _issue_warnings(result: DocumentConverterResult) -> DocumentConverterResult:
        """Report a result's warnings through the ``warnings`` module."""
        notes = getattr(result, "warnings", None) or []
        # Emit once, after the outer ZIP has attached the full member path.
        if notes and not inside_archive():
            # Attribute the warning to the first caller outside this package.
            package = os.path.dirname(os.path.abspath(__file__))
            frame, level = sys._getframe(0), 1
            while frame is not None and frame.f_code.co_filename.startswith(package):
                frame, level = frame.f_back, level + 1
            for message in notes:
                warn(message, ScannedPageWarning, stacklevel=level)
        return result

    def _convert_native(
        self,
        base_guess: StreamInfo,
        kwargs: Dict[str, Any],
        *,
        path: Optional[str] = None,
        stream: Optional[BinaryIO] = None,
    ) -> Optional[DocumentConverterResult]:
        """Convert wholly in Rust. ``None`` means: use the Python dispatch loop.

        Failures other than resource-limit violations are retried on the Python
        path, which reports them as upstream does (attempts, converter identity).
        """
        # Avoid a redundant full read for inputs owned by optional adapters.
        if not self._native_pdf and ((base_guess.extension or "").lower() == ".pdf"
                                     or base_guess.mimetype == "application/pdf"):
            return None
        if base_guess.url and YouTubeConverter()._get_video_id(base_guess.url):
            return None
        try:
            with _native.conversion_session(**self._session_options(kwargs)) as session:
                if path is not None:
                    markdown, title, notes = session.convert_path(
                        path, _native.info_tuple(base_guess)
                    )
                else:
                    assert stream is not None
                    data = _native.read_remaining(stream)
                    markdown, title, notes = session.convert(
                        data, _native.info_tuple(base_guess)
                    )
        except _native.NativeError as error:
            kind = error.args[0] if error.args else ""
            if kind in ("archive_limit", "resource_limit"):
                raise _native.translate(error) from None
            return None
        return self._issue_warnings(
            DocumentConverterResult(markdown=markdown, title=title, warnings=notes)
        )

    def _convert(
        self, *, file_stream: BinaryIO, stream_info_guesses: List[StreamInfo], **kwargs
    ) -> DocumentConverterResult:
        limits = kwargs.pop("archive_limits", None)
        pdf_limits = self._pdf_limits_for(kwargs)
        kwargs.pop("pdf_limits", None)
        archive = self._archive_limits if limits is None else limits
        with archive_context(archive), pdf_context(pdf_limits):
            with _native.conversion_session(
                archive_limits=archive,
                pdf_limits=pdf_limits,
                keep_data_uris=kwargs.get("keep_data_uris", False),
                style_map=kwargs.get("style_map", self._style_map),
                llm_prompt=kwargs.get("llm_prompt", self._llm_prompt),
                strict=kwargs.get("strict", False),
                **self._scanned_page_options(kwargs),
            ) as session, _native.session_scope(session):
                return self._issue_warnings(
                    self._convert_with_context(
                        file_stream=file_stream,
                        stream_info_guesses=stream_info_guesses,
                        **kwargs,
                    )
                )

    def _convert_with_context(
        self, *, file_stream: BinaryIO, stream_info_guesses: List[StreamInfo], **kwargs
    ) -> DocumentConverterResult:
        res: Union[None, DocumentConverterResult] = None

        # Keep track of which converters throw exceptions
        failed_attempts: List[FailedConversionAttempt] = []

        # Create a copy of the page_converters list, sorted by priority.
        # We do this with each call to _convert because the priority of converters may change between calls.
        # The sort is guaranteed to be stable, so converters with the same priority will remain in the same order.
        sorted_registrations = sorted(self._converters, key=lambda x: x.priority)

        # Remember the initial stream position so that we can return to it
        cur_pos = file_stream.tell()

        for stream_info in stream_info_guesses + [StreamInfo()]:
            for converter_registration in sorted_registrations:
                converter = converter_registration.converter
                # Sanity check -- make sure the cur_pos is still the same
                assert (
                    cur_pos == file_stream.tell()
                ), "File stream position should NOT change between guess iterations"

                _kwargs = {k: v for k, v in kwargs.items()}

                # Copy any additional global options
                if "llm_client" not in _kwargs and self._llm_client is not None:
                    _kwargs["llm_client"] = self._llm_client

                if "llm_model" not in _kwargs and self._llm_model is not None:
                    _kwargs["llm_model"] = self._llm_model

                if "llm_prompt" not in _kwargs and self._llm_prompt is not None:
                    _kwargs["llm_prompt"] = self._llm_prompt

                if "style_map" not in _kwargs and self._style_map is not None:
                    _kwargs["style_map"] = self._style_map

                if "exiftool_path" not in _kwargs and self._exiftool_path is not None:
                    _kwargs["exiftool_path"] = self._exiftool_path

                # Add the list of converters for nested processing
                _kwargs["_parent_converters"] = self._converters

                # Add legacy kwargs
                if stream_info is not None:
                    if stream_info.extension is not None:
                        _kwargs["file_extension"] = stream_info.extension

                    if stream_info.url is not None:
                        _kwargs["url"] = stream_info.url

                # Check if the converter will accept the file, and if so, try to convert it
                _accepts = False
                try:
                    _accepts = converter.accepts(file_stream, stream_info, **_kwargs)
                except NotImplementedError:
                    pass

                # accept() should not have changed the file stream position
                assert (
                    cur_pos == file_stream.tell()
                ), f"{type(converter).__name__}.accept() should NOT change the file_stream position"

                # Attempt the conversion
                if _accepts:
                    try:
                        res = converter.convert(file_stream, stream_info, **_kwargs)
                    except ResourceLimitExceeded:
                        raise
                    except Exception:
                        failed_attempts.append(
                            FailedConversionAttempt(
                                converter=converter, exc_info=sys.exc_info()
                            )
                        )
                    finally:
                        file_stream.seek(cur_pos)

                if res is not None:
                    # Normalize the content
                    res.text_content = "\n".join(
                        [line.rstrip() for line in re.split(r"\r?\n", res.text_content)]
                    )
                    res.text_content = re.sub(r"\n{3,}", "\n\n", res.text_content)
                    return res

        # If we got this far without success, report any exceptions
        if len(failed_attempts) > 0:
            raise FileConversionException(attempts=failed_attempts)

        # Nothing can handle it!
        raise UnsupportedFormatException(
            "Could not convert stream to Markdown. No converter attempted a conversion, suggesting that the filetype is simply not supported."
        )

    def register_page_converter(self, converter: DocumentConverter) -> None:
        """DEPRECATED: Use register_converter instead."""
        warn(
            "register_page_converter is deprecated. Use register_converter instead.",
            DeprecationWarning,
        )
        self.register_converter(converter)

    def register_converter(
        self,
        converter: DocumentConverter,
        *,
        priority: float = PRIORITY_SPECIFIC_FILE_FORMAT,
    ) -> None:
        """
        Register a DocumentConverter with a given priority.

        Priorities work as follows: By default, most converters get priority
        PRIORITY_SPECIFIC_FILE_FORMAT (== 0). The exception
        is the PlainTextConverter, HtmlConverter, and ZipConverter, which get
        priority PRIORITY_GENERIC_FILE_FORMAT (== 10), with lower values
        being tried first (i.e., higher priority).

        Just prior to conversion, the converters are sorted by priority, using
        a stable sort. This means that converters with the same priority will
        remain in the same order, with the most recently registered converters
        appearing first.

        We have tight control over the order of built-in converters, but
        plugins can register converters in any order. The registration's priority
        field reasserts some control over the order of converters.

        Plugins can register converters with any priority, to appear before or
        after the built-ins. For example, a plugin with priority 9 will run
        before the PlainTextConverter, but after the built-in converters.
        """
        self._converters.insert(
            0, ConverterRegistration(converter=converter, priority=priority)
        )

    def _get_stream_info_guesses(
        self, file_stream: BinaryIO, base_guess: StreamInfo
    ) -> List[StreamInfo]:
        """
        Given a base guess, expand it using the stream content (detected in Rust).
        """
        cur_pos = file_stream.tell()
        try:
            data = _native.read_remaining(file_stream)
        finally:
            file_stream.seek(cur_pos)
        guesses = _native.guess_stream_info(data, base_guess)
        return guesses or [base_guess.copy_and_update()]

    def _normalize_charset(self, charset: Union[str, None]) -> Union[str, None]:
        """
        Normalize a charset string to a canonical form.
        """
        if charset is None:
            return None
        try:
            return codecs.lookup(charset).name
        except LookupError:
            return charset
