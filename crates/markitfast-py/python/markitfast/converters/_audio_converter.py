"""AudioConverter: Rust metadata extraction plus optional speech transcription."""

from typing import Any, BinaryIO

from .._base_converter import DocumentConverterResult
from .._exceptions import MissingDependencyException
from .._stream_info import StreamInfo
from ._exiftool import exiftool_metadata
from ._native_converter import NativeConverter
from ._transcribe_audio import transcribe_audio

__all__ = ["AudioConverter"]


class AudioConverter(NativeConverter):
    """Audio metadata is read in Rust. Speech transcription is optional and needs
    the ``speech_recognition`` and ``pydub`` packages, as in MarkItDown."""

    NATIVE_NAME = "AudioConverter"

    def convert(
        self, file_stream: BinaryIO, stream_info: StreamInfo, **kwargs: Any
    ) -> DocumentConverterResult:
        result = super().convert(file_stream, stream_info, **kwargs)
        md_content = result.markdown
        if kwargs.get("exiftool_path"):
            metadata = exiftool_metadata(
                file_stream, exiftool_path=kwargs["exiftool_path"]
            )
            fields = (
                "Title",
                "Artist",
                "Author",
                "Album",
                "Track",
                "Genre",
                "DateTimeOriginal",
                "CreateDate",
                "NumChannels",
                "SampleRate",
                "AvgBytesPerSec",
                "BitsPerSample",
            )
            md_content = (
                "\n".join(
                    f"{key}: {metadata[key]}" for key in fields if key in metadata
                )
                or md_content
            )

        # Figure out the audio format for transcription
        if stream_info.extension == ".wav" or stream_info.mimetype == "audio/x-wav":
            audio_format = "wav"
        elif stream_info.extension == ".mp3" or stream_info.mimetype == "audio/mpeg":
            audio_format = "mp3"
        elif (
            stream_info.extension in [".mp4", ".m4a"]
            or stream_info.mimetype == "video/mp4"
        ):
            audio_format = "mp4"
        else:
            audio_format = None

        if audio_format:
            try:
                transcript = transcribe_audio(
                    file_stream,
                    audio_format=audio_format,
                    language=kwargs.get("language", "en-US"),
                )
                if transcript:
                    md_content += "\n\n### Audio Transcript:\n" + transcript
            except MissingDependencyException:
                pass

        return DocumentConverterResult(markdown=md_content.strip(), title=result.title)
