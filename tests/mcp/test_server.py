"""End-to-end tests for an installed markitfast[mcp] wheel."""

import asyncio
import socket
from contextlib import asynccontextmanager

import pytest
import uvicorn
from mcp import ClientSession, StdioServerParameters, stdio_client
from mcp.client.sse import sse_client
from mcp.client.streamable_http import streamable_http_client

from markitfast.mcp import create_app, create_server


@asynccontextmanager
async def serve():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
        app = create_app(create_server())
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
