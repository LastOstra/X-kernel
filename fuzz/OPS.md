# x-kernel WFUZZ 运维手册（SSH 版）

只靠 SSH 就能启停、看日志、查 crash / 覆盖率。不必用 Cursor。

当前项目名：`x-kernel-930-3`（见 `wfuzz.json` 的 `project` 字段）  
入口数量：**29**（见 `entrypoints_list.txt`）

---

## 1. 环境与路径

| 位置 | 路径 |
|------|------|
| 宿主机代码 | `/var/lib/docker/fuzz/x-kernel` |
| 容器名 | `fuzz-xkernel`（镜像 `v11-2603`） |
| 容器内挂载 | `/code` ← 宿主机上述目录 |
| fuzz 工作目录 | **容器内** `/code/fuzz` |
| 运行用户 | **`ubuntu`**（WFUZZ / cargo 装在该用户下） |

**必须在容器里跑 WFUZZ**，宿主机上没有 `/code/fuzz`，也不要直接在宿主机执行 `wfuzz`。

```bash
# 宿主机
docker start fuzz-xkernel
docker exec -it -u ubuntu fuzz-xkernel bash

# 进容器后
cd /code/fuzz
export PATH="$HOME/.wfuzz/bin:$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN=nightly
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
```

权限不够时（宿主机 root）：

```bash
docker exec -u root fuzz-xkernel chown -R ubuntu:ubuntu /code/fuzz
```

---

## 2. 一键启动（推荐）

在容器 `/code/fuzz` 下：

```bash
./restart_platform_fuzz.sh
```

脚本会：

1. 停掉旧的 `wfuzz fuzz` / fuzz 二进制进程  
2. 跑 `./seed_corpus.sh`（生成并安装 corpus 种子）  
3. 若二进制齐全则**跳过**慢速全量 `wfuzz build`，只做轻量 entrypoints merge  
4. 按 `entrypoints_list.txt` **逐个**启动 29 个入口  
5. 把 `corpus/<入口>/` 拷进对应 `wfuzz-test-*/1/input/`

强制全量重建（很慢，旧 crash 很多时可能卡很久）：

```bash
FORCE_FULL_BUILD=1 ./restart_platform_fuzz.sh
```

只补种子、不重启：

```bash
./seed_corpus.sh
```

---

## 3. 启停与进程检查

```bash
# 是否在跑
ps -ef | grep -E 'wfuzz-fuzz-code-rust|wfuzz fuzz|fuzzer-code-rust' | grep -v grep

# 入口列表
cat entrypoints_list.txt
wc -l entrypoints_list.txt   # 应为 29

# 二进制是否齐全
ls wfuzz-fuzz-targets/x86_64-unknown-linux-gnu/release/ | wc -l

# 停全部（再启动前也可用）
pkill -f wfuzz-fuzz-code-rust || true
pkill -f 'wfuzz-fuzz-targets/x86_64-unknown-linux-gnu/release/' || true
```

只跑某一个入口：

```bash
export PATH="$HOME/.wfuzz/bin:$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN=nightly
nohup env WFUZZ_TEST_ENTRYPOINT=fdt_parse wfuzz fuzz \
  > platform-runs/fdt_parse.log 2>&1 &
```

---

## 4. 看测试结果

### 4.0 平台显示「未启动」？

容器里 `wfuzz fuzz` **会自动**在平台建测试并推送状态（日志里有
`Create test for project ...` / `Websocket created`），一般**不需要**在 Web 上再点启动。

若平台仍显示「未启动」，对照本地日志里的上报字段：

- 正常：`running: Started`、`active: true`、`execs_done` 增长  
- 异常：一直 `running: NotStarted` 且 `execs_done: 0` → 平台就会一直显示未启动

常见原因：

1. 多份 `restart_platform_fuzz.sh` / 大量僵尸 `fuzzer-adapter` 抢锁、互相干扰  
2. 海量历史 `wfuzz-test-*` 导致脚本/IO 卡住，入口没正常跑起来  
3. 看错项目名（当前应为 `wfuzz.json` 里的名字，如 `x-kernel-930-3`）

处理：

