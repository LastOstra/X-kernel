#!/usr/bin/env python3
"""Generate binary fuzz corpus seeds for x-kernel harnesses."""

from __future__ import annotations

import os
import struct
from pathlib import Path

SEED_DIR = Path(
    os.environ.get("FUZZ_SEED_DIR")
    or (Path(__file__).resolve().parent / "seeds")
)

# Match `#[repr(C)] LinuxEfiBootMemmapHeader` on LP64:
# map_size:usize, desc_size:usize, desc_ver:u32, pad4, map_key:usize, buff_size:usize
EFI_BOOT_MEMMAP_HEADER_FMT = "<QQI4xQQ"
# UEFI EFI_MEMORY_DESCRIPTOR / `MemoryDescriptor` on LP64: u32 type + 4-byte pad + 4×u64.
EFI_MEMORY_DESCRIPTOR_SIZE = 40


def write(name: str, data: bytes) -> None:
    path = SEED_DIR / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    # Keep quiet by default — USB/CIFS mounts stall hard on chatty per-file prints.
    if os.environ.get("FUZZ_SEED_VERBOSE"):
        print(f"wrote {path} ({len(data)} bytes)")


def efi_descriptor(mem_type: int, phys: int, pages: int) -> bytes:
    return struct.pack("<I4xQQQQ", mem_type, phys, 0, pages, 0)


def efi_memmap(types: list[tuple[int, int, int]]) -> bytes:
    descs = b"".join(efi_descriptor(t, phys, pages) for t, phys, pages in types)
    header = struct.pack(
        EFI_BOOT_MEMMAP_HEADER_FMT,
        len(descs),
        EFI_MEMORY_DESCRIPTOR_SIZE,
        1,
        0,
        len(descs),
    )
    assert len(header) == 40, len(header)
    return header + descs


def sm2_generator_sec1() -> bytes:
    gx = bytes([
        0x32, 0xc4, 0xae, 0x2c, 0x1f, 0x19, 0x81, 0x19, 0x5f, 0x99, 0x04, 0x46, 0x6a, 0x39, 0xc9, 0x94,
        0x8f, 0xe3, 0x0b, 0xbf, 0xf2, 0x66, 0x0b, 0xe1, 0x71, 0x5a, 0x45, 0x89, 0x33, 0x4c, 0x74, 0xc7,
    ])
    gy = bytes([
        0xbc, 0x37, 0x36, 0xa2, 0xf4, 0xf6, 0x77, 0x9c, 0x59, 0xbd, 0xce, 0xe3, 0x6b, 0x69, 0x21, 0x53,
        0xd0, 0xa9, 0x87, 0x7c, 0xc6, 0x2a, 0x47, 0x40, 0x02, 0xdf, 0x32, 0xe5, 0x21, 0x39, 0xf0, 0xa0,
    ])
    return b"\x04" + gx + gy


def insn(op: int, dst: int = 0, src: int = 0, off: int = 0, imm: int = 0) -> bytes:
    """Pack one classic eBPF instruction (little-endian)."""
    return bytes(
        [
            op & 0xFF,
            ((src & 0xF) << 4) | (dst & 0xF),
            off & 0xFF,
            (off >> 8) & 0xFF,
            imm & 0xFF,
            (imm >> 8) & 0xFF,
            (imm >> 16) & 0xFF,
            (imm >> 24) & 0xFF,
        ]
    )


