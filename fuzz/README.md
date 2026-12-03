# x-kernel WFUZZ harness

Host-side unit fuzz for selected `#![no_std]` crates. Each target takes random
bytes and exercises a parse or validate path without booting the kernel.

There are **29** entrypoints. The inventory and the not-yet-landed surfaces are
in [`docs/fuzz-entrypoints.md`](../docs/fuzz-entrypoints.md). Day-to-day container
operations are in [`OPS.md`](OPS.md).

## Layout

```
fuzz/
├── wfuzz.json                 # WFUZZ project config
├── Cargo.toml                 # standalone workspace; path-deps under test
├── fuzz_build.sh              # nightly cargo-fuzz build
├── fuzz_targets/*.rs          # one libFuzzer bin per entrypoint
├── generate_seeds.py          # structured seed bytes
├── seed_corpus.sh             # generate + install corpus/<entrypoint>/
├── seed_corpus_fast.py        # installer used by seed_corpus.sh
├── synth_entrypoints_json.py  # entrypoints.json from Cargo.toml [[bin]]
├── extract_entrypoints_list.py
├── restart_platform_fuzz.sh   # stop, seed, merge, restart all entrypoints
└── .cargo/config.toml         # crates.io mirror for the fuzz container only
```

`entrypoints.json`, `entrypoints_list.txt`, `wfuzz-fuzz-targets/`,
`wfuzz-test-*/`, `platform-runs/`, `*.profraw`, `Cargo.lock`, `target/`,
`seeds/`, and `corpus/` are build or run artifacts. They stay under `fuzz/`
and are listed in the repo `.gitignore`. Re-create seeds with
`./seed_corpus.sh` (or `generate_seeds.py`).

## Container workflow (v11-2603)

```bash
docker run -it --name fuzz-xkernel -v /path/to/x-kernel:/code v11-2603:latest bash

# once as root
chown -R ubuntu:ubuntu /code

su ubuntu
cd /code/fuzz
source ~/.bashrc   # wfuzz in PATH after SDK install

./fuzz_build.sh
./seed_corpus.sh

WFUZZ_TEST_ENTRYPOINT=fdt_parse wfuzz fuzz
```

`fuzz_build.sh` sets `RUSTUP_TOOLCHAIN=nightly` because the Kylin mirror may
not ship the version pinned in `rust-toolchain.toml`. The crates.io mirror in
`fuzz/.cargo/config.toml` does not affect a root `make build`.

To restart every entrypoint on the WFUZZ platform, use
`./restart_platform_fuzz.sh` (see `OPS.md`).

## Entrypoints

| Name | Crate | What the harness calls |
|------|-------|------------------------|
| `fdt_parse` | `rs_fdtree` | `LinuxFdt::new` and a node/property walk |
| `fdt_typed_helpers` | `rs_fdtree` | chosen, memory, irq, dice, path resolve |
| `fdt_property_walk` | `rs_fdtree` | bounded `all_nodes` + property values |
| `kernel_elf_parse` | `kernel-elf-loader` | `KernelElf::parse` and load segments |
| `user_elf_parse` | `kernel-elf-parser` | `ELFHeadersBuilder` then `ELFParser` |
| `kbpf_vm_run` | `kbpf` | interpreter, instruction limit 256 |
| `firmware_handoff_memmap` | `firmware-handoff` | EFI boot memmap via `BootMemmapRef::from_ptr` |
| `fs9p_dirent` | `p9` (`net/9p`, feature `fuzz`) | `decode_readdir_entries` (same as `read_dir`) |
| `fs9p_path` | `p9` | `validate_names` (same check as `P9Fid::walk`) |
| `fs9p_msg` | `p9` | `read_u*` / `read_str` / `read_qid` |
| `tee_sm2_sec1` | `tee_crypto` | `sm2_validate_sec1_public_key` |
| `tee_sm2_pkcs8` | `tee_crypto` | `sm2_secret_scalar_from_pkcs8_der` |
| `tee_sm2_verify_sec1` | `tee_crypto` | `sm2_verify_message_sec1` |
| `tee_sm2_verify_digest_sec1` | `tee_crypto` | `sm2_verify_digest_sec1` |
| `tee_rsa_pkcs1` | `tee_crypto` | `rsa_public_key_from_pkcs1_der` |
| `tee_rsa_spki` | `tee_crypto` | `rsa_public_key_from_spki_der` |
| `tee_rsa_pkcs8` | `tee_crypto` | PKCS#8 private key and components |
| `tee_rsa_pkcs1_priv` | `tee_crypto` | `rsa_private_key_from_pkcs1_der` |
| `tee_p256_spki` | `tee_crypto` | `p256_public_xy_from_spki_der` |
| `tee_p256_pkcs8` | `tee_crypto` | `p256_secret_scalar_from_pkcs8_der` |
| `tee_ed25519_verify` | `tee_crypto` | `ed25519_verify` (`pk \|\| sig \|\| msg`) |
| `tee_ed25519_verify_variant` | `tee_crypto` | `ed25519_verify_variant` |
| `tee_bignum_from_bytes` | `tee_crypto` | `TeeBigNum::from_bytes` |
| `tee_bigint_from_bytes` | `tee_crypto` | `TeeBigInt::from_sign_bytes` |
| `tee_ecc_verify_p256` | `tee_crypto` | `ecc_verify` on P-256 (`secret \|\| digest \|\| sig`, derive `d·G`) |
| `tee_pkix_cert_der` | `tee_crypto` (`pkix`) | `Certificate::from_der` |
| `build_info_decode` | `kernel-image-metadata` | `decode_build_info` |
| `xdice_cbor_read` | `xdice` | `CborIn` typed reads and `read_skip` |
| `xdice_handover_parse` | `xdice` | `dice_parse_handover` |

`rsext4_*` targets from the 2606 branch are not on this tree. The on-disk
parser is `kext4`, and it is not wired into this workspace yet.
