"""Measure local files and BytesIO inputs separately. Run once per installed build."""

import argparse
import hashlib
import io
import json
import platform
import statistics
import tempfile
import time
from importlib import import_module
from pathlib import Path


def inputs():
    """Generate inputs on both sides of the JSON detection threshold."""
    record = b'{"city":"London","value":123,"id":42}'
    for count in (6000, 12000):
        yield f"records-{count}.json", b'{"rows":[' + b",".join([record] * count) + b"]}"
    header = b"city,value,id,change,name\n"
    yield "table.csv", header + b"London,123,42,170,Ada\n" * 100_000
    yield "quoted.csv", header + b'"London",123,42,170,Ada\n' * 100_000
    yield "prose.txt", b"Here is a paragraph with some text about something.\n" * 80_000


def measure(convert, runs):
    """Warm up once, time conversion and check the returned content outside the timer."""
    expected = convert()
    samples = []
    for _ in range(runs):
        start = time.perf_counter_ns()
        result = convert()
        samples.append((time.perf_counter_ns() - start) / 1_000_000)
        if result.markdown != expected.markdown or result.title != expected.title:
            raise RuntimeError("conversion output changed between runs")
        del result
    return {
        "median_ms": statistics.median(samples),
        "samples_ms": samples,
        "markdown_sha256": hashlib.sha256(expected.markdown.encode()).hexdigest(),
        "title": expected.title,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", choices=["markitfast", "markitdown"])
    parser.add_argument("--runs", type=int, default=11)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    package = import_module(args.package)
    converter = package.MarkItDown()
    report = {"package": args.package, "python": platform.python_version(), "inputs": {}}
    with tempfile.TemporaryDirectory() as directory:
        for name, data in inputs():
            path = Path(directory) / name
            path.write_bytes(data)
            options = {}
            if args.package == "markitdown":
                options["stream_info"] = package.StreamInfo(extension=path.suffix)
            else:
                options["file_extension"] = path.suffix
            # Both callbacks run synchronously before the next input is generated.
            by_path = measure(lambda: converter.convert(str(path)), args.runs)
            stream = measure(
                lambda: converter.convert_stream(io.BytesIO(data), **options), args.runs
            )
            report["inputs"][name] = {"bytes": len(data), "path": by_path, "stream": stream}
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
