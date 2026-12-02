#!/usr/bin/env bash
# build-filebench.sh —— 在宿主上把 filebench 交叉编译成 aarch64 静态二进制。
#
# 用法：
#   ./build-filebench.sh                 # 默认用仓库内源码 filebench-src/
#   FB_SRC=/path/to/filebench ./build-filebench.sh   # 用别的源码目录
#   FB_TARBALL=/path/to/fb.tar.gz ./build-filebench.sh  # 用已有的 tarball
#   CROSS_CC=...  FB_TOOLCHAIN_BIN=/path/to/bin ./build-filebench.sh
#
# 所有东西都在本目录下，不用 /var/tmp 之类的系统临时目录（沙箱里那些
# 路径是私有挂载，用户终端看不到）：
#   filebench-src/       filebench 上游源码（已入库，构建时铺进 build/src 再打补丁）
#   build/               构建中间产物（make.log、打好补丁的 src、未 strip 二进制）
#   filebench-aarch64    最终产物：静态链接、已 strip，两个 runner 的默认路径
#
# ── 名词解释（面向零基础）────────────────────────────────────────────
# 交叉编译（cross compile）：在宿主（x86_64/aarch64 Linux）上编出能在
#   X-Kernel guest（aarch64）里跑的程序。filebench 是 C 程序，X-Kernel 只
#   实现了一部分 Linux 系统调用，所以必须静态链接 + 只依赖 POSIX 接口。
# musl：一个很小的 C 库。用 aarch64-linux-musl-gcc 编译出来的静态二进制
#   不依赖 guest 里的任何动态库，注入镜像就能跑。
# autoreconf：filebench 的源码仓库（GitHub master）不带 configure 脚本，
#   只有 configure.ac，必须先用 autoconf/automake/bison/flex 现场生成。
# ac_cv_*：autoconf 的“缓存变量”。交叉编译时 configure 没法真的运行测试
#   程序，遇到“运行时才能判断”的检查就会失败，这里直接把答案告诉它。
# config.h：configure 生成的特性开关头文件。X-Kernel 没实现 System V
#   信号量（没有 semget/semop/semctl 系统调用），所以要把相关开关关掉，
#   让 filebench 退回到 POSIX 信号量（sem_init(pshared=1)）的实现。
# ─────────────────────────────────────────────────────────────────────
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
FB_BUILD_DIR="${FB_BUILD_DIR:-$HERE/build}"
FB_SRC_URL="${FB_SRC_URL:-https://github.com/filebench/filebench/archive/refs/heads/master.tar.gz}"
CROSS_CC="${CROSS_CC:-aarch64-linux-musl-gcc}"
CROSS_STRIP="${CROSS_STRIP:-aarch64-linux-musl-strip}"
# 交叉工具链不在 PATH 里时，用 FB_TOOLCHAIN_BIN 指一下它的 bin 目录。
if [ -n "${FB_TOOLCHAIN_BIN:-}" ]; then
    PATH="$FB_TOOLCHAIN_BIN:$PATH"
    export PATH
fi

need() {
    command -v "$1" >/dev/null 2>&1 || { echo "[build] 缺少工具：$1" >&2; exit 1; }
}

for t in make patch autoconf automake autoreconf bison flex "$CROSS_CC"; do
    need "$t"
done

# ── 1. 准备源码目录 ───────────────────────────────────────────────────
# 来源按优先级：FB_SRC（显式指定）> 仓库内 filebench-src/ > FB_TARBALL > 下载。
# 都统一铺到 $FB_BUILD_DIR/src 下再打补丁，仓库内源码保持干净。
SRC="$FB_BUILD_DIR/src"
rm -rf "$SRC"
mkdir -p "$SRC"

if [ -n "${FB_SRC:-}" ]; then
    echo "[build] 使用源码目录 $FB_SRC"
    cp -a "$FB_SRC/." "$SRC/"
elif [ -f "$HERE/filebench-src/configure.ac" ]; then
    echo "[build] 使用仓库内源码 $HERE/filebench-src"
    cp -a "$HERE/filebench-src/." "$SRC/"
elif [ -n "${FB_TARBALL:-}" ]; then
    echo "[build] 解包 $FB_TARBALL"
    tar xzf "$FB_TARBALL" -C "$SRC" --strip-components=1
else
    need curl
    echo "[build] 下载 $FB_SRC_URL"
    curl -fsSL "$FB_SRC_URL" -o "$FB_BUILD_DIR/filebench-src.tar.gz"
    tar xzf "$FB_BUILD_DIR/filebench-src.tar.gz" -C "$SRC" --strip-components=1
fi

[ -f "$SRC/configure.ac" ] || { echo "[build] 源码目录里没有 configure.ac，来源不对？" >&2; exit 1; }