def kbpf_programs() -> dict[str, bytes]:
    exit_insn = insn(0x95)
    return {
        "kbpf/mov_exit42.bin": insn(0xB7, imm=0x2A) + exit_insn,
        "kbpf/add64_reg.bin": (
            insn(0xB7, dst=1, imm=0x0C)
            + insn(0xB7, imm=0x1E)
            + insn(0x0F, dst=0, src=1)
            + exit_insn
        ),
        "kbpf/add64_imm.bin": insn(0xB7, imm=0x28) + insn(0x07, imm=2) + exit_insn,
        "kbpf/loop_sum.bin": (
            insn(0xB7, imm=0)
            + insn(0xB7, dst=1, imm=1)
            + insn(0x0F, dst=0, src=1)
            + insn(0x07, dst=1, imm=1)
            + insn(0x15, dst=1, off=1, imm=6)
            + insn(0x05, off=-4)
            + exit_insn
        ),
        "kbpf/jump_oob.bin": insn(0x05, off=5) + exit_insn,
        "kbpf/call_helper.bin": insn(0x85, imm=1) + exit_insn,
        "kbpf/call_trace_printk.bin": insn(0x85, imm=6) + exit_insn,
        "kbpf/call_unknown_helper.bin": insn(0x85, imm=0x7FFF) + exit_insn,
        "kbpf/unknown_opcode.bin": insn(0xFF),
        # ALU32 + exit
        "kbpf/alu32_exit.bin": insn(0xB4, imm=7) + exit_insn,
        # empty / truncated insn
        "kbpf/truncated.bin": bytes([0xB7, 0x00, 0x00, 0x00]),
        "kbpf/empty.bin": b"",
        # mov32 + lsh + exit
        "kbpf/lsh_exit.bin": insn(0xB4, imm=1) + insn(0x64, imm=4) + exit_insn,
        # ja +0 then exit (fallthrough)
        "kbpf/ja_zero.bin": insn(0x05, off=0) + exit_insn,
        # ldxdw from stack-ish offset then exit (likely fault path)
        "kbpf/ldxdw.bin": insn(0x79, dst=0, src=1, off=-8) + exit_insn,
        # many exits (padding for mutation)
        "kbpf/multi_exit.bin": exit_insn * 8,
        # mov64 reg + exit
        "kbpf/mov64_reg.bin": (
            insn(0xB7, dst=1, imm=9) + insn(0xBF, dst=0, src=1) + exit_insn
        ),
        # stack store/load path: mov r10-ish via r1=imm then stx/ldx
        "kbpf/stx_ldx_stack.bin": (
            insn(0xB7, dst=1, imm=0x41)
            + insn(0x73, dst=10, src=1, off=-1)  # stxb [r10-1], r1
            + insn(0x71, dst=0, src=10, off=-1)  # ldxb r0, [r10-1]
            + exit_insn
        ),
        "kbpf/stw_ldxw.bin": (
            insn(0xB7, imm=0x11223344)
            + insn(0x62, dst=10, off=-4, imm=0x55667788)  # stw
            + insn(0x61, dst=0, src=10, off=-4)  # ldxw
            + exit_insn
        ),
        "kbpf/stdw_ldxdw.bin": (
            insn(0x7A, dst=10, off=-8, imm=0x99)  # stdw imm
            + insn(0x79, dst=0, src=10, off=-8)
            + exit_insn
        ),
        "kbpf/sth_ldxh.bin": (
            insn(0x6A, dst=10, off=-2, imm=0xABCD)
            + insn(0x69, dst=0, src=10, off=-2)
            + exit_insn
        ),
        "kbpf/stb_ldxb.bin": (
            insn(0x72, dst=10, off=-1, imm=0x7E)
            + insn(0x71, dst=0, src=10, off=-1)
            + exit_insn
        ),
        # lddw (two-slot) then exit
        "kbpf/lddw.bin": (
            insn(0x18, imm=0x11223344)  # lddw low
            + bytes([0x00, 0x00, 0x00, 0x00, 0x55, 0x66, 0x77, 0x88])  # high slot
            + exit_insn
        ),
        # lddw with pseudo map-value src marker
        "kbpf/lddw_map_value.bin": (
            bytes([0x18, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
            + bytes([0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
            + exit_insn
        ),
        # jeq taken / not taken
        "kbpf/jeq_taken.bin": (
            insn(0xB7, imm=5)
            + insn(0x15, off=1, imm=5)  # jeq r0,5 -> skip next
            + insn(0xB7, imm=0)  # skipped
            + exit_insn
        ),
        "kbpf/jeq_not_taken.bin": (
            insn(0xB7, imm=1)
            + insn(0x15, off=1, imm=5)
            + insn(0xB7, imm=0x2A)
            + exit_insn
        ),
        # ALU32 add/sub/mul/and/or/xor variety
        "kbpf/alu32_ops.bin": (
            insn(0xB4, imm=0x10)
            + insn(0x04, imm=3)  # add32
            + insn(0x14, imm=1)  # sub32
            + insn(0x24, imm=2)  # mul32
            + insn(0x54, imm=0xFF)  # and32
            + insn(0x44, imm=0x0F)  # or32
            + insn(0xA4, imm=0x55)  # xor32
            + exit_insn
        ),
        # limit-pressure loop (still exits via jeq)
        "kbpf/tight_loop.bin": (
            insn(0xB7, imm=0)
            + insn(0x07, imm=1)
            + insn(0x15, off=1, imm=200)
            + insn(0x05, off=-3)
            + exit_insn
        ),
        # only call (no exit) — error path
        "kbpf/call_no_exit.bin": insn(0x85, imm=1),
        # dangling lddw (missing second slot)
        "kbpf/lddw_truncated.bin": insn(0x18, imm=1),
    }


def build_info_descriptor(payload: bytes) -> bytes:
    """Minimal XKBUILD v1 descriptor matching kernel-image-metadata."""
    magic = b"XKBUILD\0"
    version = struct.pack("<H", 1)
    header_size = struct.pack("<H", 20)
    payload_len = struct.pack("<I", len(payload))
    crc = 0xFFFF_FFFF
    for byte in payload:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ 0xEDB88320 if crc & 1 else crc >> 1
    crc ^= 0xFFFF_FFFF
    header = magic + version + header_size + payload_len + struct.pack("<I", crc)
    assert len(header) == 20
    return header + payload


def cbor_bstr(data: bytes) -> bytes:
    n = len(data)
    if n < 24:
        return bytes([0x40 | n]) + data
    if n < 256:
        return bytes([0x58, n]) + data
    raise ValueError("bstr too long for seed helper")


def cbor_uint(n: int) -> bytes:
    if n < 24:
        return bytes([n])
    if n < 256:
        return bytes([0x18, n])
    if n < 65536:
        return bytes([0x19]) + n.to_bytes(2, "big")
    return bytes([0x1A]) + n.to_bytes(4, "big")


def cbor_nint(n: int) -> bytes:
    # encode -1-n as major type 1
    assert n < 0
    v = -1 - n
    if v < 24:
        return bytes([0x20 | v])
    if v < 256:
        return bytes([0x38, v])
    if v < 65536:
        return bytes([0x39]) + v.to_bytes(2, "big")
    if v < 2**32:
        return bytes([0x3A]) + v.to_bytes(4, "big")
    return bytes([0x3B]) + v.to_bytes(8, "big")


def cbor_tstr(s: str) -> bytes:
    data = s.encode()
    n = len(data)
    if n < 24:
        return bytes([0x60 | n]) + data
    if n < 256:
        return bytes([0x78, n]) + data
    return bytes([0x79]) + n.to_bytes(2, "big") + data


def der_len(n: int) -> bytes:
    if n < 0x80:
        return bytes([n])
    if n < 0x100:
        return bytes([0x81, n])
    return bytes([0x82, (n >> 8) & 0xFF, n & 0xFF])


def der_tlv(tag: int, body: bytes) -> bytes:
    return bytes([tag]) + der_len(len(body)) + body


def der_seq(*parts: bytes) -> bytes:
    return der_tlv(0x30, b"".join(parts))


def der_int(value: int) -> bytes:
    if value == 0:
        return der_tlv(0x02, b"\x00")
    raw = value.to_bytes((value.bit_length() + 7) // 8, "big")
    if raw[0] & 0x80:
        raw = b"\x00" + raw
    return der_tlv(0x02, raw)


def der_oid(arcs: list[int]) -> bytes:
    first = 40 * arcs[0] + arcs[1]
    body = bytearray([first])
    for arc in arcs[2:]:
        stack = [arc & 0x7F]
        arc >>= 7
        while arc:
            stack.append(0x80 | (arc & 0x7F))
            arc >>= 7
        body.extend(reversed(stack))
    return der_tlv(0x06, bytes(body))


def der_octets(data: bytes) -> bytes:
    return der_tlv(0x04, data)


def der_bitstring(data: bytes, unused_bits: int = 0) -> bytes:
    return der_tlv(0x03, bytes([unused_bits]) + data)


def der_algo(oid: bytes, params: bytes | None = None) -> bytes:
    if params is None:
        return der_seq(oid)
    return der_seq(oid, params)


def write_tee_der_fixtures() -> None:
    """Readable PKCS#8 / SPKI / PKCS#1 shaped seeds (replace nobody:600 fixtures)."""
    oid_ec = der_oid([1, 2, 840, 10045, 2, 1])
    oid_p256 = der_oid([1, 2, 840, 10045, 3, 1, 7])
    oid_sm2 = der_oid([1, 2, 156, 10197, 1, 301])
    oid_rsa = der_oid([1, 2, 840, 113549, 1, 1, 1])
    null = der_tlv(0x05, b"")

    # EC private key OCTET (SEC1): version || OCTET(scalar)
    def ec_priv_octets(scalar: bytes) -> bytes:
        return der_seq(der_int(1), der_octets(scalar))

    p256_scalar = b"\x01" + (b"\x11" * 31)
    sm2_scalar = b"\x02" + (b"\x22" * 31)

    write(
        "tee/p256_pkcs8.der",
        der_seq(
            der_int(0),
            der_algo(oid_ec, oid_p256),
            der_octets(ec_priv_octets(p256_scalar)),
        ),
    )
    write("tee/p256_pkcs8_trunc.der", der_seq(der_int(0), der_algo(oid_ec, oid_p256))[:20])
    write(
        "tee/p256_sec1.der",
        der_seq(der_int(1), der_octets(p256_scalar), der_tlv(0xA0, oid_p256)),
    )

    write(
        "tee/sm2_pkcs8.der",
        der_seq(
            der_int(0),
            der_algo(oid_ec, oid_sm2),
            der_octets(ec_priv_octets(sm2_scalar)),
        ),
    )
    write(
        "tee/sm2_pkcs8_b.der",
        der_seq(
            der_int(0),
            der_algo(oid_ec, oid_sm2),
            der_octets(ec_priv_octets(b"\x03" + (b"\x33" * 31))),
        ),
    )
    corrupt = bytearray(
        der_seq(
            der_int(0),
            der_algo(oid_ec, oid_sm2),
            der_octets(ec_priv_octets(sm2_scalar)),
        )
    )
    if len(corrupt) > 10:
        corrupt[10] ^= 0xFF
    write("tee/sm2_pkcs8_corrupt.der", bytes(corrupt))
    write("tee/sm2_pkcs8_trunc.der", der_seq(der_int(0)) + b"\x30\x0a")
    write(
        "tee/sm2_pkcs8_wrong_curve.der",
        der_seq(
            der_int(0),
            der_algo(oid_ec, oid_p256),  # P-256 OID on SM2-shaped key
            der_octets(ec_priv_octets(sm2_scalar)),
        ),
    )
    write(
        "tee/sm2_sec1_priv.der",
        der_seq(der_int(1), der_octets(sm2_scalar), der_tlv(0xA0, oid_sm2)),
    )

    # Minimal RSA PKCS#1 public (n,e) and PKCS#8 wrapper
    n_bytes = b"\x00" + (b"\xab" * 128)  # 1024-bit-ish
    e_bytes = b"\x01\x00\x01"
    rsa_pkcs1 = der_seq(der_tlv(0x02, n_bytes), der_tlv(0x02, e_bytes))
    write("tee/rsa2048_pkcs1.der", rsa_pkcs1)
    write(
        "tee/rsa1024_pkcs8.der",
        der_seq(
            der_int(0),
            der_algo(oid_rsa, null),
            der_octets(
                der_seq(
                    der_int(0),
                    der_tlv(0x02, n_bytes),
                    der_tlv(0x02, e_bytes),
                    der_tlv(0x02, b"\x01"),  # d stub
                    der_tlv(0x02, b"\x02"),
                    der_tlv(0x02, b"\x03"),
                    der_tlv(0x02, b"\x04"),
                    der_tlv(0x02, b"\x05"),
                    der_tlv(0x02, b"\x06"),
                )
            ),
        ),
    )
    write(
        "tee/rsa2048_pkcs8.der",
        der_seq(
            der_int(0),
            der_algo(oid_rsa, null),
            der_octets(
                der_seq(
                    der_int(0),
                    der_tlv(0x02, b"\x00" + (b"\xcd" * 256)),
                    der_tlv(0x02, e_bytes),
                    der_tlv(0x02, b"\x01" + (b"\x11" * 256)),
                    der_tlv(0x02, b"\x02" + (b"\x22" * 128)),
                    der_tlv(0x02, b"\x03" + (b"\x33" * 128)),
                    der_tlv(0x02, b"\x04" + (b"\x44" * 128)),
                    der_tlv(0x02, b"\x05" + (b"\x55" * 128)),
                    der_tlv(0x02, b"\x06" + (b"\x66" * 128)),
                )
            ),
        ),
    )
    write("tee/rsa2048_pkcs8_trunc.der", der_seq(der_int(0), der_algo(oid_rsa, null))[:40])
    write("tee/empty_seq.der", der_seq())
    write("tee/tiny_int.der", der_int(1))

    # Real-layout-ish ed25519 verify seed (pk||sig||msg) — not cryptographically valid
    write(
        "tee/ed25519_verify_real.bin",
        (b"\x9d" * 32) + (b"\x1a" * 64) + b"ed25519-realish",
    )


def xdice_handover_two_cdi(attest: bytes, seal: bytes) -> bytes:
    """Minimal Android DICE handover map with labels 1 and 2."""
    assert len(attest) == 32 and len(seal) == 32
    return (
        bytes([0xA2])
        + cbor_uint(1)
        + cbor_bstr(attest)
        + cbor_uint(2)
        + cbor_bstr(seal)
    )


def fs9p_qid(type_: int = 0, version: int = 1, path: int = 2) -> bytes:
    return (
        bytes([type_ & 0xFF])
        + struct.pack("<I", version)
        + struct.pack("<Q", path)
    )


def fs9p_str(s: str) -> bytes:
    b = s.encode()
    return struct.pack("<H", len(b)) + b


def fs9p_dirent_l(name: str, entry_offset: int = 0, entry_type: int = 0) -> bytes:
    """9P2000.L Rreaddir entry (qid + offset + type + name)."""
    return fs9p_qid() + struct.pack("<Q", entry_offset) + bytes([entry_type]) + fs9p_str(name)


def main() -> None:
    write_tee_der_fixtures()

    write(
        "firmware_handoff/efi_memmap.bin",
        efi_memmap([(7, 0x1000, 2), (9, 0x8000, 3)]),
    )
    write(
        "firmware_handoff/efi_memmap_mixed.bin",
        efi_memmap([
            (7, 0x1000, 4),
            (9, 0x9000, 2),
            (10, 0xA000, 1),
            (11, 0xF000_0000, 16),
            (14, 0xB000, 8),
        ]),
    )
    write("firmware_handoff/efi_memmap_empty.bin", efi_memmap([]))
    write(
        "firmware_handoff/efi_memmap_single.bin",
        efi_memmap([(7, 0x0, 1)]),
    )

    write("tee/sm2_generator.sec1", sm2_generator_sec1())
    write("tee/sm2_truncated.sec1", sm2_generator_sec1()[:20])
    write("tee/sm2_bad_prefix.sec1", b"\x02" + sm2_generator_sec1()[1:])
    write(
        "tee/sm2_verify_sec1.bin",
        sm2_generator_sec1() + (b"\x00" * 64) + b"fuzz-sm2-msg",
    )
    write(
        "tee/sm2_verify_sec1_longmsg.bin",
        sm2_generator_sec1() + (b"\x11" * 64) + (b"m" * 256),
    )
    write(
        "tee/sm2_verify_digest_sec1.bin",
        sm2_generator_sec1() + (b"\xab" * 32) + (b"\x00" * 8),
    )
    write(
        "tee/sm2_verify_digest_sec1_dersig.bin",
        sm2_generator_sec1()
        + (b"\xcd" * 32)
        + b"\x30\x44\x02\x20"
        + (b"\x01" * 32)
        + b"\x02\x20"
        + (b"\x02" * 32),
    )

    write("tee/bignum_small.bin", b"\x01\x02\x03\x04")
    write("tee/bignum_one.bin", b"\x01")
    write("tee/bignum_zeros.bin", b"\x00" * 16)
    write("tee/bignum_long.bin", b"\xff" * 64)
    write("tee/bigint_signed.bin", b"\x01" + b"\x01\x02\x03\x04")
    write("tee/bigint_neg.bin", b"\x01" + b"\xff\xfe\xfd")
    write("tee/bigint_pos_zero.bin", b"\x00" + b"\x00")
    write("tee/bigint_long.bin", b"\x01" + (b"\x7f" * 48))

    write("tee/ed25519_verify.bin", (b"\x11" * 32) + (b"\x22" * 64) + b"ed25519-msg")
    write("tee/ed25519_verify_empty_msg.bin", (b"\x33" * 32) + (b"\x44" * 64))
    write(
        "tee/ed25519_verify_long.bin",
        (b"\x55" * 32) + (b"\x66" * 64) + (b"x" * 512),
    )
    write(
        "tee/ed25519_verify_variant.bin",
        (b"\x11" * 32) + (b"\x22" * 64) + b"\x00\x03ctx" + b"msg",
    )
    write(
        "tee/ed25519_verify_variant_prehash.bin",
        (b"\xaa" * 32) + (b"\xbb" * 64) + b"\x01\x00" + b"prehash-msg",
    )
    write(
        "tee/ed25519_verify_variant_longctx.bin",
        (b"\xcc" * 32) + (b"\xdd" * 64) + bytes([0x00, 255]) + (b"c" * 255) + b"m",
    )

    # secret[32] || digest[32] || signature...; secret[0] LSB selects Der(0)/Raw(1).
    # Use small valid scalars so ecc_public_from_private_bytes succeeds.
    _ecc_secret_der = (b"\x00" * 31) + b"\x01"
    _ecc_secret_raw = (b"\x01" + b"\x00" * 30) + b"\x02"
    write(
        "tee/ecc_verify_p256.bin",
        _ecc_secret_der + (b"\x33" * 32) + b"\x30\x06\x02\x01\x00\x02\x01\x00",
    )
    write(
        "tee/ecc_verify_p256_raw.bin",
        _ecc_secret_raw + (b"\x03" * 32) + (b"\x04" * 64),
    )
    write(
        "tee/ecc_verify_p256_short.bin",
        _ecc_secret_der + (b"\x03" * 32) + b"\x30\x00",
    )

    def pad_build_info(raw: bytes, size: int = 1024) -> bytes:
        out = bytearray(size)
        out[: len(raw)] = raw
        return bytes(out)

    write("build_info/valid.bin", pad_build_info(build_info_descriptor(b"x-kernel-fuzz-build")))
    write("build_info/empty_payload.bin", pad_build_info(build_info_descriptor(b"")))
    write(
        "build_info/multiline.bin",
        pad_build_info(build_info_descriptor(b"arch = aarch64\nplatform = kplat\n")),
    )
    write("build_info/bad_magic.bin", pad_build_info(b"BADMAGIC" + b"\x00" * 12))
    write("build_info/truncated.bin", build_info_descriptor(b"payload")[:10])
    bad_crc = bytearray(build_info_descriptor(b"crc-check"))
    bad_crc[16:20] = b"\xff\xff\xff\xff"
    write("build_info/bad_crc.bin", pad_build_info(bytes(bad_crc)))
    write(
        "build_info/long_payload.bin",
        pad_build_info(build_info_descriptor(("k=v\n" * 40).encode())),
    )
    # CBOR variety for xdice_cbor_read
    write("xdice/cbor_uint.bin", cbor_uint(42))
    write("xdice/cbor_uint_big.bin", cbor_uint(1_000_000))
    write("xdice/cbor_bstr.bin", cbor_bstr(bytes([1, 2, 3])))
    write("xdice/cbor_bstr_empty.bin", cbor_bstr(b""))
    write("xdice/cbor_tstr.bin", cbor_tstr("dice"))
    write("xdice/cbor_nint.bin", cbor_nint(-70002))
    write("xdice/cbor_map_empty.bin", bytes([0xA0]))
    write(
        "xdice/cbor_map_nested.bin",
        bytes([0xA1]) + cbor_uint(1) + bytes([0xA1]) + cbor_uint(2) + cbor_uint(3),
    )
    write(
        "xdice/cbor_array.bin",
        bytes([0x83]) + cbor_uint(1) + cbor_uint(2) + cbor_bstr(b"ab"),
    )
    write("xdice/cbor_tag.bin", bytes([0xD8, 0x18]) + cbor_uint(7))  # tag(24)(7)
    write("xdice/cbor_null.bin", bytes([0xF6]))

    # Minimal valid 2-CDI handover + optional copy of fixture if present
    write(
        "xdice/handover_two_cdi.bin",
        xdice_handover_two_cdi(b"\x11" * 32, b"\x22" * 32),
    )
    write(
        "xdice/handover_wrong_len.bin",
        bytes([0xA2]) + cbor_uint(1) + cbor_bstr(b"short") + cbor_uint(2) + cbor_bstr(b"x" * 32),
    )
    fixture = SEED_DIR / "xdice" / "handover_valid.bin"
    if not fixture.exists() or fixture.stat().st_size < 64:
        # Keep a non-empty placeholder; prefer previously extracted fixture.
        write("xdice/handover_valid.bin", xdice_handover_two_cdi(b"\xaa" * 32, b"\xbb" * 32))

    for name, data in kbpf_programs().items():
        write(name, data)

    write("fs9p/path_simple.txt", b"a/b/c")
    write("fs9p/path_dotdot.txt", b"foo/../bar")
    write("fs9p/path_root.txt", b"/")
    write("fs9p/path_abs_deep.txt", b"/usr/local/bin/app")
    write("fs9p/path_trailing.txt", b"dir/")
    write("fs9p/path_dots.txt", b"././.")
    write("fs9p/path_empty.txt", b"")
    write("fs9p/path_unicode.txt", "目录/子".encode())

    write("fs9p/dirent_dot.bin", fs9p_dirent_l("."))
    write(
        "fs9p/dirent_chain.bin",
        fs9p_dirent_l(".") + fs9p_dirent_l("..") + fs9p_dirent_l("file.txt"),
    )
    write(
        "fs9p/dirent_l_dot.bin",
        fs9p_dirent_l(".", 0) + fs9p_dirent_l("..", 1) + fs9p_dirent_l("readme", 2),
    )
    write("fs9p/dirent_l_single.bin", fs9p_dirent_l("only", 42, 0x80))

    write(
        "fs9p/msg_qid_str.bin",
        fs9p_qid(0x80, 7, 99) + fs9p_str("hello") + fs9p_qid() + fs9p_str("world"),
    )
    write(
        "fs9p/msg_mixed.bin",
        bytes([1, 2])
        + struct.pack("<H", 3)
        + struct.pack("<I", 4)
        + struct.pack("<Q", 5)
        + fs9p_str("x")
        + fs9p_qid(),
    )
    write("fs9p/msg_short.bin", b"\x00\x01")

    # --- deeper coverage seeds ---
    # EFI memmap: bad sizes / versions / type sweep / truncated headers
    _dsz = EFI_MEMORY_DESCRIPTOR_SIZE
    write(
        "firmware_handoff/efi_memmap_bad_desc_size.bin",
        struct.pack(EFI_BOOT_MEMMAP_HEADER_FMT, _dsz, 16, 1, 0, _dsz) + (b"\x00" * _dsz),
    )
    write(
        "firmware_handoff/efi_memmap_bad_ver.bin",
        struct.pack(EFI_BOOT_MEMMAP_HEADER_FMT, _dsz, _dsz, 99, 0, _dsz)
        + efi_descriptor(7, 0, 1),
    )
    write(
        "firmware_handoff/efi_memmap_trunc_hdr.bin",
        struct.pack("<QQI", _dsz, _dsz, 1),
    )
    write(
        "firmware_handoff/efi_memmap_claim_oob.bin",
        # map_size larger than remaining bytes — harness rejects before from_ptr
        struct.pack(EFI_BOOT_MEMMAP_HEADER_FMT, 0x1000, _dsz, 1, 0, 0x1000)
        + (b"\x00" * _dsz),
    )
    write(
        "firmware_handoff/efi_memmap_typesweep.bin",
        efi_memmap([(t, 0x1000 * (t + 1), 1) for t in range(0, 16)]),
    )
    write(
        "firmware_handoff/efi_memmap_zero_desc.bin",
        struct.pack(EFI_BOOT_MEMMAP_HEADER_FMT, 0, _dsz, 1, 0, 0),
    )
    write(
        "firmware_handoff/efi_memmap_unaligned_map.bin",
        # map_size (40) is not a multiple of the declared 48-byte desc_size stride
        struct.pack(EFI_BOOT_MEMMAP_HEADER_FMT, 40, 48, 1, 0, 40) + (b"\xab" * 40),
    )

    # fs9p paths: separators, long components, nul-ish / odd UTF-8
    write("fs9p/path_double_slash.txt", b"a//b///c")
    write("fs9p/path_many_dotdot.txt", b"a/b/../../c/../d")
    write("fs9p/path_long_comp.txt", ("x" * 255 + "/y").encode())
    write("fs9p/path_very_deep.txt", ("/".join(f"d{i}" for i in range(40))).encode())
    write("fs9p/path_spaces.txt", b"foo bar/baz qux")
    write("fs9p/path_only_dots.txt", b"..")
    write("fs9p/path_hidden.txt", b".config/../.git")
    write("fs9p/path_nul_mid.txt", b"a\x00b/c")
    write("fs9p/path_backslash.txt", b"a\\b\\c")

    # dirent (9P2000.L): long-but-valid name, empty name, oversized name-length claim
    write("fs9p/dirent_longname.bin", fs9p_dirent_l("n" * 200))
    write("fs9p/dirent_empty_name.bin", fs9p_dirent_l(""))
    write(
        "fs9p/dirent_bad_size.bin",
        fs9p_qid()
        + struct.pack("<Q", 0)
        + bytes([0])
        + struct.pack("<H", 0xFFFF)
        + b"\x00" * 16,
    )
    write(
        "fs9p/dirent_l_chain_types.bin",
        fs9p_dirent_l(".", 0, 0x80)
        + fs9p_dirent_l("..", 1, 0x80)
        + fs9p_dirent_l("file", 2, 0)
        + fs9p_dirent_l("link", 3, 0xA0)
        + fs9p_dirent_l("", 4, 0),
    )
    write(
        "fs9p/dirent_l_trunc.bin",
        fs9p_qid() + struct.pack("<Q", 0) + bytes([0]) + struct.pack("<H", 10),
    )

    # msg: claimed long string, nested qid/str stress, zero-len str
    write(
        "fs9p/msg_long_str.bin",
        fs9p_str("s" * 300) + fs9p_qid(1, 2, 3),
    )
    write(
        "fs9p/msg_zero_str.bin",
        fs9p_str("") + fs9p_qid() + fs9p_str("ok"),
    )
    write(
        "fs9p/msg_str_oob_len.bin",
        struct.pack("<H", 0x4000) + b"abc",
    )
    write(
        "fs9p/msg_qid_only.bin",
        fs9p_qid(0xFF, 0xFFFFFFFF, 0x0123456789ABCDEF),
    )
    write(
        "fs9p/msg_repeat.bin",
        (fs9p_qid() + fs9p_str("n")) * 16,
    )

    # CBOR deeper types for xdice_cbor_read
    write("xdice/cbor_false.bin", bytes([0xF4]))
    write("xdice/cbor_true.bin", bytes([0xF5]))
    write("xdice/cbor_undefined.bin", bytes([0xF7]))
    write("xdice/cbor_float16.bin", bytes([0xF9, 0x3C, 0x00]))  # 1.0
    write("xdice/cbor_float32.bin", bytes([0xFA, 0x3F, 0x80, 0x00, 0x00]))
    write("xdice/cbor_float64.bin", bytes([0xFB]) + struct.pack(">d", 1.5))
    write("xdice/cbor_uint64.bin", bytes([0x1B]) + (2**40).to_bytes(8, "big"))
    write("xdice/cbor_nint64.bin", bytes([0x3B]) + (2**40).to_bytes(8, "big"))
    write("xdice/cbor_bstr_long.bin", cbor_bstr(bytes(range(200))))
    write("xdice/cbor_tstr_long.bin", cbor_tstr("d" * 180))
    write(
        "xdice/cbor_array_deep.bin",
        bytes([0x81]) * 8 + cbor_uint(1),
    )
    write(
        "xdice/cbor_map_many.bin",
        bytes([0xA5])
        + b"".join(cbor_uint(i) + cbor_bstr(bytes([i])) for i in range(5)),
    )
    write(
        "xdice/cbor_tag_dice.bin",
        bytes([0xD8, 0x18]) + cbor_bstr(b"nested-cbor"),
    )
    write("xdice/cbor_indef_array.bin", bytes([0x9F, 0x01, 0x02, 0xFF]))
    write("xdice/cbor_indef_map.bin", bytes([0xBF, 0x01, 0x02, 0xFF]))
    write("xdice/cbor_indef_bstr.bin", bytes([0x5F, 0x41, 0x61, 0x41, 0x62, 0xFF]))
    write("xdice/cbor_simple_unassigned.bin", bytes([0xF8, 0x20]))
    write("xdice/cbor_garbage_tail.bin", cbor_uint(1) + b"\xFF\xFE\xFD")

    # handover variants
    write(
        "xdice/handover_only_attest.bin",
        bytes([0xA1]) + cbor_uint(1) + cbor_bstr(b"\x11" * 32),
    )
    write(
        "xdice/handover_extra_key.bin",
        bytes([0xA3])
        + cbor_uint(1)
        + cbor_bstr(b"\x11" * 32)
        + cbor_uint(2)
        + cbor_bstr(b"\x22" * 32)
        + cbor_uint(3)
        + cbor_bstr(b"extra"),
    )
    write(
        "xdice/handover_wrong_types.bin",
        bytes([0xA2]) + cbor_uint(1) + cbor_uint(99) + cbor_uint(2) + cbor_tstr("nope"),
    )
    write(
        "xdice/handover_cdi_empty.bin",
        bytes([0xA2]) + cbor_uint(1) + cbor_bstr(b"") + cbor_uint(2) + cbor_bstr(b""),
    )
    write(
        "xdice/handover_string_keys.bin",
        bytes([0xA2])
        + cbor_tstr("CDI_Attend")
        + cbor_bstr(b"\xaa" * 32)
        + cbor_tstr("CDI_Seal")
        + cbor_bstr(b"\xbb" * 32),
    )

    # build_info edge cases
    write(
        "build_info/bad_version.bin",
        pad_build_info(
            b"XKBUILD\0" + struct.pack("<HHI", 99, 20, 0) + b"\x00\x00\x00\x00"
        ),
    )
    write(
        "build_info/bad_header_size.bin",
        pad_build_info(
            b"XKBUILD\0" + struct.pack("<HHI", 1, 8, 4) + b"\x00\x00\x00\x00abcd"
        ),
    )
    write("build_info/tiny.bin", b"XK")
    write("build_info/exact_header.bin", build_info_descriptor(b"")[:20])
    write(
        "build_info/kv_dense.bin",
        pad_build_info(
            build_info_descriptor(b"\n".join(f"k{i}=v{i}".encode() for i in range(80)))
        ),
    )

    # tee numeric edges
    write("tee/bignum_empty.bin", b"")
    write("tee/bignum_33.bin", b"\x01" + (b"\x00" * 32))
    write("tee/bignum_65.bin", b"\x01" + (b"\xff" * 64))
    write("tee/bignum_128.bin", b"\x80" * 128)
    write("tee/bigint_empty.bin", b"")
    write("tee/bigint_sign_only.bin", b"\x01")
    write("tee/bigint_neg_long.bin", b"\x01" + (b"\x80" * 64))
    write("tee/bigint_pos_long.bin", b"\x00" + (b"\x7f" * 64))

    # sm2 / ecc / ed25519 layout variety
    write("tee/sm2_compressed_xonly.sec1", b"\x02" + (b"\x11" * 32))
    write("tee/sm2_uncompressed_zeros.sec1", b"\x04" + (b"\x00" * 64))
    write(
        "tee/sm2_verify_sec1_empty_msg.bin",
        sm2_generator_sec1() + (b"\x00" * 64),
    )
    write(
        "tee/sm2_verify_sec1_short_sig.bin",
        sm2_generator_sec1() + (b"\x00" * 32) + b"msg",
    )
    write(
        "tee/sm2_verify_digest_sec1_empty_sig.bin",
        sm2_generator_sec1() + (b"\x00" * 32),
    )
    write(
        "tee/ecc_verify_p256_min.bin",
        _ecc_secret_der + (b"\x03" * 32) + b"\x00",
    )
    write(
        "tee/ecc_verify_p256_long_der.bin",
        _ecc_secret_der
        + (b"\x33" * 32)
        + b"\x30\x46\x02\x21\x00"
        + (b"\xaa" * 32)
        + b"\x02\x21\x00"
        + (b"\xbb" * 32),
    )
    write(
        "tee/ed25519_verify_min.bin",
        (b"\x01" * 32) + (b"\x02" * 64),
    )
    write(
        "tee/ed25519_verify_variant_empty_ctx.bin",
        (b"\x11" * 32) + (b"\x22" * 64) + b"\x00\x00" + b"m",
    )
    write(
        "tee/ed25519_verify_variant_prehash_long.bin",
        (b"\xaa" * 32) + (b"\xbb" * 64) + b"\x01\x00" + (b"p" * 256),
    )

    # Minimal / broken ELF64 headers (parser entry paths without huge binaries)
    def elf64_hdr(
        *,
        ei_class: int = 2,
        ei_data: int = 1,
        e_type: int = 2,
        e_machine: int = 62,
        e_phoff: int = 64,
        e_phnum: int = 1,
        e_phentsize: int = 56,
        e_shoff: int = 0,
        e_shnum: int = 0,
        extra: bytes = b"",
    ) -> bytes:
        ident = bytes(
            [0x7F, 0x45, 0x4C, 0x46, ei_class, ei_data, 1, 0]
            + [0] * 8
        )
        hdr = ident + struct.pack(
            "<HHIQQQIHHHHHH",
            e_type,
            e_machine,
            1,
            0x400000,
            e_phoff,
            e_shoff,
            0,
            64,
            e_phentsize,
            e_phnum,
            64,
            e_shnum,
            0,
        )
        return hdr + extra

    phdr = struct.pack(
        "<IIQQQQQQ",
        1,  # PT_LOAD
        5,  # PF_R|PF_X
        0,
        0x400000,
        0x400000,
        0x100,
        0x100,
        0x1000,
    )
    write("elf/minimal_exec.bin", elf64_hdr(extra=phdr))
    write("elf/minimal_dyn.bin", elf64_hdr(e_type=3, extra=phdr))
    write("elf/minimal_rel.bin", elf64_hdr(e_type=1, e_phnum=0, e_phoff=0))
    write("elf/bad_magic.bin", b"\x7fELG" + b"\x00" * 60)
    write("elf/class32.bin", elf64_hdr(ei_class=1, extra=phdr[:32]))
    write("elf/be_data.bin", elf64_hdr(ei_data=2, extra=phdr))
    write("elf/trunc_ident.bin", b"\x7fELF\x02\x01")
    write("elf/phnum_oob.bin", elf64_hdr(e_phnum=64, extra=phdr))
    write("elf/aarch64.bin", elf64_hdr(e_machine=183, extra=phdr))
    write("elf/riscv.bin", elf64_hdr(e_machine=243, extra=phdr))

    # Minimal FDT-ish blobs (magic + truncated / wrong totalsize)
    fdt_magic = b"\xd0\x0d\xfe\xed"
    write("fdt/magic_only.bin", fdt_magic)
    write(
        "fdt/header_trunc.bin",
        fdt_magic + struct.pack(">IIIIIII", 0x40, 0x38, 0x28, 0x11, 0x10, 0, 0),
    )
    write(
        "fdt/bad_magic.bin",
        b"\x00\x00\x00\x00" + struct.pack(">IIIIIII", 0x40, 0x38, 0x28, 0x11, 0x10, 0, 0),
    )
    write(
        "fdt/totalsize_small.bin",
        fdt_magic + struct.pack(">IIIIIII", 8, 0x38, 0x28, 0x11, 0x10, 0, 0) + b"\x00" * 8,
    )
    # Prefixes of real DTB help structure-aware mutation without full copy here.
    dtb_candidates = [
        Path(__file__).resolve().parent.parent
        / "drivers"
        / "firmware"
        / "rs-fdtree"
        / "dtb"
        / "test.dtb",
        Path(__file__).resolve().parent.parent
        / "drivers"
        / "platform"
        / "rs-fdtree"
        / "dtb"
        / "test.dtb",
        Path(__file__).resolve().parent.parent
        / "drivers"
        / "rs-fdtree"
        / "dtb"
        / "test.dtb",
    ]
    for dtb_path in dtb_candidates:
        if dtb_path.is_file():
            raw = dtb_path.read_bytes()
            write("fdt/test_prefix_64.bin", raw[:64])
            write("fdt/test_prefix_256.bin", raw[:256])
            write("fdt/test_prefix_1024.bin", raw[:1024])
            # Bit-flip / section-hole mutants
            mut = bytearray(raw[:512])
            if len(mut) > 20:
                mut[20] ^= 0xFF
            write("fdt/test_mut_off20.bin", bytes(mut))
            mut2 = bytearray(raw[:512])
            if len(mut2) > 40:
                mut2[40:48] = b"\xff" * 8
            write("fdt/test_mut_size.bin", bytes(mut2))
            break


if __name__ == "__main__":
    main()