```bash
pkill -f restart_platform_fuzz.sh || true
pkill -f wfuzz-fuzz-code-rust || true
pkill -f fuzzer-adapter-libfuzzer || true
pkill -f fuzzer-code-rust-libfuzzer || true
sleep 3
cd /code/fuzz
./restart_platform_fuzz.sh
# 看是否变为 Started：
grep -E "Create test|running: Started|NotStarted" platform-runs/fdt_parse.log | tail -20
```

### 4.1 启动日志（每个入口一份）

```bash
ls platform-runs/
tail -f platform-runs/fdt_parse.log
# 或批量看最近错误
grep -E 'error|Error|panic|Killed|Failed' platform-runs/*.log | tail -50
```

正常启动会看到 `WFUZZ_TEST_ENTRYPOINT=...`、`Running fuzzer`、`execs_done` 等。

### 4.2 运行目录 `wfuzz-test-*`

每个任务一个目录，例如 `/code/fuzz/wfuzz-test-9122/`：

| 路径 | 含义 |
|------|------|
| `1/fuzzers-config.json` | 配置；含 `WFUZZ_TEST_ENTRYPOINT` |
| `1/input/` | 当前 corpus（种子 + 变异） |
| `1/output/` | fuzzer 输出 corpus |
| `1/crash/` | crash 样本 |
| `1/libfuzzer/` | libfuzzer 侧产物（含 crashes） |
| `1/libfuzzer.log` | fuzzer 原始日志 |
| `1/stat.json` | 执行统计（execs、paths、crashes 等） |
| `1/wcov.json` | 覆盖率相关（有时稍后才生成） |

查某个入口对应哪个目录：

```bash
python3 - <<'PY'
import json, glob, os
ep = "fdt_parse"  # 改成目标入口
for d in sorted(glob.glob("wfuzz-test-*"), key=os.path.getmtime, reverse=True):
    cfg = f"{d}/1/fuzzers-config.json"
    if not os.path.isfile(cfg):
        continue
    try:
        env = json.load(open(cfg)).get("env", {})
    except Exception:
        continue
    if env.get("WFUZZ_TEST_ENTRYPOINT") == ep:
        print(d)
        break
PY
```

### 4.3 统计与覆盖率（本地）

```bash
# 某个 test 的 stat
python3 -m json.tool wfuzz-test-XXXX/1/stat.json | head -80

# 粗看各目录 crash 数量（目录很多时会慢）
for d in $(ls -td wfuzz-test-* | head -40); do
  ep=$(python3 -c "import json;print(json.load(open('$d/1/fuzzers-config.json'))['env'].get('WFUZZ_TEST_ENTRYPOINT',''))" 2>/dev/null) || continue
  n=$(find "$d/1/crash" -type f 2>/dev/null | wc -l)
  echo "$n  $ep  $d"
done | sort -n
```

平台侧覆盖率（若已对接 WFUZZ 平台）：在 Web 控制台按项目名 **`x-kernel-930-3`** 查看；本地百分比与平台口径可能不一致，优先看 **covered lines / paths 绝对值** 和分入口曲线。

### 4.4 Crash 样本

```bash
# 列出某次运行的 crash
ls wfuzz-test-XXXX/1/crash/ | head
ls wfuzz-test-XXXX/1/libfuzzer/crashes/ 2>/dev/null | head

# 用对应 harness 复现（示例）
BIN=wfuzz-fuzz-targets/x86_64-unknown-linux-gnu/release/fdt_parse
"$BIN" wfuzz-test-XXXX/1/crash/<某个文件>
```

注意：历史 `wfuzz-test-*` 里可能有**几十万** crash 文件；不要对整棵树做无过滤的 `find` / `wfuzz build`，否则会极慢。

---

## 5. 构建与入口变更

日常有二进制时**不要**反复跑全量 build。

```bash
# 轻量：只根据 Cargo.toml 合成并 merge 入口列表
python3 synth_entrypoints_json.py
wfuzz entrypoints-merge -w wfuzz.json -e entrypoints.json
python3 extract_entrypoints_list.py wfuzz.json entrypoints_list.txt

# 只编个别新入口
cargo build --release --bin <入口名>
mkdir -p wfuzz-fuzz-targets/x86_64-unknown-linux-gnu/release
cp -f target/release/<入口名> wfuzz-fuzz-targets/x86_64-unknown-linux-gnu/release/
# 若实际产物在 triple 目录：
# cp -f target/x86_64-unknown-linux-gnu/release/<入口名> ...
```

