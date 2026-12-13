"""A minimal HTTP session used when the optional ``requests`` package is absent.

``MarkItDown.convert_uri`` only needs ``session.get(url, stream=True)`` and a
response with ``headers``, ``url``, ``iter_content``, ``raise_for_status`` and
``close``. When ``requests`` is installed, the real thing is used instead.
"""

from __future__ import annotations

import urllib.error
import urllib.request
from typing import Any, Dict, Iterator

_CONNECT_TIMEOUT = 10
_READ_TIMEOUT = 60


class HTTPError(OSError):
    """Raised for an HTTP error status."""


class _Response:
    def __init__(self, handle: Any, url: str) -> None:
        self._handle = handle
        self.url = handle.geturl() or url
        self.status_code = getattr(handle, "status", None) or handle.getcode()
        self.reason = getattr(handle, "reason", "")
        self.headers = {key.lower(): value for key, value in handle.headers.items()}

    def raise_for_status(self) -> None:
        if self.status_code >= 400:
            raise HTTPError(f"{self.status_code} Error: {self.reason} for url: {self.url}")

    def iter_content(self, chunk_size: int = 1) -> Iterator[bytes]:
        while True:
            chunk = self._handle.read(chunk_size)
            if not chunk:
                return
            yield chunk

    def close(self) -> None:
        self._handle.close()


class Session:
    """The subset of ``requests.Session`` that MarkItDown uses."""

    def __init__(self) -> None:
        self.headers: Dict[str, str] = {}

    def get(self, url: str, stream: bool = True) -> _Response:
        request = urllib.request.Request(url, headers=self.headers)
        try:
            # urllib uses one socket timeout for both connecting and reading.
            handle = urllib.request.urlopen(  # noqa: S310 - http(s) only, checked by caller
                request, timeout=_READ_TIMEOUT
            )
        except urllib.error.HTTPError as error:
            handle = error  # an HTTPError is itself a response; raise_for_status reports it
        return _Response(handle, url)


def new_session() -> Any:
    """A ``requests.Session`` when available, otherwise the urllib fallback."""
    try:
        import requests
    except ImportError:
        return Session()

    class TimedSession(requests.Session):
        def get(self, url: str, **kwargs: Any) -> Any:
            kwargs.setdefault("timeout", (_CONNECT_TIMEOUT, _READ_TIMEOUT))
            return super().get(url, **kwargs)

    return TimedSession()


def is_response(source: Any) -> bool:
    """Whether ``source`` looks like a ``requests.Response``."""
    try:
        import requests
    except ImportError:
        return hasattr(source, "iter_content") and hasattr(source, "headers")
    return isinstance(source, requests.Response)
