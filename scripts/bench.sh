#!/usr/bin/env bash
# bench.sh — 性能/占用回归闸门。
#
# 用法：
#   scripts/bench.sh                 # 跑基准，查预算；有本地基线时再做 A/B
#   scripts/bench.sh --save          # 把本次结果写成本机基线（不入库）
#   scripts/bench.sh --filter en     # 只跑名字含 "en" 的用例
#   scripts/bench.sh --list          # 列出所有用例与单位
#   scripts/bench.sh --budgets FILE  # 换一份预算表
#
# 模型（为什么不用绝对 ns）：
#   xtask bench 每轮先跑一个固定参考负载得到 calib_ns，再输出
#   norm = ns * 1e6 / calib_ns。降频、电池、换 CPU 会让 ns 整体漂移，
#   但 norm 基本不动。闸门只查：
#     - scripts/bench_budgets.txt 里的 norm / norm_per_unit / bytes / 计数器；
#     - .cache/bench-local.tsv 里的本机历史（默认 1.10x 容差）。
#   绝对 ns 只打印给人看。
#
# 环境变量：
#   BENCH_PROFILE   cargo profile（默认 perf；perf = release + opt-level=3）
#   BENCH_COUNT     独立进程次数，取各次中位数的中位数（默认 3）
#   BENCH_TOL       本地基线的容差倍数（默认 1.15）
#   BENCH_ITERS     覆盖每个用例的采样数（默认由用例自定）
#   BENCH_BUDGETS   预算表路径（默认 scripts/bench_budgets.txt）
#   BENCH_LOCAL     本地基线路径（默认 .cache/bench-local.tsv）
#   CARGO_TARGET_DIR  构建目录；并行 worktree 应各自指定
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

profile=${BENCH_PROFILE:-perf}
count=${BENCH_COUNT:-3}
tol=${BENCH_TOL:-1.15}
budgets=${BENCH_BUDGETS:-scripts/bench_budgets.txt}
local_base=${BENCH_LOCAL:-.cache/bench-local.tsv}
filter=""
save=0
list=0

usage() {
	sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'
}

while (($# > 0)); do
	case "$1" in
	--save | --update) save=1 ;;
	--list) list=1 ;;
	--filter)
		shift
		filter=${1:-}
		;;
	--budgets)
		shift
		budgets=${1:-}
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		echo "unknown argument: $1 (try --help)" >&2
		exit 2
		;;
	esac
	shift
done

if ((list)); then
	exec cargo run --profile "$profile" -q -p xtask -- bench --list
fi

