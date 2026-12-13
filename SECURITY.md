# Security policy

markitfast parses files from untrusted sources, so we treat crashes, hangs and runaway
memory use on crafted input as security issues, not just bugs.

## Supported versions

markitfast is in early development. Only the latest release and the `main` branch
receive security fixes.

| Version | Supported |
|---|---|
| `main` | Yes |
| Latest release (0.0.x) | Yes |
| Older releases | No |

## Reporting a vulnerability

**Please don't open a public issue.** Report it privately through
[GitHub security advisories](https://github.com/AwaleSagar/markitfast/security/advisories/new).

Include:

- the markitfast version or commit, and your platform;
- the input file, or a script that generates it (attach it to the advisory, not a public link);
- the command or code you ran, and what happened (crash output, time taken, peak memory).

This is a small project maintained in spare time. We aim to acknowledge reports within
7 days and to agree on a fix and disclosure date with you. We'll credit you in the
advisory unless you'd rather stay anonymous.

## In scope

- A file that crashes, hangs or exhausts memory despite the default
  [input limits](docs/USAGE.md#input-limits) (input size, archive expansion, nesting
  depth and the PDF limits), or despite a timeout you set.
- A way around those limits, such as a ZIP or nested-document bomb.
- Reading or writing files outside what the caller asked for, for example through
  archive paths.
- The CLI or Python package fetching a network resource without being asked to.
- Any memory-safety problem. The workspace forbids `unsafe` code, so this would most
  likely be in a dependency; please report it to us and the dependency.

## Out of scope

- The MCP server's HTTP mode has no authentication by design and can read local files
  and fetch URLs with the server's privileges. Don't expose it to untrusted clients;
  see the [MCP guide](docs/MIGRATION.md#connect-an-mcp-client).
- Optional plugins and cloud converters you enable yourself (`MARKITDOWN_ENABLE_PLUGINS`,
  the `llm` feature) run with your credentials and privileges.
- Output that differs from MarkItDown without a security impact. Please open a normal
  issue for those.
