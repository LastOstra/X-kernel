The user wants to know how to run just the fio test, not the whole daily suite. Let me check the Makefile and suite.toml to give accurate commands.

Let me look at the harness Makefile and how CASES works.

Note: I'm in default mode now (not read-only?). Actually the system reminder earlier said Chat Mode read-only. Let me just provide commands.

Let me read the Makefile to be accurate.

Good. Now let me verify the CASES env var is read by the runner. Let me grep.

Actually I've already established CASES works from README/docs. Let me confirm quickly the runner reads CASES env.

Let me check the docs RUNNING_TESTS.md for the fio case and prerequisites. Also check what rootfs variant fio-ext4-baseline needs.

Let me grep for CASES in src.

Let me also check the manual QEMU section in RUNNING_TESTS.md for the fio case, around line 400-460, to give the "手动起 QEMU" alternative. And check prerequisites section. Let me read lines 380-460.

Now I have everything I need. Let me write the answer: how to run just the fio test, standalone, once.

Key: `CASES=fio-ext4-baseline make daily-test run`

Let me give a complete walkthrough: prerequisites, the command, what happens, timing, where results are, and the inject-only / manual QEMU variants.

Let me double check the daily suite.toml has rootfs_variants for fio — the case `fio-ext4-baseline` doesn't specify `rootfs_variant`, so it uses default. Let me check what the default is in daily suite.toml. Line 5: `rootfs_variants = ["xkernel-musl", "xkernel-glibc"]`. Hmm, there's no `default_rootfs_variant`. Let me check whether fio case has a rootfs field. Let me grep the daily suite.toml for rootfs near fio cases.

Actually I saw lines 288-295 for fio-ext4-baseline: no rootfs_variant field. So it uses suite default. With `rootfs_variants` list, maybe it runs for both variants? That would double the runtime. Let me check manifest.rs for how rootfs_variants vs rootfs_variant is handled.

Let me grep.


Good — `select_rootfs_variant` picks ONE (respecting `ROOTFS_VARIANT` env presumably). So the fio case runs once with the selected variant (default = first, or ROOTFS_VARIANT). Good, no doubling.

Now let me write the final answer. The user wants: "how do I run just that fio test, standalone, once".

Answer structure:
1. 一句话答案：CASES=fio-ext4-baseline make daily-test run
2. 从零开始的完整步骤（依赖、config、环境变量、命令）
3. 这条命令内部发生了什么（12步表格，简化）
4. 时间预期 + KVM 警告
5. 结果在哪、怎么看
6. 两个变体：inject 只看镜像 / 手动 QEMU
7. 常见报错排查

Keep it focused and practical. The user is a beginner-ish, wants concrete steps.

Let me be careful about the `select_rootfs_variant` — need to know default. Let me not over-claim; I'll say default variant is xkernel-musl (first in list) and ROOTFS_VARIANT can override. Actually I should verify normalize_rootfs_variants order. rootfs_variant is None in daily suite.toml, rootfs_variants = ["xkernel-musl", "xkernel-glibc"]. normalize probably yields that list. select_rootfs_variant picks based on ROOTFS_VARIANT env or first. I'll phrase it as "默认取列表第一个 xkernel-musl（可用 ROOTFS_VARIANT 覆盖）" — that's a reasonable claim but let me be slightly careful and say "默认走 musl 那个（fio 用例没有额外指定 rootfs_variant）".

Actually let me quickly check select_rootfs_variant to be accurate.

Confirmed: default is `rootfs_variants[0]` = `xkernel-musl`, overridable by `ROOTFS_VARIANT` env.

Now write the answer. Focused on "how to run just the fio test once".
## 一句话答案

```bash
cd /home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness
CASES=fio-ext4-baseline ARCH=aarch64 make daily-test run XKERNEL_REMOTE=/home/tian/桌面/x-kernel
```

