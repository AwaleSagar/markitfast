Executive Benchmark Report

1. Background and Motivation

Organizations increasingly feed technical reports, financial filings, and engineering

specifications into retrieval-augmented generation pipelines. Most pages consist

primarily of narrative prose interspersed with compact summary tables.

Heuristic extractors that only trigger table parsing when tabular rows dominate

a page frequently flatten embedded summary tables into unstructured lines.

2. Methodology

Every tool in our benchmark suite is executed under matched startup conditions,

measuring median latency, p95 latency, peak resident set size, and structured

Markdown quality against both reference goldens and exact cell ground truth.

All synthetic fixtures and real-world corpus items are open-licensed and hashed

with SHA-256 digests so anyone can independently reproduce every number.

3. Key Summary Metrics

The table below summarizes our release-candidate acceptance criteria:

Metric

Latency (ms)

Memory (MB)

Cell F1 (%)

4. Next Steps

Baseline

Target

18.5

94.0

78.0

1.5

12.0

98.0

Remaining milestones validate cross-platform wheels, fuzz testing on untrusted

archives and PDF streams, and full compatibility with upstream pytest vectors.

Any regression below 95% reference quality or 10x speedup blocks release.

