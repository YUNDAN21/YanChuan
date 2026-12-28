"""Encode fixture metadata without embedding absolute paths or changing wire strings."""

import ast
import inspect
import json
import sys
import textwrap
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
MEETINGS = "rust/crates/lc-meetings/tests/fixtures/step3"
SERVICE = "rust/crates/lc-service/tests/fixtures/step3"


def wire_json(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False)


def source(symbol):
    if isinstance(symbol, tuple):
        module, name = symbol
        path = Path(inspect.getsourcefile(module))
        tree = ast.parse(path.read_text(encoding="utf-8"))
        line = next(
            node.lineno
            for node in tree.body
            if isinstance(node, ast.Assign)
            and any(isinstance(target, ast.Name) and target.id == name for target in node.targets)
        )
        symbol_name = name
    else:
        symbol = inspect.unwrap(symbol)
        path = Path(inspect.getsourcefile(symbol))
        lines, line = inspect.getsourcelines(symbol)
        # Use the function definition line even if it has decorators.
        node = ast.parse(textwrap.dedent("".join(lines))).body[0]
        line += node.lineno - 1
        symbol_name = symbol.__qualname__
    return f"{path.relative_to(ROOT).as_posix()}:{line} ({symbol_name})"


def json_fixture(sources, parameters, cases):
    if "api_key" in parameters:
        assert parameters["api_key"] not in wire_json(cases), "fixture credentials leaked"
    document = {
        "python": ".".join(map(str, sys.version_info[:3])),
        "sources": [source(symbol) for symbol in sources],
        "parameters": parameters,
        "count": len(cases),
        "cases": cases,
    }
    return (json.dumps(document, ensure_ascii=False, allow_nan=False, indent=2) + "\n").encode()


def text_fixture(sources, parameters, rows):
    header = [
        "# Python " + ".".join(map(str, sys.version_info[:3])) + ", Unicode 15.0.0",
        *(f"# Source: {source(symbol)}" for symbol in sources),
        f"# Parameters: {parameters}",
        f"# Count: {len(rows)}",
    ]
    return ("\n".join([*header, *rows]) + "\n").encode()
