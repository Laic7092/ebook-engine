#!/usr/bin/env bash
# check.sh — 提交前跑一遍的完整闸门。
#
# 用法：
#   scripts/check.sh
#
# 内容：cargo fmt --all --check、cargo clippy -- -D warnings、
#       cargo test --workspace、optional hyphen-en、xtask all（golden /
#       contract / app / pixel / size / parity）。
#
# CI 直接跑这个脚本（不是再抄一遍命令），所以本地过 = CI 过。
#
# 环境变量：
#   CARGO_TARGET_DIR   构建目录；CI 与并行 worktree 应各自指定
#
# clippy 与 CI 一致，按 -D warnings 阻断：warning 也是一次回归。
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

case "${1:-}" in
-h | --help)
	sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
	exit 0
	;;
"") ;;
*)
	echo "unknown argument: $1 (try --help)" >&2
	exit 2
	;;
esac

section() {
	printf '\n==> %s\n' "$*"
}

status=0

section "cargo fmt --all --check"
if cargo fmt --all --check; then
	echo "ok"
else
	echo "FAIL: rustfmt 有未格式化的文件" >&2
	status=1
fi

section "cargo clippy --workspace --all-targets -- -D warnings"
if cargo clippy --workspace --all-targets -- -D warnings; then
	echo "ok"
else
	echo "FAIL: clippy 有 warning 或 error" >&2
	status=1
fi

section "cargo test --workspace"
if ! cargo test --workspace; then
	echo "FAIL: cargo test" >&2
	status=1
fi

section "optional hyphen-en feature"
if ! cargo clippy -p ebook-layout --all-targets --features hyphen-en -- -D warnings; then
	echo "FAIL: clippy (ebook-layout, hyphen-en)" >&2
	status=1
fi
if ! cargo clippy -p ebook-font --all-targets --features hyphen-en -- -D warnings; then
	echo "FAIL: clippy (ebook-font, hyphen-en)" >&2
	status=1
fi
if ! cargo test -p ebook-layout --features hyphen-en --test hyphen; then
	echo "FAIL: cargo test (ebook-layout, hyphen-en)" >&2
	status=1
fi
if ! cargo test -p ebook-font --features hyphen-en --test embedded; then
	echo "FAIL: cargo test (ebook-font, hyphen-en)" >&2
	status=1
fi

section "web epub feature"
if ! cargo clippy -p ebook-web --all-targets --features epub -- -D warnings; then
	echo "FAIL: clippy (ebook-web, epub)" >&2
	status=1
fi
if ! cargo test -p ebook-web --features epub; then
	echo "FAIL: cargo test (ebook-web, epub)" >&2
	status=1
fi

section "cargo run -p xtask -- all"
if ! cargo run -p xtask -- all; then
	echo "FAIL: xtask all" >&2
	status=1
fi

section "done"
if ((status != 0)); then
	echo "scripts/check.sh: FAILED" >&2
	exit 1
fi
echo "scripts/check.sh: all checks passed"
