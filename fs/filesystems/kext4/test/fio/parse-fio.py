#!/usr/bin/env python3
"""parse-fio.py —— 把 fio 的 JSON 输出压成和现有 bench 同一形状的 7 字段 CSV。

现有三方 bench（kext4 / rsext4 / ext4_rs）统一输出：
    implementation,workload,block_size_bytes,size_bytes,round,elapsed_s,throughput_mib_s
本脚本让 fio 的结果可以直接和它们并排比较。

之所以用 JSON 而不是 terse：fio 3.36 的 terse v3 字段顺序没有稳定文档，
小 size 作业时带宽字段还会因为运行时间不足 1ms 而被打成 0，实测踩坑。

guest 里没有 python，所以 guest 侧只负责把 JSON 写到自己盘上，
再由宿主用 debugfs dump 出来交给本脚本解析。
"""

from __future__ import annotations

import json
import sys


def kib(value: float) -> float:
    return value / 1024.0


def mib(value_kib: float) -> float:
    return value_kib / 1024.0


_SUFFIXES = {
    "b": 1,
    "k": 1024,
    "kb": 1024,
    "m": 1024**2,
    "mb": 1024**2,
    "g": 1024**3,
    "gb": 1024**3,
    "t": 1024**4,
    "tb": 1024**4,
}


def parse_size(value: object) -> int:
    """把 fio 的 "4k" / "128k" / "1m" / "4096" 这类写法换算成字节。

    job options 里的 bs 是原始字符串，不是数字，直接 int() 会炸。
    bs 还可以写成 "4k,16k"（读、写各一个值），这种取第一个。
    """
    if isinstance(value, int):
        return value
    if value is None:
        return 0
    text = str(value).strip().split(",")[0].strip().lower()
    if not text:
        return 0
    unit = 1
    for i, ch in enumerate(text):
        if not ch.isdigit():
            unit = _SUFFIXES.get(text[i:].strip(), 1)
            text = text[:i]
            break
    if not text:
        return 0
    return int(float(text) * unit)


def bs_bytes(job: dict, globals_: dict) -> int:
    """fio 的 bs 字段在不同版本里叫 bs / blocksize，取 bs_rw 更稳。

    bs 常写在 [global] 段里，所以 job options 取不到时要回看 global options。
    """
    for options in (job.get("job options", {}), globals_):
        for key in ("bs", "blocksize", "bsrange"):
            parsed = parse_size(options.get(key))
            if parsed:
                return parsed
    # 回退：从每个方向的统计里取实际使用的 bs
    for rw in ("read", "write"):
        stats = job.get(rw) or {}
        if stats.get("bs"):
            return parse_size(stats["bs"])
    return 0


def emit(impl: str, path: str) -> list[tuple]:
    with open(path, encoding="utf-8") as handle:
        doc = json.load(handle)

    globals_ = doc.get("global options", {}) or {}
    rows = []
    for job in doc.get("jobs", []):
        name = job["jobname"]
        # 同一 job 里 read/write 可能都有（randrw），这里按实际发生的方向各出一行。
        for rw in ("write", "read"):
            stats = job.get(rw) or {}
            bw_kib = stats.get("bw", 0) or stats.get("bandwidth", 0)
            io_bytes = stats.get("io_bytes", 0)
            runtime_ms = stats.get("runtime", 0)
            if not bw_kib or not io_bytes:
                continue
            elapsed_s = runtime_ms / 1000.0
            rows.append(
                (
                    impl,
                    f"{name}:{rw}",
                    bs_bytes(job, globals_),
                    io_bytes,
                    1,
                    f"{elapsed_s:.6f}",
                    f"{mib(bw_kib):.3f}",
                )
            )
    return rows


def main(argv: list[str]) -> int:
    if len(argv) < 3:
        print("用法: parse-fio.py <implementation> <fio.json> [<fio.json> ...]", file=sys.stderr)
        return 2
    impl = argv[1]
    all_rows = []
    for path in argv[2:]:
        try:
            all_rows.extend(emit(impl, path))
        except (OSError, ValueError, KeyError) as exc:
            print(f"[parse-fio] 跳过 {path}: {exc}", file=sys.stderr)
    for row in all_rows:
        print(",".join(str(field) for field in row))
    # 人读摘要同时打到 stderr，避免污染 CSV 管道。
    print(f"[parse-fio] {impl}: {len(all_rows)} 行", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