**`CASES=` 就是"只跑这一个"的开关**，`daily-test` 只是"这个用例登记在哪个套件里"。加了 `CASES` 之后，那 33 个每日用例（UnixBench、iperf3、LTP…）**一个都不会跑**，只跑你指定的这一个。

下面是从零开始的完整版。

---

## 第 1 步：装依赖（只做一次）

```bash
sudo apt update && sudo apt install -y \
  git curl xz-utils python3 \
  qemu-system-arm qemu-system-x86 qemu-system-misc \
  e2fsprogs build-essential pkg-config
```

| 包 | 干什么用 |
|---|---|
| `xz-utils` | 解压下载的 rootfs 模板（`.img.xz`） |
| `qemu-system-*` | 虚拟机 |
| `e2fsprogs` | 提供 `debugfs`（注入文件用）和 `e2fsck` |
| `curl` | 下载 rootfs 模板 |

> fio 这个用例**不需要** musl 交叉 GCC（那是给 Rust guest 用例编译用的），因为 `fio` 二进制是 rootfs 模板里预编译好的。

---

## 第 2 步：准备内核的 `.config`（只做一次）

```bash
cd /home/tian/桌面/x-kernel
cp platforms/kplat-aarch64/qemu_defconfig .config
make defconfig
```

harness 的构建脚本 `scripts/build_xkernel.sh` 会调 `make build`，而 `make build` 需要 `.config` 存在。**这一步漏了会在编译阶段报错。**

---

## 第 3 步：进 harness 目录，配两个环境变量

```bash
cd /home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness

export XKERNEL_REMOTE=/home/tian/桌面/x-kernel
export ARCH=aarch64
```

| 变量 | 作用 | 不设会怎样 |
|---|---|---|
| `XKERNEL_REMOTE` | 告诉 harness "内核源码在这，别去 git clone" | 默认会去 `.cache/X-Kernel` 克隆一份上游仓库 → **测的不是你本地改过的内核** |
| `ARCH` | 目标 guest 架构 | 默认就是 `aarch64`（Makefile 第 15 行 `ARCH ?= aarch64`），设不设都行 |

