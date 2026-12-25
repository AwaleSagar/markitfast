"""Expose markitfast to trusted MCP clients over stdio or local HTTP."""

import argparse
import os
import sys
import warnings
from contextlib import AsyncExitStack, asynccontextmanager

from . import (
    MarkItDown,
    MarkItDownException,
    ResourceLimitExceeded,
    ScannedPageWarning,
    UnsupportedFormatException,
    __version__,
    _http,
)


def create_server(ocr=None, ocr_language=None, warn_on_scanned_pages=False):
    """Load the optional SDK only when an MCP client needs it.

    ``ocr``, ``ocr_language`` and ``warn_on_scanned_pages`` are passed to
    ``MarkItDown``. With warnings on, a scanned PDF page adds a ``Warning:``
    text block after the Markdown; the structured result stays the Markdown.
    """
    import anyio
    import requests
    from mcp.server.mcpserver import MCPServer
    from mcp.server.mcpserver.exceptions import ToolError
    from mcp.types import CallToolResult, TextContent

    def convert(uri: str):
        enabled = os.getenv("MARKITDOWN_ENABLE_PLUGINS", "").strip().lower()
        try:
            with _http.new_session() as http:
                converter = MarkItDown(
                    requests_session=http,
                    enable_plugins=enabled in {"1", "true", "yes"},
                    ocr=ocr,
                    ocr_language=ocr_language,
                    warn_on_scanned_pages=warn_on_scanned_pages,
                )
                result = converter.convert_uri(uri)
                return result.markdown, list(getattr(result, "warnings", None) or [])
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
        markdown, notes = await anyio.to_thread.run_sync(convert, uri)
        if not notes:
            return markdown
        return CallToolResult(
            content=[TextContent(type="text", text=markdown)]
            + [TextContent(type="text", text=f"Warning: {note}") for note in notes],
            structured_content={"result": markdown},
        )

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
    parser.add_argument(
        "--ocr",
        choices=["tesseract", "builtin"],
        help=(
            "run OCR on scanned PDF pages: with the tesseract program, or with the "
            "engine inside markitfast (ocr-builtin builds only)"
        ),
    )
    parser.add_argument("--ocr-language", help="OCR language, e.g. eng or deu+eng")
    parser.add_argument(
        "--warn-scanned-pages",
        action="store_true",
        help="add a warning to results for PDF pages without a text layer",
    )
    args = parser.parse_args()
    if not args.http and (args.host or args.port is not None):
        parser.error("--host and --port require --http")
    if args.port is not None and not 0 < args.port <= 65535:
        parser.error("port must be between 1 and 65535")
    # Results carry the warnings; keep them off the server's stderr.
    warnings.simplefilter("ignore", ScannedPageWarning)
    try:
        server = create_server(
            ocr=args.ocr,
            ocr_language=args.ocr_language,
            warn_on_scanned_pages=args.warn_scanned_pages,
        )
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
