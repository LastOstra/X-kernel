#!/usr/bin/env python3
"""Synthesize entrypoints.json from fuzz/Cargo.toml [[bin]] names."""

from __future__ import annotations

import json
import re
from pathlib import Path


def main() -> None:
    text = Path("Cargo.toml").read_text()
    bins = re.findall(r'^name = "([^"]+)"', text, re.M)
    bins = [b for b in bins if b != "x-kernel-fuzz"]
    binaries = []
    for name in bins:
        binaries.append(
            {
                "binary": name,
                "files": [
                    {
                        "file": f"./fuzz_targets/{name}.rs",
                        "lines": 0,
                        "functions": [
                            {
                                "function": name,
                                "symbol": name,
                                "function_brief": "fuzz_target",
                                "arguments": [
                                    {
                                        "typeid": "&[u8]",
                                        "display": "buf: &[u8]",
                                        "generator": "<bytes>",
                                    }
                                ],
                                "line_begin": 0,
                                "line_end": 0,
                                "line_count": 0,
                                "line_coverage": 0.0,
                                "driver_success": False,
                                "driver_error_type": "",
                                "driver_error_message": "",
                                "calls": [],
                                "called_by_direct": [],
                                "called_by_recursive": [],
                                "complexity": 0,
                                "complexity_recursive": 0,
                            }
                        ],
                    }
                ],
                "type_generators": [
                    {
                        "typeid": "&[u8]",
                        "display_name": "&[u8]",
                        "is_default": True,
                        "generators": [
                            {
                                "mangled_name": "<bytes>",
                                "display_name": "<bytes>",
                                "is_default": True,
                            }
                        ],
                    }
                ],
            }
        )
    Path("entrypoints.json").write_text(json.dumps({"binaries": binaries}))
    print(f"wrote entrypoints.json ({len(binaries)} binaries)")


if __name__ == "__main__":
    main()
