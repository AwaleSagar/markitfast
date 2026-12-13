"""End-to-end tests for an installed markitfast[mcp] wheel."""

import asyncio
import shutil
import socket
from contextlib import asynccontextmanager
from pathlib import Path

import pytest
import uvicorn
from mcp import ClientSession, StdioServerParameters, stdio_client
from mcp.client.sse import sse_client
from mcp.client.streamable_http import streamable_http_client

from markitfast.mcp import create_app, create_server

SCANNED = Path(__file__).resolve().parents[1] / "fixtures" / "pdf" / "sample_scanned_image.pdf"


@asynccontextmanager
async def serve(**server_options):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
        app = create_app(create_server(**server_options))
        server = uvicorn.Server(uvicorn.Config(app, log_level="error", ws="none"))
        task = asyncio.create_task(server.serve(sockets=[listener]))
        try:
            while not server.started:
                if task.done():
                    await task
                    raise RuntimeError("server stopped before initialization")
                await asyncio.sleep(0.01)
            yield f"http://127.0.0.1:{port}"
        finally:
            server.should_exit = True
            await asyncio.wait_for(task, 5)


@asynccontextmanager
async def connection(mode):
    if mode == "stdio":
        async with stdio_client(StdioServerParameters(command="markitfast-mcp")) as streams:
            yield streams
    else:
        async with serve() as url:
            client = sse_client if mode == "sse" else streamable_http_client
            async with client(f"{url}/{mode}") as streams:
                yield streams


@pytest.mark.parametrize("mode", ["stdio", "mcp", "sse"])
def test_installed_tool(mode, tmp_path):
    async def exercise():
        async with connection(mode) as streams:
            async with ClientSession(streams[0], streams[1]) as session:
                await session.initialize()
                tools = await session.list_tools()
                assert [item.name for item in tools.tools] == ["convert_to_markdown"]

                async def call(uri):
                    return await session.call_tool("convert_to_markdown", {"uri": uri})

                result = await call("data:text/plain,Hello%20world")
                assert not result.is_error
                assert result.content[0].text == "Hello world"
                csv = tmp_path / "file with spaces.csv"
                csv.write_text("A,B\n1,2\n")
                result = await call(csv.as_uri())
                assert not result.is_error
                assert "| 1 | 2 |" in result.content[0].text
                missing = await call((tmp_path / "private-identifier.txt").as_uri())
                assert missing.is_error
                assert "private-identifier" not in missing.content[0].text
                assert (await call("ftp://example.org/document")).is_error

    asyncio.run(asyncio.wait_for(exercise(), 30))


async def call_over_http(uri, **server_options):
    async with serve(**server_options) as url:
        async with streamable_http_client(f"{url}/mcp") as streams:
            async with ClientSession(streams[0], streams[1]) as session:
                await session.initialize()
                return await session.call_tool("convert_to_markdown", {"uri": uri})


@pytest.mark.filterwarnings("ignore::markitfast.ScannedPageWarning")
def test_scanned_pdf_warning_is_opt_in():
    uri = SCANNED.as_uri()
    quiet = asyncio.run(asyncio.wait_for(call_over_http(uri), 30))
    assert not quiet.is_error
    assert [block.text for block in quiet.content] == [""]

    warned = asyncio.run(asyncio.wait_for(call_over_http(uri, warn_on_scanned_pages=True), 30))
    assert not warned.is_error
    assert [block.text for block in warned.content] == [
        "",
        "Warning: page 1: no text layer (scanned or image-only page); "
        "enable OCR to extract its text",
    ]
    assert warned.structured_content == {"result": ""}


@pytest.mark.skipif(shutil.which("tesseract") is None, reason="tesseract is not on PATH")
def test_ocr_option_reads_scanned_pdfs():
    result = asyncio.run(
        asyncio.wait_for(
            call_over_http(SCANNED.as_uri(), ocr="tesseract", warn_on_scanned_pages=True), 30
        )
    )
    assert not result.is_error
    assert [block.text for block in result.content] == ["SCANNED PAGE NO TEXT LAYER"]
