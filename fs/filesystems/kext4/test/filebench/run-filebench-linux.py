#!/usr/bin/env python3
"""run-filebench-linux.py —— 在 Linux guest 里跑同一套 filebench 负载，作为 X-Kernel 的对照组。

对照实验的可比性靠三件事保证，本脚本负责把它们钉死：

  1. 同一个 filebench 二进制。默认用 build-filebench.sh 的产物
     （aarch64 静态链接），X-Kernel 侧 run-filebench-guest.sh 注入的是同一个文件，
     工具版本不是变量。
  2. 同一批 workload 定义。直接从 test/filebench/workloads/*.f 注入，不复制、
     不改写，两边跑的是字节级相同的 .f。
  3. 同一档 QEMU 配置。复用 starry-test-harness 的 Linux profile
     （virt + 1g + 4 vcpu + virtio-blk-pci），与 X-Kernel 侧 make run 对齐；
     并且强制 KVM——TCG 慢几十倍，跑出来的数字没有可比性。

结果全部走串口：guest 侧 drive-linux.sh 把每个 workload 的完整输出 cat 到
console，本脚本 tee 到 serial.log 后按 FB_START/FB_DONE 切段，再和
test/results/guest-filebench-*.log（X-Kernel 那轮）逐行对比。
rootfs 副本跑完即删，不需要关机后再 debugfs dump。

不启动 QEMU 的干跑（沙箱里可用，用来核对注入清单和 QEMU 命令行）：

    python3 run-filebench-linux.py --print-cmd

实际跑测必须在真实终端里执行（Trae 沙箱看不到 /dev/kvm）：

    LINUX_QEMU_ACCEL=kvm python3 run-filebench-linux.py
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
KEXT4 = HERE.parent.parent
HARNESS = KEXT4 / "starry-test-harness"
LINUX_BASELINE = HARNESS / "tests" / "linux-baseline"
RESULTS = KEXT4 / "test" / "results"

# common.py 顶层就 import toml_compat，而 toml_compat.py 和它同目录，
# 所以必须先把 linux-baseline 加进 sys.path 再 import common。
sys.path.insert(0, str(LINUX_BASELINE))

from common import (  # noqa: E402
    build_initramfs,
    env_path,
    find_free_port,
    inject_files,
    log,
    qemu_command,
    require_file,
    resolve_qemu_profile,
    sha256_file,
)

DEFAULT_KERNEL = KEXT4.parent / "linux" / "linux-6.6" / "vmlinuz-6.6.142-0-virt"
DEFAULT_ROOTFS = HARNESS / ".cache" / "rootfs" / "rootfs-aarch64-xkernel-musl.img"
# build-filebench.sh 的最终产物，就在仓库目录里（不要用 /var/tmp 之类的
# 系统临时目录：沙箱里那些是私有挂载，用户终端看不到）。
DEFAULT_FB_BIN = HERE / "filebench-aarch64"
DEFAULT_OUT = RESULTS / "linux-66-filebench"

# 顺序与 drive.sh / drive-linux.sh 一致。
DEFAULT_WORKLOADS = [
    "smoke",
    "fileserver",
    "varmail",
    "webserver",
    "singlestreamwrite",
    "singlestreamread",
    "randomwrite",
    "randomread",
    "createfiles",
]

GUEST_DIR = "/root/fbtest"
BEGIN_MARKER = "LINUX_FILEBENCH_BEGIN"
EXIT_MARKER = "LINUX_FILEBENCH_EXIT"

FB_START_RE = re.compile(r"^FB_START\s+(.+?)\s*$")
FB_DONE_RE = re.compile(r"^FB_DONE\s+(\S+)\s+rc=(\S+)(?:\s+(\S+))?\s*$")
FB_ENV_RE = re.compile(r"^FB_ENV\s+(.*)$")
IO_SUMMARY_RE = re.compile(
    r"IO Summary:\s+(\d+)\s+ops\s+([\d.]+)\s+ops/s\s+(\d+)/(\d+)\s+rd/wr"
    r"\s+([\d.]+)mb/s\s+([\d.]+)ms/op"
)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", default=os.environ.get("ARCH") or "aarch64")
    parser.add_argument("--kernel", type=Path, default=env_path("LINUX_KERNEL"))
    parser.add_argument("--rootfs", type=Path, default=env_path("LINUX_ROOTFS"))
    parser.add_argument("--fb-bin", type=Path, default=env_path("FB_BIN"))
    parser.add_argument("--out", type=Path)
    parser.add_argument("--workloads", nargs="+", metavar="NAME")
    parser.add_argument("--timeout", type=int, default=int(os.environ.get("LINUX_FILEBENCH_TIMEOUT", "2400")))
    parser.add_argument("--keep-rootfs", action="store_true", help="保留 out 目录里的 rootfs 副本")
    parser.add_argument(
        "--allow-tcg",
        action="store_true",
        help="允许 TCG 加速（数字不可与 X-Kernel 的 KVM 结果对比，只用于验证流程）",
    )
    parser.add_argument(
        "--print-cmd",
        action="store_true",
        help="只打印注入清单和 QEMU 命令行，不拷 rootfs、不启动 guest",
    )
    parser.add_argument(
        "--compare-only",
        action="store_true",
        help="不跑 guest，只解析已有 serial.log 并输出对比表",
    )
    parser.add_argument("--serial-log", type=Path, help="--compare-only 时指定 serial.log")
    return parser.parse_args()


def resolve_arch(arch: str) -> str:
    """把 uname/发行版叫法归一到 platforms.toml 的 profile 名。"""
    return {"amd64": "x86_64", "arm64": "aarch64"}.get(arch, arch)


def build_guest_init(tmp: Path, workloads: list[str]) -> Path:
    """生成 switch_root 之后的 PID1。

    不需要网络段（filebench 不联网），少一段 udhcpc 等待。
    debugfs 注入的文件默认没有执行位，所以先 chmod 再跑。
    """
    init = tmp / "linux-filebench-init"
    init.write_text(
        f"""#!/bin/sh
