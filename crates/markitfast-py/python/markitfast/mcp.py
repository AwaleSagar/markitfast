"""Expose markitfast to trusted MCP clients over stdio or local HTTP."""

import argparse
import os
import sys
from contextlib import AsyncExitStack, asynccontextmanager

from . import (
    MarkItDown,
    MarkItDownException,
    ResourceLimitExceeded,
    UnsupportedFormatException,
    __version__,
)


def create_server():
    """Load the optional SDK only when an MCP client needs it."""
    import anyio
    import requests
    from mcp.server.mcpserver import MCPServer
    from mcp.server.mcpserver.exceptions import ToolError

    class Session(requests.Session):
        def get(self, url, **kwargs):
            kwargs.setdefault("timeout", (10, 60))
            return super().get(url, **kwargs)

    def convert(uri: str) -> str:
        enabled = os.getenv("MARKITDOWN_ENABLE_PLUGINS", "").strip().lower()
        try:
            with Session() as http:
                converter = MarkItDown(
                    requests_session=http,
                    enable_plugins=enabled in {"1", "true", "yes"},
                )
                return converter.convert_uri(uri).markdown
        except requests.HTTPError as exc:
            code = exc.response.status_code if exc.response is not None else "unknown"
            raise ToolError(f"HTTP request failed with status {code}.") from exc
        except requests.RequestException as exc:
            raise ToolError("Could not fetch the resource.") from exc
        except ResourceLimitExceeded as exc:
            raise ToolError("Document exceeds a conversion limit.") from exc
        except UnsupportedFormatException as exc:
            raise ToolError("Unsupported document format.") from exc
        except MarkItDownException as exc:
            raise ToolError("Document conversion failed.") from exc
        except OSError as exc:
            raise ToolError("Could not read the resource.") from exc
        except ValueError as exc:
            raise ToolError("Invalid URI. Use file, data, http or https.") from exc

    server = MCPServer("markitfast", version=__version__)

    @server.tool()
    async def convert_to_markdown(uri: str) -> str:
        """Convert a file:, data:, http: or https: URI to Markdown."""
        return await anyio.to_thread.run_sync(convert, uri)

    return server


def create_app(server, host="127.0.0.1"):
    """Share one tool registry across Streamable HTTP and legacy SSE."""
    from starlette.applications import Starlette

    transports = [
        server.streamable_http_app(host=host, json_response=True, stateless_http=True),
        server.sse_app(host=host),
    ]

    @asynccontextmanager
    async def lifespan(app):
        async with AsyncExitStack() as stack:
            for transport in transports:
                await stack.enter_async_context(transport.router.lifespan_context(app))
            yield

    return Starlette(
        routes=[route for transport in transports for route in transport.routes],
        lifespan=lifespan,
    )


def main():
    """Run the MCP server with stdio as the default transport."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--http", "--sse", action="store_true", help="serve /mcp and /sse")
    parser.add_argument("--host", help="bind address, default 127.0.0.1")
    parser.add_argument("--port", type=int, help="TCP port, default 3001")
    args = parser.parse_args()
    if not args.http and (args.host or args.port is not None):
        parser.error("--host and --port require --http")
    if args.port is not None and not 0 < args.port <= 65535:
        parser.error("port must be between 1 and 65535")
    try:
        server = create_server()
    except ImportError as exc:
        parser.error(f"Install markitfast[mcp] to run this server ({exc}).")
    if not args.http:
        server.run()
        return

    import uvicorn

    host = args.host or "127.0.0.1"
    if host not in ("localhost", "127.0.0.1", "::1"):
        print(
            "Warning! This server has no authentication. Clients can read local "
            "files and make network requests with your privileges.",
            file=sys.stderr,
        )
    uvicorn.run(create_app(server, host), host=host, port=args.port or 3001)


if __name__ == "__main__":
    main()