全量（慢）：

```bash
./fuzz_build.sh          # 日志也可重定向到 /tmp/wfuzz-build.log
# 或
FORCE_FULL_BUILD=1 ./restart_platform_fuzz.sh
```

---

## 6. Corpus / 种子加厚

```bash
# 推荐：在容器 /code/fuzz 下
./seed_corpus.sh
```

`seed_corpus.sh` 调用 `seed_corpus_fast.py`，它会：

1. 在 `/tmp` 生成全部种子（避免慢速盘上逐文件写）
2. 若本地 `seeds/xdice/handover_valid.bin` 已有大样本，保留进本轮 stage
3. 按入口灌入 `corpus/<入口>/`，并尽量同步一份到本地 `./seeds/`（失败可忽略）

`seeds/` 与 `corpus/` 均为生成物，已在仓库 `.gitignore` 中忽略；不要提交。

只生成、不安装：

```bash
rm -rf /tmp/fuzz-seeds-out && mkdir -p /tmp/fuzz-seeds-out
FUZZ_SEED_DIR=/tmp/fuzz-seeds-out python3 generate_seeds.py
```

查看厚度：

```bash
python3 - <<'PY'
from pathlib import Path
import json
eps = [e["name"] for e in json.load(open("wfuzz.json"))["fuzz"]["entrypoints"]]
rows = []
for ep in eps:
    d = Path("corpus") / ep
    files = [f for f in d.glob("*") if f.is_file()] if d.is_dir() else []
    rows.append((len(files), sum(f.stat().st_size for f in files), ep))
rows.sort()
print(f"{'n':>4} {'bytes':>8} entrypoint")
for n, b, ep in rows:
    print(f"{n:4d} {b:8d} {ep}")
print("total", sum(r[0] for r in rows))
PY
```

改完种子后要让**正在跑**的任务吃到新种子：再执行一次 `./restart_platform_fuzz.sh`（会拷到各 `wfuzz-test-*/1/input`），或手动：

```bash
cp -f corpus/<入口>/* <对应-wfuzz-test>/1/input/
```

注意：在慢速 NFS/USB 挂载上不要对 `seeds/`、`corpus/`、海量 `wfuzz-test-*` 做 `chown -R` / 无过滤 `find`，很容易卡住。

---

## 7. 改项目名

编辑 `wfuzz.json` 的 `"project"`，或：

```bash
python3 - <<'PY'
import json
from pathlib import Path
p = Path("wfuzz.json")
d = json.loads(p.read_text())
d["project"] = "x-kernel-930-3"  # 改成目标名
p.write_text(json.dumps(d, indent=4) + "\n")
print(d["project"])
PY
```

改名后平台常按**新项目**重新统计覆盖率，历史百分比不会直接继承。

---

## 8. 常见问题

| 现象 | 原因 / 处理 |
|------|-------------|
| 宿主机 `cd /code/fuzz` 失败 | 路径只在容器内；先 `docker exec -it -u ubuntu fuzz-xkernel bash` |
| `seed_corpus` 列完像卡住 | 下一步若在全量 `fuzz_build`，在扫海量旧 crash；用现版 `restart_platform_fuzz.sh`（默认跳过全量 build） |
| `Killed` | 进程被 `pkill` 或 OOM；看 `dmesg` / 再跑一遍 restart |
| 覆盖率百分比下降 | 入口增多、分母变大（如 pkix/xdice）；看绝对 covered / 分入口，先加厚种子再加深 harness |
| `wfuzz: command not found` | `export PATH=...`，确认以 `ubuntu` 登录 |
| 目录不可写 | `chown -R ubuntu:ubuntu /code/fuzz` |

---

## 9. 日常最短流程

```bash
# 宿主机
docker start fuzz-xkernel
docker exec -it -u ubuntu fuzz-xkernel bash

# 容器内
cd /code/fuzz
export PATH="$HOME/.wfuzz/bin:$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN=nightly
. "$HOME/.cargo/env" 2>/dev/null || true

./restart_platform_fuzz.sh

# 看是否起来
ps -ef | grep wfuzz-fuzz-code-rust | grep -v grep | wc -l
tail -f platform-runs/fdt_parse.log
```

入口与安全面说明见仓库 [`docs/fuzz-entrypoints.md`](../docs/fuzz-entrypoints.md)。