set -eu

PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export PATH
mount -t proc proc /proc 2>/dev/null || true
mount -t sysfs sysfs /sys 2>/dev/null || true
mount -t devtmpfs devtmpfs /dev 2>/dev/null || true

chmod 755 {GUEST_DIR}/filebench {GUEST_DIR}/drive-linux.sh 2>/dev/null || true

echo "{BEGIN_MARKER}"
set +e
sh {GUEST_DIR}/drive-linux.sh {' '.join(workloads)}
rc=$?
set -e
echo "{EXIT_MARKER} $rc"
sync 2>/dev/null || true
poweroff -f 2>/dev/null || reboot -f 2>/dev/null || halt -f 2>/dev/null || true
""",
    )
    init.chmod(0o755)
    return init


def collect_assets(workloads: list[str], fb_bin: Path, driver: Path, init: Path) -> list[tuple[Path, str]]:
    files: list[tuple[Path, str]] = [
        (fb_bin, f"{GUEST_DIR}/filebench"),
        (driver, f"{GUEST_DIR}/drive-linux.sh"),
        (init, f"{GUEST_DIR}/init"),
    ]
    for name in workloads:
        src = HERE / "workloads" / f"{name}.f"
        require_file(src, f"workload {name}")
        files.append((src, f"{GUEST_DIR}/workloads/{name}.f"))
    return files


def run_qemu(qemu_cmd: list[str], serial_log: Path, timeout: int) -> int:
    """启动 guest，串口 tee 到 serial_log，扫到 EXIT_MARKER 就收尾。"""
    log("start Linux guest")
    proc = subprocess.Popen(
        qemu_cmd,
        # -nographic 下 QEMU 会把继承来的 stdin 当串口，吃掉调用者的后续输入。
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
    )
    done = threading.Event()
    error: list[BaseException] = []
    exit_code = [-1]

    def terminate() -> None:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()

    def reader() -> None:
        try:
            assert proc.stdout is not None
            with serial_log.open("w") as serial:
                for line in proc.stdout:
                    serial.write(line)
                    serial.flush()
                    print(line, end="")
                    if line.startswith(EXIT_MARKER):
                        tail = line[len(EXIT_MARKER):].strip()
                        try:
                            exit_code[0] = int(tail)
                        except ValueError:
                            exit_code[0] = 1
                        done.set()
        except BaseException as exc:  # noqa: BLE001 - 传给主线程处理
            error.append(exc)
            done.set()

    thread = threading.Thread(target=reader, daemon=True)
    thread.start()
    deadline = time.monotonic() + timeout
    while not done.is_set() and time.monotonic() < deadline:
        if proc.poll() is not None:
            done.set()
            break
        time.sleep(0.2)

    if not done.is_set():
        terminate()
        raise SystemExit(f"Linux guest timed out after {timeout}s, see {serial_log}")
    terminate()
    thread.join(timeout=5)
    if error:
        raise error[0]
    return exit_code[0]


def parse_serial(serial_log: Path, workloads: list[str]) -> tuple[dict[str, dict], list[str]]:
    """把 serial.log 按 FB_START/FB_DONE 切段。

    返回 ({workload: {text, rc, status, summary}}, env 行列表)。
    只认单 token 的 FB_START（drive-linux.sh 开头那行 "FB_START smoke fileserver ..."
    是多 token 的总览行，不是分段标记）。
    """
    known = set(workloads)
    segments: dict[str, dict] = {}
    env_lines: list[str] = []
    current: str | None = None
    buffer: list[str] = []

    with serial_log.open(errors="replace") as stream:
        for raw in stream:
            line = raw.rstrip("\r\n")
            env = FB_ENV_RE.match(line)
            if env:
                env_lines.append(env.group(1))
            start = FB_START_RE.match(line)
            if start and current is None:
                token = start.group(1)
                if token in known:
                    current = token
                    buffer = []
                continue
            done = FB_DONE_RE.match(line)
            if done and done.group(1) == current:
                text = "\n".join(buffer) + "\n"
                match = IO_SUMMARY_RE.search(text)
                summary = None
                if match:
                    summary = {
                        "ops": int(match.group(1)),
                        "ops_per_s": float(match.group(2)),
                        "rd": int(match.group(3)),
                        "wr": int(match.group(4)),
                        "mb_per_s": float(match.group(5)),
                        "ms_per_op": float(match.group(6)),
                    }
                segments[current] = {
                    "text": text,
                    "rc": done.group(2),
                    "status": done.group(3) or "",
                    "summary": summary,
                }
                current = None
                buffer = []
                continue
            if current is not None:
                buffer.append(line)

    return segments, env_lines


def write_segments(segments: dict[str, dict], out_dir: Path) -> None:
    for name, seg in segments.items():
        path = out_dir / f"linux-filebench-{name}.log"
        path.write_text(seg["text"])


def io_summary_of(path: Path) -> dict | None:
    if not path.is_file():
        return None
    match = None
    for line in path.read_text(errors="replace").splitlines():
        found = IO_SUMMARY_RE.search(line)
        if found:
            match = found
    if match is None:
        return None
    return {
        "ops": int(match.group(1)),
        "ops_per_s": float(match.group(2)),
        "mb_per_s": float(match.group(5)),
        "ms_per_op": float(match.group(6)),
    }


def ratio(xk: float | None, lx: float | None) -> str:
    if not xk or not lx:
        return "-"
    return f"{xk / lx:.2f}x"


def compare(segments: dict[str, dict], workloads: list[str], out_dir: Path) -> str:
    lines: list[str] = []
    header = (
        f"{'WORKLOAD':<20} {'X-KERNEL ops/s':>15} {'LINUX ops/s':>13} {'ops比':>8}"
        f" {'X-KERNEL mb/s':>14} {'LINUX mb/s':>11} {'mb/s比':>8}"
    )
    lines.append(header)
    lines.append("-" * len(header))
    for name in workloads:
        seg = segments.get(name)
        lx = seg["summary"] if seg else None
        xk = io_summary_of(RESULTS / f"guest-filebench-{name}.log")
        xk_ops = f"{xk['ops_per_s']:.1f}" if xk else "-"
        lx_ops = f"{lx['ops_per_s']:.1f}" if lx else ("-" if seg is None else "NO_RESULT")
        xk_mb = f"{xk['mb_per_s']:.1f}" if xk else "-"
        lx_mb = f"{lx['mb_per_s']:.1f}" if lx else ("-" if seg is None else "NO_RESULT")
        lines.append(
            f"{name:<20} {xk_ops:>15} {lx_ops:>13} "
            f"{ratio(xk['ops_per_s'] if xk else None, lx['ops_per_s'] if lx else None):>8}"
            f" {xk_mb:>14} {lx_mb:>11} "
            f"{ratio(xk['mb_per_s'] if xk else None, lx['mb_per_s'] if lx else None):>8}"
        )
    lines.append("")
    lines.append("比值 = X-Kernel / Linux；>1 表示 X-Kernel 更快。")
    lines.append("X-Kernel 数据源：test/results/guest-filebench-*.log")
    table = "\n".join(lines)
    (out_dir / "comparison.txt").write_text(table + "\n")
    return table


def main() -> None:
    args = parse_args()
    arch = resolve_arch(args.arch)
    workloads = args.workloads or DEFAULT_WORKLOADS
    unknown = [w for w in workloads if w not in DEFAULT_WORKLOADS]
    if unknown:
        raise SystemExit(f"未知 workload：{', '.join(unknown)}（可选：{', '.join(DEFAULT_WORKLOADS)}）")

    out_dir = args.out or DEFAULT_OUT / arch
    out_dir.mkdir(parents=True, exist_ok=True)

    if args.compare_only:
        serial_log = args.serial_log or out_dir / "serial.log"
        require_file(serial_log, "serial.log")
        segments, env_lines = parse_serial(serial_log, workloads)
        write_segments(segments, out_dir)
        for line in env_lines:
            log(f"guest env: {line}")
        print(compare(segments, workloads, out_dir))
        return

    kernel = args.kernel or DEFAULT_KERNEL
    rootfs = args.rootfs or DEFAULT_ROOTFS
    fb_bin = args.fb_bin or DEFAULT_FB_BIN
    driver = HERE / "drive-linux.sh"
    for path, label in [
        (kernel, "Linux kernel"),
        (rootfs, "Linux rootfs"),
        (fb_bin, "filebench 静态二进制"),
        (driver, "drive-linux.sh"),
    ]:
        require_file(path, label)

    profile = resolve_qemu_profile(arch)
    if profile.accel != "kvm" and not args.allow_tcg:
        raise SystemExit(
            "QEMU 加速方式是 "
            f"{profile.accel}，跑出来的数字不能和 X-Kernel 的 KVM 结果对比。\n"
            "请用：LINUX_QEMU_ACCEL=kvm python3 run-filebench-linux.py\n"
            "（只想验证流程可以加 --allow-tcg）"
        )

    disk = out_dir / f"rootfs-{arch}.img"
    hostfwd_port = int(os.environ.get("HOSTFWD_PORT") or find_free_port())
    initrd = out_dir / "linux-filebench-initramfs.cpio.gz"
    qemu_cmd = qemu_command(arch, kernel, disk, hostfwd_port, initrd, profile)

    log(f"arch={arch}")
    log(f"kernel={kernel}")
    log(f"rootfs={rootfs}")
    log(f"filebench={fb_bin}")
    log(f"profile={json.dumps(profile.as_dict(), sort_keys=True)}")
    log(f"workloads={' '.join(workloads)}")
    log(f"qemu={' '.join(shlex.quote(arg) for arg in qemu_cmd)}")

    if args.print_cmd:
        print("\n注入清单（源 -> guest 路径）：")
        with tempfile.TemporaryDirectory(prefix="linux-filebench-") as td:
            init = build_guest_init(Path(td), workloads)
            for src, dest in collect_assets(workloads, fb_bin, driver, init):
                print(f"  {src} -> {dest}")
            print("\nguest init：")
            print(init.read_text())
        return

    # 输入指纹：证明两边跑的是同一批文件，事后核对用。
    fingerprint = {
        "arch": arch,
        "profile": profile.as_dict(),
        "kernel": str(kernel),
        "kernel_sha256": sha256_file(kernel),
        "rootfs": str(rootfs),
        "rootfs_sha256": sha256_file(rootfs),
        "filebench": str(fb_bin),
        "filebench_sha256": sha256_file(fb_bin),
        "driver_sha256": sha256_file(driver),
        "workloads": {
            name: sha256_file(HERE / "workloads" / f"{name}.f") for name in workloads
        },
        "qemu": qemu_cmd,
    }
    (out_dir / "run-info.json").write_text(json.dumps(fingerprint, indent=2) + "\n")
    log(f"run-info={out_dir / 'run-info.json'}")

    shutil.copyfile(rootfs, disk)
    log(f"rootfs 副本={disk}")
    built_initrd = build_initramfs(
        rootfs,
        kernel,
        out_dir,
        arch,
        guest_init_path=f"{GUEST_DIR}/init",
        initrd_name=initrd.name,
    )
    if built_initrd is None:
        disk.unlink(missing_ok=True)
        raise SystemExit(f"找不到内核模块 apk，无法构建 initramfs：{kernel.parent}")

    with tempfile.TemporaryDirectory(prefix="linux-filebench-") as td:
        init = build_guest_init(Path(td), workloads)
        inject_files(disk, collect_assets(workloads, fb_bin, driver, init))
    log("注入完成")

    serial_log = out_dir / "serial.log"
    try:
        exit_code = run_qemu(qemu_cmd, serial_log, args.timeout)
    finally:
        if not args.keep_rootfs:
            disk.unlink(missing_ok=True)

    segments, env_lines = parse_serial(serial_log, workloads)
    write_segments(segments, out_dir)
    for line in env_lines:
        log(f"guest env: {line}")
    missing = [w for w in workloads if w not in segments]
    if missing:
        log(f"没有结果的 workload：{', '.join(missing)}（看 {serial_log}）")
    print(compare(segments, workloads, out_dir))
    log(f"serial={serial_log}")
    log(f"per-workload 日志={out_dir}/linux-filebench-*.log")
    if exit_code != 0:
        raise SystemExit(f"guest 侧 drive-linux.sh 退出码 {exit_code}")


if __name__ == "__main__":
    main()
