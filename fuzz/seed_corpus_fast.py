#!/usr/bin/env python3
"""Generate seeds under /tmp, then install them into corpus/<entrypoint>/.

`seed_corpus.sh` is a thin wrapper around this script. Seeds are written on
a local tmpfs first so a slow USB/CIFS checkout is not hit once per file.

`seeds/` and `corpus/` are local run artifacts (gitignored). The committed
sources are `generate_seeds.py` plus in-tree fixtures (dtb, pkix, elf).
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

FUZZ = Path(__file__).resolve().parent
ROOT = FUZZ.parent


def copy_into(dst_dir: Path, src: Path) -> bool:
    if not src.is_file():
        return False
    dst_dir.mkdir(parents=True, exist_ok=True)
    dst = dst_dir / src.name
    # Atomic-ish replace works better than rm+cp on flaky mounts.
    tmp = dst.with_name(dst.name + ".tmp")
    try:
        shutil.copyfile(src, tmp)
        os.replace(tmp, dst)
        return True
    except OSError as exc:
        print(f"  warn: {src} -> {dst}: {exc}", file=sys.stderr)
        try:
            tmp.unlink(missing_ok=True)
        except OSError:
            pass
        return False


def copy_many(dst_dir: Path, paths: list[Path]) -> tuple[int, int]:
    ok = miss = 0
    for p in paths:
        if copy_into(dst_dir, p):
            ok += 1
        else:
            miss += 1
    return ok, miss


def glob_files(pattern: str, base: Path | None = None) -> list[Path]:
    root = base or FUZZ
    return sorted(p for p in root.glob(pattern) if p.is_file())


def main() -> int:
    os.chdir(FUZZ)
    stage = Path(tempfile.mkdtemp(prefix="x-kernel-fuzz-seeds."))
    print(f"==> generating seeds into {stage}", flush=True)
    env = os.environ.copy()
    env["FUZZ_SEED_DIR"] = str(stage)
    subprocess.check_call([sys.executable, str(FUZZ / "generate_seeds.py")], env=env)

    # Keep previously extracted large handover fixture if generator skipped it.
    hv = FUZZ / "seeds" / "xdice" / "handover_valid.bin"
    if hv.is_file() and hv.stat().st_size >= 64:
        dest = stage / "xdice" / "handover_valid.bin"
        if not dest.exists() or dest.stat().st_size < 64:
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(hv, dest)

    # Optional local cache only (gitignored); safe to skip on slow mounts.
    print("==> syncing stage -> seeds/ (local cache, best-effort)", flush=True)
    seeds = FUZZ / "seeds"
    seeds.mkdir(parents=True, exist_ok=True)
    try:
        subprocess.call(
            ["cp", "-a", f"{stage}/.", f"{seeds}/"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except OSError:
        pass

    fdt_dtb = ROOT / "drivers" / "firmware" / "rs-fdtree" / "dtb"
    if not fdt_dtb.is_dir():
        fdt_dtb = ROOT / "drivers" / "platform" / "rs-fdtree" / "dtb"
    if not fdt_dtb.is_dir():
        fdt_dtb = ROOT / "drivers" / "rs-fdtree" / "dtb"
    pkix = ROOT / "tee" / "tee_crypto" / "tests" / "fixtures" / "pkix"
    pkix_pc = pkix / "policy-checks"
    elf_tests = ROOT / "boot" / "kernel_elf_parser" / "tests"

    plans: dict[str, list[Path]] = {
        "fdt_parse": [
            fdt_dtb / "test.dtb",
            fdt_dtb / "crosvm.dtb",
            *glob_files("fdt/*.bin", stage),
        ],
        "fdt_typed_helpers": [
            fdt_dtb / "test.dtb",
            fdt_dtb / "crosvm.dtb",
            *glob_files("fdt/*.bin", stage),
        ],
        "fdt_property_walk": [
            fdt_dtb / "test.dtb",
            fdt_dtb / "crosvm.dtb",
            *glob_files("fdt/*.bin", stage),
        ],
        "user_elf_parse": [
            elf_tests / "elf_static",
            elf_tests / "ld-linux-x86-64.so.2",
            *glob_files("elf/*.bin", stage),
        ],
        "kernel_elf_parse": [
            elf_tests / "elf_static",
            elf_tests / "ld-linux-x86-64.so.2",
            *glob_files("elf/*.bin", stage),
        ],
        "kbpf_vm_run": glob_files("kbpf/*.bin", stage),
        "firmware_handoff_memmap": glob_files("firmware_handoff/*.bin", stage),
        "fs9p_path": glob_files("fs9p/path_*.txt", stage),
        "fs9p_dirent": glob_files("fs9p/dirent_*.bin", stage),
        "fs9p_msg": [
            *glob_files("fs9p/msg_*.bin", stage),
            stage / "fs9p" / "dirent_l_dot.bin",
            stage / "fs9p" / "dirent_l_chain_types.bin",
        ],
        "tee_sm2_sec1": [
            stage / "tee" / "sm2_generator.sec1",
            stage / "tee" / "sm2_truncated.sec1",
            stage / "tee" / "sm2_bad_prefix.sec1",
            stage / "tee" / "sm2_compressed_xonly.sec1",
            stage / "tee" / "sm2_uncompressed_zeros.sec1",
            stage / "tee" / "sm2_sec1_priv.der",
        ],
        "tee_sm2_pkcs8": [
            stage / "tee" / "sm2_pkcs8.der",
            stage / "tee" / "sm2_pkcs8_b.der",
            stage / "tee" / "sm2_pkcs8_corrupt.der",
            stage / "tee" / "sm2_pkcs8_trunc.der",
            stage / "tee" / "sm2_pkcs8_wrong_curve.der",
            stage / "tee" / "tiny_int.der",
            stage / "tee" / "empty_seq.der",
            stage / "tee" / "sm2_generator.sec1",
            stage / "tee" / "sm2_truncated.sec1",
        ],
        "tee_sm2_verify_sec1": [
            stage / "tee" / "sm2_verify_sec1.bin",
            stage / "tee" / "sm2_verify_sec1_longmsg.bin",
            stage / "tee" / "sm2_verify_sec1_empty_msg.bin",
            stage / "tee" / "sm2_verify_sec1_short_sig.bin",
            stage / "tee" / "sm2_generator.sec1",
        ],
        "tee_sm2_verify_digest_sec1": [
            stage / "tee" / "sm2_verify_digest_sec1.bin",
            stage / "tee" / "sm2_verify_digest_sec1_dersig.bin",
            stage / "tee" / "sm2_verify_digest_sec1_empty_sig.bin",
            stage / "tee" / "sm2_generator.sec1",
        ],
        "tee_rsa_pkcs1": [
            *glob_files("leaf-rsa*.der", pkix_pc),
            pkix_pc / "int-rsa2048.der",
            pkix / "rsa-pkcs1v15-sha256.der",
            pkix / "rsa-pkcs1v15-sha384.der",
            pkix / "rsa-pkcs1v15-sha512.der",
            stage / "tee" / "rsa2048_pkcs1.der",
            stage / "tee" / "tiny_int.der",
            stage / "tee" / "empty_seq.der",
        ],
        "tee_rsa_spki": [
            *glob_files("leaf-rsa*.der", pkix_pc),
            pkix_pc / "int-rsa2048.der",
            pkix / "rsa-pkcs1v15-sha256.der",
            stage / "tee" / "rsa2048_pkcs1.der",
            stage / "tee" / "tiny_int.der",
        ],
        "tee_rsa_pkcs8": [
            stage / "tee" / "rsa2048_pkcs8.der",
            stage / "tee" / "rsa2048_pkcs8_trunc.der",
            stage / "tee" / "rsa1024_pkcs8.der",
            pkix_pc / "int-rsa2048.der",
            pkix / "rsa-pkcs1v15-sha256.der",
            stage / "tee" / "tiny_int.der",
            stage / "tee" / "empty_seq.der",
            stage / "tee" / "sm2_truncated.sec1",
        ],
        "tee_rsa_pkcs1_priv": [
            stage / "tee" / "rsa2048_pkcs1.der",
            stage / "tee" / "rsa2048_pkcs8.der",
            pkix_pc / "int-rsa2048.der",
            pkix / "rsa-pkcs1v15-sha256.der",
            stage / "tee" / "tiny_int.der",
            stage / "tee" / "sm2_truncated.sec1",
        ],
        "tee_p256_spki": [
            *glob_files("leaf-p256*.der", pkix_pc),
            pkix_pc / "int-p256.der",
            pkix / "ec-p256-sha256.der",
            pkix / "ec-p384-sha384.der",
            stage / "tee" / "p256_sec1.der",
            stage / "tee" / "tiny_int.der",
        ],
        "tee_p256_pkcs8": [
            stage / "tee" / "p256_pkcs8.der",
            stage / "tee" / "p256_pkcs8_trunc.der",
            stage / "tee" / "p256_sec1.der",
            pkix_pc / "int-p256.der",
            pkix / "ec-p256-sha256.der",
            stage / "tee" / "tiny_int.der",
            stage / "tee" / "empty_seq.der",
            stage / "tee" / "sm2_truncated.sec1",
        ],
        "tee_ed25519_verify": [
            stage / "tee" / "ed25519_verify.bin",
            stage / "tee" / "ed25519_verify_empty_msg.bin",
            stage / "tee" / "ed25519_verify_long.bin",
            stage / "tee" / "ed25519_verify_real.bin",
            stage / "tee" / "ed25519_verify_min.bin",
        ],
        "tee_ed25519_verify_variant": [
            stage / "tee" / "ed25519_verify_variant.bin",
            stage / "tee" / "ed25519_verify_variant_prehash.bin",
            stage / "tee" / "ed25519_verify_variant_longctx.bin",
            stage / "tee" / "ed25519_verify_variant_empty_ctx.bin",
            stage / "tee" / "ed25519_verify_variant_prehash_long.bin",
        ],
        "tee_bignum_from_bytes": glob_files("tee/bignum_*.bin", stage),
        "tee_bigint_from_bytes": glob_files("tee/bigint_*.bin", stage),
        "tee_ecc_verify_p256": [
            stage / "tee" / "ecc_verify_p256.bin",
            stage / "tee" / "ecc_verify_p256_raw.bin",
            stage / "tee" / "ecc_verify_p256_short.bin",
            stage / "tee" / "ecc_verify_p256_min.bin",
            stage / "tee" / "ecc_verify_p256_long_der.bin",
        ],
        "tee_pkix_cert_der": [
            *glob_files("leaf-*.der", pkix_pc),
            *glob_files("*.der", pkix_pc),
            *glob_files("*.der", pkix),
            *glob_files("*.der", pkix / "anchor-nc"),
            stage / "tee" / "tiny_int.der",
            stage / "tee" / "empty_seq.der",
            stage / "tee" / "rsa2048_pkcs1.der",
            stage / "tee" / "p256_pkcs8.der",
        ],
        "build_info_decode": glob_files("build_info/*.bin", stage),
        "xdice_cbor_read": [
            *glob_files("xdice/cbor_*.bin", stage),
            stage / "xdice" / "handover_two_cdi.bin",
            stage / "xdice" / "handover_extra_key.bin",
            stage / "xdice" / "handover_wrong_types.bin",
        ],
        "xdice_handover_parse": [
            *glob_files("xdice/handover_*.bin", stage),
            stage / "xdice" / "cbor_map_empty.bin",
            stage / "xdice" / "cbor_map_many.bin",
            stage / "xdice" / "cbor_false.bin",
        ],
    }

    print("==> installing corpus seeds", flush=True)
    total_ok = 0
    for ep, paths in plans.items():
        # de-dupe by basename (last wins)
        by_name: dict[str, Path] = {}
        for p in paths:
            by_name[p.name] = p
        ok, miss = copy_many(FUZZ / "corpus" / ep, list(by_name.values()))
        total_ok += ok
        print(f"  {ep}: +{ok} seeds" + (f" ({miss} missing)" if miss else ""), flush=True)

    shutil.rmtree(stage, ignore_errors=True)

    eps = [e["name"] for e in json.loads((FUZZ / "wfuzz.json").read_text())["fuzz"]["entrypoints"]]
    rows = []
    for ep in eps:
        d = FUZZ / "corpus" / ep
        files = [f for f in d.glob("*") if f.is_file()] if d.is_dir() else []
        rows.append((len(files), sum(f.stat().st_size for f in files), ep))
    rows.sort()
    print("\n==> corpus thickness summary", flush=True)
    print(f"{'n':>4} {'bytes':>8} entrypoint")
    for n, b, ep in rows:
        print(f"{n:4d} {b:8d} {ep}")
    print(f"\ntotal seeds files: {sum(n for n, _, _ in rows)} across {len(eps)} entrypoints")
    print(f"copied this run: {total_ok}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