这两个变量确实被代码读取，见 [manifest.rs:896](file:///home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness/src/manifest.rs#L896) 和 [suite_build.rs:131-132](file:///home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness/src/suite_build.rs#L131-L132)。

---

## 第 4 步：编译 harness 本体（只做一次）

```bash
cargo build
```

或者 `make build`（Makefile 第 68-69 行就是 `cargo build --quiet`）。

---

## 第 5 步：预热 rootfs 模板（第一次会下载，比较慢）

```bash
scripts/ensure_rootfs_release_cache.sh --arch aarch64 --variant xkernel-musl
```

这会从 Gitee release 下载 `rootfs-aarch64.img.xz`（几百 MB）、校验 SHA256、解压到 `.cache/rootfs/`。**下载一次以后就一直用缓存。**

> 这一步其实可以跳过——`build_xkernel.sh` 里会自己调（[第 86-119 行](file:///home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness/scripts/build_xkernel.sh#L86-L119)）。**但第一次跑最好单独做**，这样下载进度和报错能看清楚，不会混在一大串构建输出里。

fio 用例走的是 `xkernel-musl` 变体（`daily` 套件的 `rootfs_variants` 列表第一个，见 [manifest.rs:424](file:///home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness/src/manifest.rs#L424) `Ok(rootfs_variants[0].clone())`），fio 二进制就在这个模板的 `/root/fio/fio`。

---

## 第 6 步：正式跑

```bash
CASES=fio-ext4-baseline make daily-test run
```

（如果 `XKERNEL_REMOTE` / `ARCH` 已经 `export` 过，就这么短。没 export 就写成我开头那条完整的。）

### 这条命令背后发生了什么

```
make daily-test run
   ↓  Makefile 第 27-28 行：SUITE=daily-test，STARRY_MODE=run
   ↓  Makefile 第 45 行：cargo run --bin starry-test-harness -- daily-test run
   ↓
① 读 tests/daily/suite.toml
② CASES=fio-ext4-baseline 过滤 → 33 个用例只剩 1 个
   （manifest.rs:785 读 CASES 环境变量；名字写错会直接报错，不会静默跳过）
③ 执行 build = "scripts/build_xkernel.sh"
   → 用 XKERNEL_REMOTE 指向的源码 make build，产出 xkernel_aarch64-qemu
   → 检查 .cache/rootfs/ 有没有模板
④ reflink 复制模板 → /tmp/starry-disk-fio-ext4-baseline-aarch64-*.img
⑤ debugfs 注入 3 个文件（suite.toml 第 29-34 行的 [assets.fio_baseline]）：
      /root/fio/run.sh
      /root/fio/jobs/ext4-daily-prepare.fio
      /root/fio/jobs/ext4-daily-v2.fio
⑥ 起 QEMU，通过串口发送命令（suite.toml 第 85 行）：
      cd /root/fio && chmod +x fio run.sh && sh run.sh
⑦ guest 里 run.sh 执行：
      打环境帧 + sha256 → mkdir 工作目录 → prepare 造 2×32MiB
      → 校验大小 → 10 次独立 fio 调用（每次 30s + 5s ramp）→ rm -rf → FIO_DAILY_V2_OK
⑧ harness 抓串口输出 → 交给 parser = tests/fio/parse_daily.py
⑨ 严格校验（帧完整、哈希一致、10 次调用顺序对、error=0…）→ 出 results.json
```

**全程无人值守，不用你在串口里敲任何东西。**

---

## 时间预期 + 一个必须注意的坑

- **纯测量**：10 × (30s runtime + 5s ramp) = **350 秒**
- 加 prepare、启动、编译：**实际约 8~15 分钟**（第一次还要加内核编译时间）
- **超时上限**：1200 秒 = 20 分钟（[suite.toml:294](file:///home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness/tests/daily/suite.toml#L294)）

### ⚠️ 坑：TCG 模式会超时

如果你的主机不是 aarch64（比如 x86_64 跑 aarch64 guest），QEMU 只能用 **TCG 纯软件模拟**，慢几十倍 → **几乎必然超时**。

`ARCH=aarch64` + KVM 要求**主机也是 aarch64**。先确认：

```bash
uname -m                 # 主机架构
ls -l /dev/kvm           # KVM 可用吗
```

如果 `/dev/kvm` 不存在或架构不匹配，可以强制指定加速模式：

```bash
STARRY_ACCEL=tcg CASES=fio-ext4-baseline make daily-test run   # 慢，但能跨架构
STARRY_ACCEL=kvm CASES=fio-ext4-baseline make daily-test run   # 快，要求同架构
```

（默认是 `auto`：能用 KVM 就用，不能就静默退回 TCG。）

> 顺带说一句：性能测试用 TCG 跑出来的数字**没有意义**（软件模拟的开销远大于被测内核），只能用来验证"流程能跑通"。

---

## 结果在哪、怎么看

```bash
# 找最新那次运行
TS=$(ls -t logs/daily/ | head -1)
echo "$TS"

# ① 完整串口日志（含所有 FIO_DAILY_V2_* 帧和 fio 原始输出）
less "logs/daily/$TS/cases/fio-ext4-baseline.log"

# ② 解析后的结构化结果（重点看这个）
python3 -m json.tool "logs/daily/$TS/artifacts/fio-ext4-baseline/results.json" | less

# ③ fio 的原始 JSON（10 份，未经加工）
python3 -m json.tool "logs/daily/$TS/artifacts/fio-ext4-baseline/fio-raw.json" | less
```

`results.json` 里重点看这几处：

| 字段 | 内容 |
|---|---|
| `workload_contract` | profile 名 + 三个 SHA256（fio 二进制 / prepare.fio / v2.fio）→ **确认跑的是仓库里那份** |
| `score` / `score_metric` | 唯一分数 = `rand-read-4k/read` 的 IOPS |
| `metrics[]` | **10 个场景**逐项的 IOPS / bandwidth / lat_avg_us / lat_p99_us / io_count |
| `guest_environment` | uname、/proc/mounts、meminfo |

⚠️ **别只看 `score`**。它只是"4K 随机读 IOPS"这一项，[README.md](file:///home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness/tests/fio/README.md) 明确写了 "It is **not** a total or a whole-filesystem ranking"。看全貌要读 `metrics[]` 的 10 组数据。

另外 v2 的 `baseline_delta_pct` 是 `null`——**它不跟 `baselines.json` 比**（那是 v1 遗留，口径不同）。v2 走 Jenkins 历史趋势曲线。所以单跑一次你只会拿到"绝对数字"，没有"比基线好/坏百分之几"。

---

## 两个变体

### 变体 A：只想看镜像、不跑 QEMU（几秒钟，调试注入用）

```bash
CASES=fio-ext4-baseline make daily-test inject
# 输出：injected image: /tmp/starry-disk-fio-ext4-baseline-aarch64-<时间戳>.img
```

然后亲眼确认三个文件进去了：

```bash
IMG=$(ls -t /tmp/starry-disk-fio-ext4-baseline-aarch64-*.img | head -1)
debugfs -R "ls -l /root/fio" "$IMG"
debugfs -R "ls -l /root/fio/jobs" "$IMG"
```

### 变体 B：手动起 QEMU（inject 之后）

`fio-ext4-baseline` **没有 host companion**，所以手动跑很简单：

```bash
export XKERNEL_ROOT=/home/tian/桌面/x-kernel
export DISK_IMG=$(ls -t /tmp/starry-disk-fio-ext4-baseline-aarch64-*.img | head -1)

python3 scripts/xkernel_vm_runner.py \
  --root "$XKERNEL_ROOT" \
  --arch aarch64 \
  --command "cd /root/fio && chmod +x fio run.sh && sh run.sh" \
  --command-timeout 1200
```

`--command` 就是 [suite.toml:85](file:///home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness/tests/daily/suite.toml#L85) 里那行原文。

> 但**变体 B 拿不到 `results.json`**——那是 `parse_daily.py` 产出的，只有 `make ... run` 才会调 parser。手动跑只有串口日志，得自己肉眼看。

## 最短路径（如果依赖都装好了）

```bash
cd /home/tian/桌面/x-kernel
cp platforms/kplat-aarch64/qemu_defconfig .config && make defconfig

cd fs/filesystems/kext4/starry-test-harness
cargo build
scripts/ensure_rootfs_release_cache.sh --arch aarch64 --variant xkernel-musl

CASES=fio-ext4-baseline ARCH=aarch64 make daily-test run \
  XKERNEL_REMOTE=/home/tian/桌面/x-kernel
```

## 补充Linux内核测试方式

### 补充 Linux 6.6  内核测试方式
```bash
cd /home/tian/桌面/x-kernel/fs/filesystems/kext4/starry-test-harness
conda deactivate 2>/dev/null || true
export ARCH=aarch64

unset LINUX_INITRD
export LINUX_QEMU_ACCEL=kvm
export LINUX_KERNEL=/home/tian/桌面/x-kernel/fs/filesystems/linux/linux-6.6/vmlinuz-6.6.142-0-virt
export LINUX_KERNEL_APK=/home/tian/桌面/x-kernel/fs/filesystems/linux/linux-6.6/linux-virt-6.6.142-r0.apk

python3 tests/linux-baseline/run.py \
  --case fio-ext4-baseline \
  --arch aarch64 \
  --rootfs .cache/rootfs/rootfs-aarch64-xkernel-musl.img \
  --out /home/tian/桌面/x-kernel/fs/filesystems/kext4/test/results/linux-66-harness/fio-ext4-baseline/aarch64
```