# 中文用例的夹具（书 + 子集字体）不入库；缺了就别跑到一半才报错。
if [[ -z $filter || $filter == *meso* || $filter == *zh* || $filter == *macro* ]]; then
	missing=()
	[[ -s fixtures/zh-novel.epub ]] || missing+=("fixtures/zh-novel.epub")
	[[ -s fixtures/font/zh.ttf ]] || missing+=("fixtures/font/zh.ttf")
	if ((${#missing[@]} > 0)); then
		echo "error: 缺中文夹具 ${missing[*]}" >&2
		echo "       跑 scripts/generate.sh（zh.ttf 需要 fonttools 或 ZH_FONT_SRC）" >&2
		exit 1
	fi
fi

if [[ ! $count =~ ^[1-9][0-9]*$ ]]; then
	echo "error: BENCH_COUNT 必须是正整数" >&2
	exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "==> xtask bench (profile=$profile, runs=$count${filter:+, filter=$filter})" >&2
rustc_version=$(rustc --version)
for ((run = 1; run <= count; run += 1)); do
	BENCH_PROFILE="$profile" BENCH_RUSTC="$rustc_version" \
		cargo run --profile "$profile" -q -p xtask -- bench \
		${filter:+--filter "$filter"} >"$tmp/raw.$run"
done

# 元信息取第一次运行的（calib 每轮会变，不参与 gate）。
grep '^#' "$tmp/raw.1" >"$tmp/meta" || true
cat "$tmp/meta"

# 每个用例取各进程 norm 的中位数；ns 也取中位数；bytes 取最大（占用不取巧）。
awk -F'\t' '
	function med(list,   n, a, i, j, v) {
		n = split(list, a, " ")
		for (i = 2; i <= n; i += 1) {
			v = a[i]
			j = i - 1
			while (j > 0 && a[j] + 0 > v + 0) {
				a[j + 1] = a[j]
				j -= 1
			}
			a[j + 1] = v
		}
		return a[int((n + 1) / 2)]
	}
	/^#/ { next }
	NF >= 8 {
		name = $1
		ns[name] = ns[name] " " $2
		norm[name] = norm[name] " " $3
		per[name] = per[name] " " $4
		units[name] = $5
		unit[name] = $6
		share[name] = $7
		if ($8 != "" && $8 + 0 > bytes[name] + 0) bytes[name] = $8
		counters[name] = $9
		if (!(name in seen)) { seen[name] = 1; order[++total] = name }
	}
	END {
		for (i = 1; i <= total; i += 1) {
			name = order[i]
			print name "\t" med(ns[name]) "\t" med(norm[name]) "\t" med(per[name]) "\t" \
				units[name] "\t" unit[name] "\t" share[name] "\t" bytes[name] "\t" counters[name]
		}
	}
' "$tmp"/raw.* | sort >"$tmp/agg"

if [[ ! -s $tmp/agg ]]; then
	echo "error: xtask bench 没有输出任何可读结果" >&2
	exit 1
fi

printf '\n%-30s %12s %12s %10s %8s %12s %10s\n' \
	"case" "p50 ns" "norm" "per unit" "share" "bytes" "unit"
awk -F'\t' '{
	share = ($7 == "" ? "-" : $7 "%")
	printf "%-30s %12d %12.3f %10.4f %8s %12s %10s\n", $1, $2, $3, $4, share, ($8 == "" ? "-" : $8), $6
}' "$tmp/agg"

# --- 预算闸门 -------------------------------------------------------------
status=0
checked=0
if [[ -f $budgets ]]; then
	while IFS=$'\t' read -r name metric limit; do
		[[ -z ${name:-} || $name == \#* ]] && continue
		[[ -n $filter && $name != *"$filter"* ]] && continue
		row=$(awk -F'\t' -v n="$name" '$1 == n' "$tmp/agg")
		if [[ -z $row ]]; then
			printf 'MISSING %s: 预算表里有、这次没测到\n' "$name"
			status=1
			continue
		fi
		value=$(awk -F'\t' -v m="$metric" '{
			if (m == "ns") v = $2
			else if (m == "norm") v = $3
			else if (m == "norm_per_unit") v = $4
			else if (m == "units") v = $5
			else if (m == "bytes") v = $8
			else {
				n = split($9, c, ";")
				for (i = 1; i <= n; i += 1) {
					split(c[i], kv, "=")
					if (kv[1] == m) v = kv[2]
				}
			}
			print (v == "" ? "" : v)
		}' <<<"$row")
		if [[ -z $value ]]; then
			printf 'MISSING %s: 指标 %s 没有输出\n' "$name" "$metric"
			status=1
			continue
		fi
		checked=$((checked + 1))
		awk -v name="$name" -v metric="$metric" -v value="$value" -v limit="$limit" 'BEGIN {
			if (value + 0 > limit + 0) {
				printf "FAIL  %s: %s=%s 超过预算 %s\n", name, metric, value, limit
				exit 1
			}
			printf "OK    %s: %s=%s (预算 %s)\n", name, metric, value, limit
		}' || status=1
	done <"$budgets"
else
	echo "warning: $budgets 不存在，跳过预算检查" >&2
fi

# --- 本地基线 A/B ---------------------------------------------------------
if ((save)); then
	mkdir -p "$(dirname "$local_base")"
	{
		echo "# ebook-engine local bench baseline (norm | bytes)"
		echo "# captured: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
		grep '^#' "$tmp/meta" || true
		awk -F'\t' '
			$1 ~ /\/other$/ { next }
			$3 + 0 < 5000 { next }
			{ print $1 "\t" $3 "\t" ($8 == "" ? 0 : $8) }
		' "$tmp/agg"
	} >"$local_base"
	echo "==> 本地基线写入 $local_base（不入库，换机器/换 profile 请重跑 --save）" >&2
elif [[ -f $local_base ]]; then
	awk -F'\t' -v tol="$tol" '
		FNR == NR {
			if ($0 ~ /^#/) next
			base[$1] = $2
			next
		}
		$0 ~ /^#/ { next }
		{
			name = $1
			cur = $3 + 0
			# `other` 是残差、亚微秒项是噪声：都不拿来做 A/B。
			if (name ~ /\/other$/) next
			if (cur < 5000) next
			compared += 1
			if (!(name in base)) {
				fresh += 1
				next
			}
			b = base[name] + 0
			if (b <= 0) next
			ratio = cur / b
			if (ratio > tol) {
				printf "FAIL  %s: norm %d vs 本地基线 %d（%.2fx，容差 %.2fx）\n", name, cur, b, ratio, tol
				failed = 1
			} else if (ratio < 1 / tol) {
				printf "FAST  %s: norm %d vs 本地基线 %d（%.2fx；可以考虑 --save）\n", name, cur, b, ratio
			}
		}
		END {
			if (fresh > 0) printf "NEW   %d 个用例不在本地基线（跑 --save 收录）\n", fresh
			printf "local baseline: %d 个用例在 %.2fx 内\n", compared - fresh, tol
			exit failed ? 1 : 0
		}
	' "$local_base" "$tmp/agg" || status=1
else
	echo "hint: 还没有本地基线；插电、空闲时跑一次 scripts/bench.sh --save" >&2
fi

if ((status != 0)); then
	echo "bench: FAILED" >&2
	exit 1
fi
echo "bench: OK (${checked} 条预算在限内)"