# ── 2. 打补丁 ─────────────────────────────────────────────────────────
# 0001：去掉 libtool（构建机没装，而且 filebench 只产出一个静态二进制，
#       不需要 libtool）；cvars 子目录的代码由顶层 Makefile 直接编，
#       它自己的 Makefile.am 在这里只会让 automake 报错。
# 0002：把三个超大栈帧改小。X-Kernel 的用户栈是固定 512 KiB 且不会增长，
#       musl 线程默认栈只有 128 KiB；上游 ipc.c 的 1 MiB、misc.c 的
#       2×128 KiB、fileset.c 的 512 KiB 数组一进去就会爆栈。
for p in "$HERE"/patches/*.patch; do
    echo "[build] 应用补丁 $(basename "$p")"
    patch -p1 -d "$SRC" -i "$p"
done

# ── 3. 生成 configure 并配置 ──────────────────────────────────────────
cd "$SRC"
echo "[build] autoreconf"
autoreconf -fi >/dev/null

echo "[build] configure（--host=$(${CROSS_CC} -dumpmachine 2>/dev/null || echo aarch64-linux-musl)）"
# ac_cv_file__proc_sys_kernel_shmmax=no：configure 会用 AC_CHECK_FILE 看
#   /proc/sys/kernel/shmmax 在不在。交叉编译时它检查的是构建机的 /proc，
#   而 guest 里根本没有这个文件，必须显式说“没有”。
# ac_cv_func_malloc_0_nonnull / realloc_0_nonnull=yes：configure 靠运行
#   测试程序判断 malloc(0) 的行为，交叉编译跑不了，就按 glibc/musl 的
#   实际行为（返回非 NULL）回答，否则生成的代码会链接到 rpl_malloc 而报错。
# ac_cv_func_semget/semop=no、ac_cv_func_waitid=no：X-Kernel 没有这几个
#   系统调用，直接告诉 configure 它们不存在。
./configure \
    --host=aarch64-linux-musl \
    --build="$(gcc -dumpmachine 2>/dev/null || echo x86_64-linux-gnu)" \
    CC="$CROSS_CC" \
    'CFLAGS=-static -O2' \
    LDFLAGS=-static \
    ac_cv_file__proc_sys_kernel_shmmax=no \
    ac_cv_func_malloc_0_nonnull=yes \
    ac_cv_func_realloc_0_nonnull=yes \
    ac_cv_func_semget=no \
    ac_cv_func_semop=no \
    ac_cv_func_waitid=no

# ── 4. 关掉 System V IPC 开关 ─────────────────────────────────────────
# 必须在 configure 之后做：configure 每次都会重写 config.h，先改会被覆盖。
#   HAVE_SYSV_SEM：打开时 semblock/sempost 走 semop()（X-Kernel 无此调用）。
#                  关掉后走 flowop_library.c 里的 sem_init(pshared=1) 分支。
#   HAVE_SEM_RMID：打开时 ipc_init() 会调 semget()/semctl() 清理陈旧信号量。
#                  X-Kernel 没有 SysV 信号量，这两个调用只会白跑一趟 ENOSYS。
sed -i \
    -e 's|^#define HAVE_SYSV_SEM 1|/* #undef HAVE_SYSV_SEM */|' \
    -e 's|^#define HAVE_SEM_RMID 1|/* #undef HAVE_SEM_RMID */|' \
    config.h
echo "[build] config.h 里的 SysV IPC 开关："
grep -nE 'HAVE_SYSV_SEM|HAVE_SEM_RMID' config.h

# ── 5. 编译 + strip ───────────────────────────────────────────────────
# 先删掉上一次的产物：build/ 不会被清理，留着旧二进制会让人误以为
# 这次编译成功了（inject 也会把陈旧的文件注入镜像）。
# make 的输出走日志文件而不是管道，这样 $? 就是 make 自己的退出码，
# 失败时能把真正的报错行打出来，而不是被 tail 截掉。
echo "[build] make"
OUT="$HERE/filebench-aarch64"
rm -f filebench "$OUT"
if ! make -j"$(nproc)" >"$FB_BUILD_DIR/make.log" 2>&1; then
    echo "[build] 编译失败，$FB_BUILD_DIR/make.log 最后 30 行：" >&2
    tail -n 30 "$FB_BUILD_DIR/make.log" >&2
    exit 1
fi
tail -n 5 "$FB_BUILD_DIR/make.log"

[ -f filebench ] || { echo "[build] 编译失败，没有生成 filebench" >&2; exit 1; }

# 最终产物直接落在仓库目录：run-filebench-guest.sh / run-filebench-linux.py
# 默认都读 $HERE/filebench-aarch64，build/ 里只留中间产物。
if command -v "$CROSS_STRIP" >/dev/null 2>&1; then
    "$CROSS_STRIP" -o "$OUT" filebench
else
    echo "[build] 找不到 $CROSS_STRIP，注入未 strip 的二进制（体积大一些）" >&2
    cp filebench "$OUT"
fi
chmod 755 "$OUT"

echo "[build] 完成："
file "$OUT" 2>/dev/null || true
ls -l "$OUT"
cat >&2 <<EOF

下一步：
  $HERE/run-filebench-guest.sh inject
EOF
