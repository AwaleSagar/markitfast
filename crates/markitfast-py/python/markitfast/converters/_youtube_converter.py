"""YouTubeConverter: implemented in Rust (markitfast-core)."""

from ._native_converter import NativeConverter

#: Whether the optional ``youtube-transcript-api`` package is importable. The Rust
#: converter fetches transcripts itself when its ``llm`` feature is built; this flag
#: and ``YouTubeTranscriptApi`` exist for MarkItDown API compatibility.
try:
    from youtube_transcript_api import YouTubeTranscriptApi

    IS_YOUTUBE_TRANSCRIPT_CAPABLE = True
except ImportError:
    YouTubeTranscriptApi = None
    IS_YOUTUBE_TRANSCRIPT_CAPABLE = False

__all__ = ['YouTubeConverter']


class YouTubeConverter(NativeConverter):
    """Converter backed by the Rust implementation."""

    NATIVE_NAME = "YouTubeConverter"
